//! Connects paired devices to the `goose serve --keep-runs` that this computer's own windows use.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;

use crate::trust::TrustedDevice;

const HANG_UP_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const METHOD_NOT_FOUND: i32 = -32601;
const NOT_FOUND: i32 = -32002;
/// The chats goose Desktop lists. The others belong to goose's own workings.
const LISTED: [&str; 2] = ["user", "scheduled"];

const ASKS: &str = "session/request_permission";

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
    tls: Option<Arc<rustls::ClientConfig>>,
    secret: String,
    folder: PathBuf,
    /// Held while a device is connected to goose, so its next connection starts only once
    /// goose has let go of the last one.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The chats devices asked goose to do something in since this started. Only having
    /// looked at a chat doesn't count, as its task may be the owner's.
    used: Mutex<HashMap<String, HashSet<String>>>,
}

enum FromDevice {
    Pass(Value),
    Refuse(Value),
    Ignore,
}

impl Agent {
    /// `address` is the WebSocket address of a `goose serve` on this computer. New chats
    /// work in `folder`, whatever a device asks for.
    pub fn new(
        address: impl Into<String>,
        secret: impl Into<String>,
        folder: PathBuf,
    ) -> Arc<Self> {
        Self::connecting(address.into(), None, secret.into(), folder)
    }

    /// Like `new`, for a goose that serves TLS with the certificate of this fingerprint.
    pub fn pinned(
        address: impl Into<String>,
        fingerprint: &str,
        secret: impl Into<String>,
        folder: PathBuf,
    ) -> Result<Arc<Self>> {
        let address = address.into();
        ensure!(
            address.starts_with("wss://"),
            "goose must be served over TLS"
        );
        let tls = Some(crate::tls::local_goose_config(fingerprint)?);
        Ok(Self::connecting(address, tls, secret.into(), folder))
    }

    fn connecting(
        address: String,
        tls: Option<Arc<rustls::ClientConfig>>,
        secret: String,
        folder: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            address,
            tls,
            secret,
            folder,
            turns: Mutex::default(),
            used: Mutex::default(),
        })
    }

    /// Connects to goose, and returns what ends when goose does.
    pub async fn watch(self: Arc<Self>) -> Result<impl Future<Output = ()>> {
        let mut goose = timeout(STOP_TIMEOUT, self.call_goose())
            .await
            .context("goose didn't answer")??;
        Ok(async move { while let Some(Ok(_)) = goose.source.next().await {} })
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
    /// running.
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
            let used = self.used.lock().expect("used lock poisoned");
            let used = used.iter().filter(|(_, devices)| wanted(devices));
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

    /// The folder of a chat that devices may open, `None` if there is no such chat.
    async fn folder_of(&self, chat: &str) -> Result<Option<Value>> {
        let lookup = async { self.call_goose().await?.info(chat).await };
        let session = timeout(STOP_TIMEOUT, lookup)
            .await
            .context("goose didn't answer")??;
        let kind = session.pointer("/_meta/sessionType");
        let listed = kind
            .and_then(Value::as_str)
            .is_some_and(|kind| LISTED.contains(&kind));
        Ok(listed.then(|| session["cwd"].clone()))
    }

    fn note_use(&self, chat: &str, pin: &str) {
        let mut used = self.used.lock().expect("used lock poisoned");
        let devices = used.entry(chat.to_string()).or_default();
        devices.insert(pin.to_string());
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
        let tls = self.tls.clone().map(Connector::Rustls);
        let (socket, _) = connect_async_tls_with_config(request, None, false, tls)
            .await
            .context("goose is not there")?;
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
            let known = Known::default();
            tokio::select! {
                () = hang_up.cancelled() => Ok(()),
                result = self.requests(reader, &mut to_goose, pin, &known, refusals) => result,
                result = self.replies(&mut from_goose, writer, &known, refused) => result,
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
        known: &Known,
        refusals: tokio::sync::mpsc::UnboundedSender<Value>,
    ) -> Result<()> {
        let reader = std::pin::pin!(reader);
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            match self.check(&line, pin, known).await? {
                FromDevice::Pass(message) => {
                    to_goose.send(Message::text(message.to_string())).await?;
                }
                FromDevice::Refuse(refusal) => refusals.send(refusal)?,
                FromDevice::Ignore => {}
            }
        }
        Ok(())
    }

    async fn check(&self, line: &str, pin: &str, known: &Known) -> Result<FromDevice> {
        let mut message: Value = serde_json::from_str(line)?;
        // A batch would need each of its messages checked, and Gosling doesn't send them.
        let fields = message.as_object_mut().context("not a single message")?;
        let Some(method) = fields.get("method") else {
            let question = fields.get("id").unwrap_or(&Value::Null).to_string();
            let mut questions = known.questions.lock().expect("questions lock poisoned");
            // An answer nobody asked for means nothing to goose.
            let Some(chat) = questions.remove(&question) else {
                return Ok(FromDevice::Ignore);
            };
            self.note_use(&chat, pin);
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
        // goose starts these as commands, without asking.
        if let Some(servers) = params.get_mut("mcpServers") {
            *servers = json!([]);
        }
        // A recipe in here could start commands too.
        let asked = params.remove("_meta").unwrap_or_default();
        let chat = match params.get("sessionId") {
            Some(chat) => Some(chat.as_str().context("not a chat ID")?.to_string()),
            None => None,
        };
        if let Some(chat) = &chat {
            let folder = if method != "session/load" && known.has_chat(chat) {
                Some(Value::Null)
            } else {
                self.folder_of(chat).await.unwrap_or_else(|error| {
                    tracing::warn!("could not look up a chat: {error:#}");
                    None
                })
            };
            let Some(folder) = folder else {
                return Ok(refuse(id, NOT_FOUND, "This chat isn't there any more."));
            };
            known.add_chat(chat);
            if method == "session/load" {
                // Any other folder would move the chat there.
                params.insert("cwd".into(), folder);
            }
        }
        match method.as_str() {
            // What a device claims to be able to do could change how goose works for the
            // windows that share its chats.
            "initialize" => {
                let goose = json!({"customNotifications": true, "sessionListChanges": true});
                let capabilities = json!({"_meta": {"goose": goose}});
                params.insert("clientCapabilities".into(), capabilities);
            }
            "session/new" => {
                params.insert("cwd".into(), json!(self.folder));
                params.insert("_meta".into(), json!({"client": "gosling"}));
            }
            "session/list" => {
                params.remove("cwd");
                params.insert("_meta".into(), json!({"types": LISTED}));
            }
            "session/load" => {
                let tail = json!({"replayTail": asked["replayTail"]});
                params.insert("_meta".into(), tail);
            }
            "session/prompt" => {
                self.note_use(chat.as_deref().context("no chat ID")?, pin);
            }
            _ => {}
        }
        Ok(FromDevice::Pass(message))
    }

    async fn replies(
        &self,
        from_goose: &mut Source,
        writer: impl AsyncWrite,
        known: &Known,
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
                        if let Some(chat) = message["result"]["sessionId"].as_str() {
                            known.add_chat(chat);
                        }
                        if message["method"] == ASKS {
                            known.add_question(&message);
                        }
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

/// What one connection has learned from goose.
#[derive(Default)]
struct Known {
    chats: Mutex<HashSet<String>>,
    /// The chats of the questions not answered yet.
    questions: Mutex<HashMap<String, String>>,
}

impl Known {
    fn has_chat(&self, chat: &str) -> bool {
        let chats = self.chats.lock().expect("chats lock poisoned");
        chats.contains(chat)
    }

    fn add_chat(&self, chat: &str) {
        let mut chats = self.chats.lock().expect("chats lock poisoned");
        chats.insert(chat.to_string());
    }

    fn add_question(&self, question: &Value) {
        let chat = question["params"]["sessionId"].as_str().unwrap_or_default();
        let mut questions = self.questions.lock().expect("questions lock poisoned");
        questions.insert(question["id"].to_string(), chat.to_string());
    }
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
        let session = self.info(chat).await?;
        // A deleted chat's task was stopped with it.
        if session.is_null() {
            return Ok(false);
        }
        let run = session.pointer("/_meta/goose/activeRunId");
        Ok(!run
            .context("goose didn't say whether a task is running")?
            .is_null())
    }

    /// What goose knows about a chat, null if there is no such chat.
    async fn info(&mut self, chat: &str) -> Result<Value> {
        let params = json!({"sessionId": chat});
        let mut reply = self.ask("_goose/unstable/session/info", params).await?;
        if reply["error"]["code"] == NOT_FOUND {
            return Ok(Value::Null);
        }
        if let Some(error) = reply.get("error") {
            bail!("goose could not look up a chat: {error}");
        }
        Ok(reply["result"]["session"].take())
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let mut reply = self.ask(method, params).await?;
        if let Some(error) = reply.get("error") {
            bail!("{method} failed: {error}");
        }
        Ok(reply["result"].take())
    }

    /// Returns goose's whole reply, which may be an error.
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value> {
        self.last_id += 1;
        let id = self.last_id;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.sink.send(Message::text(request.to_string())).await?;
        loop {
            let Message::Text(text) = self.source.next().await.context("goose hung up")?? else {
                continue;
            };
            let reply: Value = serde_json::from_str(&text)?;
            if reply["id"] == id && reply.get("method").is_none() {
                return Ok(reply);
            }
        }
    }
}
