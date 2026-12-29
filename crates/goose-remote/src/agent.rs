//! Connects paired devices to one lasting `goose serve --keep-runs`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

use crate::trust::TrustedDevice;

const HANG_UP_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const METHOD_NOT_FOUND: i32 = -32601;
const NOT_FOUND: i32 = -32002;
/// Marks the chats that devices started. They can't see or open any other.
const TAG: (&str, &str) = ("goose-remote", "phone");

/// Everything a device may ask of goose. Anything else could change this computer's
/// settings, or start work that revoking the device wouldn't stop.
const ALLOWED: [&str; 6] = [
    "initialize",
    "session/new",
    "session/load",
    "session/list",
    "session/prompt",
    "session/cancel",
];

type Sink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>;
type Source = SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

pub struct Agent {
    address: String,
    secret: String,
    folder: PathBuf,
    /// Held while a device is connected to goose, so its next connection starts only once
    /// goose has let go of the last one.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The chats known to be tagged, and the devices that used each since this started.
    chats: Mutex<HashMap<String, HashSet<String>>>,
}

enum FromDevice {
    Pass(Value),
    Refuse(Value),
    Ignore,
}

impl Agent {
    /// `address` is the WebSocket address of a `goose serve` on this computer. goose works
    /// in `folder`, whatever a device asks for.
    pub fn new(
        address: impl Into<String>,
        secret: impl Into<String>,
        folder: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            address: address.into(),
            secret: secret.into(),
            folder,
            turns: Mutex::default(),
            chats: Mutex::default(),
        })
    }

    /// Carries a device's messages until either side hangs up. If this is dropped, goose is
    /// still told properly that the device has gone.
    pub async fn serve(
        self: Arc<Self>,
        stream: impl AsyncRead + AsyncWrite + Send + 'static,
        device: TrustedDevice,
    ) -> Result<()> {
        let hang_up = CancellationToken::new();
        let _hang_up_on_drop = hang_up.clone().drop_guard();
        tokio::spawn(async move {
            tokio::select! {
                () = hang_up.cancelled() => Ok(()),
                turn = self.turn(&device.pin) => {
                    let _turn = turn;
                    self.carry(stream, &device.pin, &hang_up).await
                }
            }
        })
        .await?
    }

    /// Stops every task in the chats this device used. An error means one may still be
    /// running, so the caller must stop goose itself.
    pub async fn stop_tasks_of(&self, pin: &str) -> Result<()> {
        // goose has now received everything the device sent.
        let _turn = timeout(HANG_UP_TIMEOUT * 2, self.turn(pin))
            .await
            .context("the device is still connected")?;
        self.stop(|devices| devices.contains(pin)).await
    }

    pub async fn stop_all_tasks(&self) -> Result<()> {
        self.stop(|devices| !devices.is_empty()).await
    }

    async fn stop(&self, wanted: impl Fn(&HashSet<String>) -> bool) -> Result<()> {
        let chats: Vec<String> = {
            let chats = self.chats.lock().expect("chats lock poisoned");
            let used = chats.iter().filter(|(_, devices)| wanted(devices));
            used.map(|(chat, _)| chat.clone()).collect()
        };
        if chats.is_empty() {
            return Ok(());
        }
        timeout(STOP_TIMEOUT, async {
            let mut goose = self.call_goose().await?;
            for chat in chats {
                goose.stop(&chat).await?;
            }
            Ok(())
        })
        .await
        .context("goose didn't stop in time")?
    }

    async fn call_goose(&self) -> Result<Caller> {
        let mut goose = Caller::new(self.open().await?);
        let hello = json!({"protocolVersion": 1, "clientCapabilities": {}});
        goose.call("initialize", hello).await?;
        Ok(goose)
    }

    /// Notes that a device uses a chat, unless the chat isn't one of theirs.
    async fn enter(&self, chat: &str, pin: &str) -> bool {
        if !self.knows(chat) {
            let looked = timeout(STOP_TIMEOUT, self.look_for(chat)).await;
            if let Ok(Err(error)) = looked {
                tracing::warn!("could not look up a chat: {error:#}");
            }
        }
        let mut chats = self.chats.lock().expect("chats lock poisoned");
        let Some(devices) = chats.get_mut(chat) else {
            return false;
        };
        devices.insert(pin.to_string());
        true
    }

    fn knows(&self, chat: &str) -> bool {
        let chats = self.chats.lock().expect("chats lock poisoned");
        chats.contains_key(chat)
    }

    async fn look_for(&self, chat: &str) -> Result<()> {
        let mut goose = self.call_goose().await?;
        let mut cursor = Value::Null;
        loop {
            let params = json!({"cursor": cursor, "_meta": tagged()});
            let mut page = goose.call("session/list", params).await?;
            for session in page["sessions"].as_array().into_iter().flatten() {
                self.learn(&session["sessionId"]);
            }
            cursor = page["nextCursor"].take();
            if cursor.is_null() || self.knows(chat) {
                return Ok(());
            }
        }
    }

    fn learn(&self, chat: &Value) {
        if let Some(chat) = chat.as_str() {
            let mut chats = self.chats.lock().expect("chats lock poisoned");
            chats.entry(chat.to_string()).or_default();
        }
    }

    async fn turn(&self, pin: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut turns = self.turns.lock().expect("turns lock poisoned");
            turns.entry(pin.to_string()).or_default().clone()
        };
        turn.lock_owned().await
    }

    async fn open(&self) -> Result<(Sink, Source)> {
        let mut request = self.address.as_str().into_client_request()?;
        let headers = request.headers_mut();
        headers.insert("X-Secret-Key", self.secret.parse()?);
        let (socket, _) = connect_async(request).await.context("goose is not there")?;
        Ok(socket.split())
    }

    async fn carry(
        &self,
        stream: impl AsyncRead + AsyncWrite,
        pin: &str,
        hang_up: &CancellationToken,
    ) -> Result<()> {
        let (mut to_goose, mut from_goose) = self.open().await?;
        let result = {
            let (reader, writer) = tokio::io::split(stream);
            let (refusals, refused) = tokio::sync::mpsc::unbounded_channel();
            tokio::select! {
                () = hang_up.cancelled() => Ok(()),
                result = self.requests(reader, &mut to_goose, pin, refusals) => result,
                result = self.replies(&mut from_goose, writer, refused) => result,
            }
        };
        let closing = async {
            to_goose.close().await.ok();
            // goose closes its end only after letting go of the chat.
            while let Some(Ok(_)) = from_goose.next().await {}
        };
        timeout(HANG_UP_TIMEOUT, closing)
            .await
            .context("goose didn't hang up")?;
        result
    }

    async fn requests(
        &self,
        reader: impl AsyncRead,
        to_goose: &mut Sink,
        pin: &str,
        refusals: tokio::sync::mpsc::UnboundedSender<Value>,
    ) -> Result<()> {
        let reader = std::pin::pin!(reader);
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            match self.check(&line, pin).await? {
                FromDevice::Pass(message) => {
                    to_goose.send(Message::text(message.to_string())).await?;
                }
                FromDevice::Refuse(refusal) => refusals.send(refusal)?,
                FromDevice::Ignore => {}
            }
        }
        Ok(())
    }

    async fn check(&self, line: &str, pin: &str) -> Result<FromDevice> {
        let mut message: Value = serde_json::from_str(line)?;
        // A batch would need each of its messages checked, and Gosling doesn't send them.
        let fields = message.as_object_mut().context("not a single message")?;
        let Some(method) = fields.get("method") else {
            return Ok(FromDevice::Pass(message));
        };
        let id = fields.get("id").cloned();
        let method = method.as_str().unwrap_or_default().to_string();
        if !ALLOWED.contains(&method.as_str()) {
            return Ok(refuse(id, METHOD_NOT_FOUND, "not allowed from a phone"));
        }
        let params = fields.entry("params").or_insert(Value::Null);
        if !params.is_object() {
            *params = json!({});
        }
        let params = params.as_object_mut().context("not an object")?;
        if let Some(cwd) = params.get_mut("cwd") {
            *cwd = json!(self.folder);
        }
        // goose starts these as commands, without asking.
        if let Some(servers) = params.get_mut("mcpServers") {
            *servers = json!([]);
        }
        // A recipe in here could start commands too.
        let asked = params.remove("_meta").unwrap_or_default();
        match method.as_str() {
            "session/new" | "session/list" => {
                params.insert("_meta".into(), tagged());
            }
            "session/load" => {
                let tail = json!({"replayTail": asked["replayTail"]});
                params.insert("_meta".into(), tail);
            }
            _ => {}
        }
        if let Some(chat) = params.get("sessionId") {
            let chat = chat.as_str().context("not a chat ID")?;
            if !self.enter(chat, pin).await {
                return Ok(refuse(
                    id,
                    NOT_FOUND,
                    "This chat wasn't started on a phone.",
                ));
            }
        }
        Ok(FromDevice::Pass(message))
    }

    async fn replies(
        &self,
        from_goose: &mut Source,
        writer: impl AsyncWrite,
        mut refused: tokio::sync::mpsc::UnboundedReceiver<Value>,
    ) -> Result<()> {
        let mut writer = std::pin::pin!(writer);
        loop {
            let line = tokio::select! {
                Some(refusal) = refused.recv() => refusal.to_string(),
                message = from_goose.next() => match message.context("goose hung up")?? {
                    Message::Text(text) => {
                        let message: Value = serde_json::from_str(&text)?;
                        // Only the reply to `session/new` has this.
                        self.learn(&message["result"]["sessionId"]);
                        message.to_string()
                    }
                    Message::Close(_) => bail!("goose hung up"),
                    _ => continue,
                },
            };
            writer.write_all(format!("{line}\n").as_bytes()).await?;
            writer.flush().await?;
        }
    }
}

fn tagged() -> Value {
    json!({"tags": {TAG.0: TAG.1}})
}

fn refuse(id: Option<Value>, code: i32, message: &str) -> FromDevice {
    let Some(id) = id else {
        return FromDevice::Ignore;
    };
    let error = json!({"code": code, "message": message});
    FromDevice::Refuse(json!({"jsonrpc": "2.0", "id": id, "error": error}))
}

/// The laptop's own requests to goose.
struct Caller {
    sink: Sink,
    source: Source,
    last_id: u64,
}

impl Caller {
    fn new((sink, source): (Sink, Source)) -> Self {
        Self {
            sink,
            source,
            last_id: 0,
        }
    }

    async fn stop(&mut self, chat: &str) -> Result<()> {
        let params = json!({"sessionId": chat});
        while self.is_running(chat).await? {
            let cancel = json!({"jsonrpc": "2.0", "method": "session/cancel", "params": params});
            self.sink.send(Message::text(cancel.to_string())).await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    async fn is_running(&mut self, chat: &str) -> Result<bool> {
        let params = json!({"sessionId": chat});
        let reply = self.call("_goose/unstable/session/info", params).await?;
        let run = reply.pointer("/session/_meta/goose/activeRunId");
        Ok(!run
            .context("goose didn't say whether a task is running")?
            .is_null())
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.last_id += 1;
        let id = self.last_id;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.sink.send(Message::text(request.to_string())).await?;
        loop {
            let Message::Text(text) = self.source.next().await.context("goose hung up")?? else {
                continue;
            };
            let mut reply: Value = serde_json::from_str(&text)?;
            if reply["id"] == id && reply.get("method").is_none() {
                if let Some(error) = reply.get("error") {
                    bail!("{method} failed: {error}");
                }
                return Ok(reply["result"].take());
            }
        }
    }
}
