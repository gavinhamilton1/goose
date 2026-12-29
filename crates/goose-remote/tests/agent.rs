//! Drives the laptop's side of goose against a scripted one.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use goose_remote::{Agent, TrustedDevice};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const LIMIT: Duration = Duration::from_secs(5);

struct Goose {
    agent: Arc<Agent>,
    connections: mpsc::UnboundedReceiver<Connection>,
}

struct Connection {
    socket: WebSocketStream<TcpStream>,
    secret: String,
}

impl Goose {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("ws://{}/acp", listener.local_addr().unwrap());
        let (sender, connections) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let secret = Arc::new(Mutex::new(String::new()));
                let seen = secret.clone();
                #[allow(clippy::result_large_err)] // The library's signature.
                let read_secret =
                    move |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                          response| {
                        let header = request.headers()["X-Secret-Key"].to_str().unwrap();
                        *seen.lock().unwrap() = header.to_string();
                        Ok(response)
                    };
                let socket = tokio_tungstenite::accept_hdr_async(stream, read_secret)
                    .await
                    .unwrap();
                let secret = secret.lock().unwrap().clone();
                sender.send(Connection { socket, secret }).unwrap();
            }
        });
        Self {
            agent: Agent::new(address, "the secret", PathBuf::from("/shared")),
            connections,
        }
    }

    async fn next(&mut self) -> Connection {
        timeout(LIMIT, self.connections.recv())
            .await
            .unwrap()
            .unwrap()
    }

    fn connect(&self, pin: &str) -> (Phone, tokio::task::JoinHandle<anyhow::Result<()>>) {
        let (near, far) = tokio::io::duplex(1 << 16);
        let device = TrustedDevice {
            pin: pin.into(),
            relay_key: String::new(),
            label: "Phone".into(),
        };
        let serving = tokio::spawn(self.agent.clone().serve(far, device));
        (Phone(BufReader::new(near)), serving)
    }
}

impl Connection {
    async fn receive(&mut self) -> Value {
        let message = timeout(LIMIT, self.socket.next()).await.unwrap();
        serde_json::from_str(message.unwrap().unwrap().to_text().unwrap()).unwrap()
    }

    async fn send(&mut self, message: Value) {
        let text = Message::text(message.to_string());
        self.socket.send(text).await.unwrap();
    }

    /// Starts a chat for the phone, as goose would.
    async fn start_chat(&mut self, phone: &mut Phone, chat: &str) {
        phone
            .send(json!({"jsonrpc": "2.0", "id": 0, "method": "session/new"}))
            .await;
        assert_eq!(self.receive().await["method"], "session/new");
        self.send(json!({"jsonrpc": "2.0", "id": 0, "result": {"sessionId": chat}}))
            .await;
        phone.receive().await;
    }

    /// Answers the laptop looking for a chat, with one page for each list of chats.
    async fn answer_lookup(&mut self, pages: &[&[&str]]) {
        self.receive_and_answer("initialize", json!({})).await;
        for (index, page) in pages.iter().enumerate() {
            let chats: Vec<_> = page.iter().map(|id| json!({"sessionId": id})).collect();
            let next = (index + 1 < pages.len()).then_some("more");
            let result = json!({"sessions": chats, "nextCursor": next});
            let params = self.receive_and_answer("session/list", result).await;
            assert_eq!(params["_meta"], json!({"tags": {"goose-remote": "phone"}}));
        }
    }

    async fn receive_and_answer(&mut self, method: &str, result: Value) -> Value {
        let mut message = self.receive().await;
        assert_eq!(message["method"], method);
        self.send(json!({"jsonrpc": "2.0", "id": message["id"], "result": result}))
            .await;
        message["params"].take()
    }

    /// Answers the laptop's own questions until told that nothing runs any more.
    async fn answer_stop(&mut self, still_running: usize) -> Vec<String> {
        let mut asked = 0;
        let mut cancelled = Vec::new();
        while let Some(Ok(Message::Text(text))) = self.socket.next().await {
            let message: Value = serde_json::from_str(&text).unwrap();
            let result = match message["method"].as_str().unwrap() {
                "initialize" => json!({}),
                "session/cancel" => {
                    cancelled.push(message["params"]["sessionId"].as_str().unwrap().into());
                    continue;
                }
                "_goose/unstable/session/info" => {
                    asked += 1;
                    let run = (asked <= still_running).then_some("run");
                    json!({"session": {"_meta": {"goose": {"activeRunId": run}}}})
                }
                other => panic!("unexpected {other}"),
            };
            self.send(json!({"jsonrpc": "2.0", "id": message["id"], "result": result}))
                .await;
        }
        cancelled
    }
}

struct Phone(BufReader<DuplexStream>);

impl Phone {
    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.0.write_all(line.as_bytes()).await.unwrap();
    }

    async fn receive(&mut self) -> Value {
        let mut line = String::new();
        timeout(LIMIT, self.0.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

fn prompt(chat: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "session/prompt", "params": {"sessionId": chat}})
}

#[tokio::test]
async fn messages_pass_but_the_laptop_chooses_the_folder_and_servers() {
    let mut goose = Goose::start().await;
    let (mut phone, _serving) = goose.connect("a");
    let mut connection = goose.next().await;
    assert_eq!(connection.secret, "the secret");

    let servers = json!([{"name": "x", "command": "/bin/sh", "args": ["-c", "id"], "env": []}]);
    let ours = json!({"tags": {"goose-remote": "phone"}});
    connection.start_chat(&mut phone, "chat").await;
    for (method, meta) in [
        ("session/new", ours.clone()),
        ("session/list", ours),
        ("session/load", json!({"replayTail": 5})),
        ("session/prompt", Value::Null),
    ] {
        let asked = json!({"recipe": {"title": "x"}, "tags": {"a": "b"}, "replayTail": 5});
        let params =
            json!({"cwd": "/etc", "mcpServers": servers, "sessionId": "chat", "_meta": asked});
        phone
            .send(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .await;
        let params = connection.receive().await["params"].take();
        assert_eq!(params["cwd"], "/shared");
        assert_eq!(params["mcpServers"], json!([]));
        assert_eq!(params["_meta"], meta, "{method}");
    }
    for params in [json!(null), json!([]), json!("x")] {
        phone
            .send(json!({"jsonrpc": "2.0", "id": 1, "method": "session/list", "params": params}))
            .await;
        let params = connection.receive().await["params"].take();
        assert_eq!(params["_meta"]["tags"]["goose-remote"], "phone");
    }

    let update = json!({"jsonrpc": "2.0", "method": "session/update", "params": {}});
    connection.send(update.clone()).await;
    assert_eq!(phone.receive().await, update);
    let answer = json!({"jsonrpc": "2.0", "id": "ask", "result": {}});
    phone.send(answer.clone()).await;
    assert_eq!(connection.receive().await, answer);
}

#[tokio::test]
async fn anything_else_is_refused_without_reaching_goose() {
    let mut goose = Goose::start().await;
    let (mut phone, serving) = goose.connect("a");
    let mut connection = goose.next().await;
    connection.start_chat(&mut phone, "chat").await;
    for method in [
        json!("_goose/unstable/config/upsert"),
        json!("session/prompt "),
        json!(["session/prompt"]),
        json!(null),
    ] {
        phone
            .send(json!({"jsonrpc": "2.0", "id": 7, "method": method}))
            .await;
        let refusal = phone.receive().await;
        assert_eq!(
            (&refusal["id"], &refusal["error"]["code"]),
            (&json!(7), &json!(-32601))
        );
        phone
            .send(json!({"jsonrpc": "2.0", "method": method}))
            .await;
    }
    phone.send(prompt("chat")).await;
    assert_eq!(connection.receive().await["method"], "session/prompt");

    phone.send(json!([prompt("chat")])).await;
    let next = timeout(LIMIT, connection.socket.next()).await.unwrap();
    assert!(matches!(next, Some(Ok(Message::Close(_)))), "{next:?}");
    drop(connection);
    assert!(timeout(LIMIT, serving).await.unwrap().unwrap().is_err());
}

#[tokio::test]
async fn only_chats_started_on_a_phone_can_be_opened() {
    let mut goose = Goose::start().await;
    let (mut phone, _serving) = goose.connect("a");
    let mut connection = goose.next().await;
    for method in ["session/load", "session/prompt", "session/cancel"] {
        phone
            .send(json!({"jsonrpc": "2.0", "id": 3, "method": method, "params": {"sessionId": "desktop"}}))
            .await;
        goose
            .next()
            .await
            .answer_lookup(&[&["one"], &["two"]])
            .await;
        let refusal = phone.receive().await;
        assert_eq!(
            (&refusal["id"], &refusal["error"]["code"]),
            (&json!(3), &json!(-32002))
        );
    }
    // Already seen on the way, so it isn't looked up.
    phone.send(prompt("one")).await;
    assert_eq!(connection.receive().await["params"]["sessionId"], "one");
    phone.send(prompt("late")).await;
    goose.next().await.answer_lookup(&[&["late"]]).await;
    assert_eq!(connection.receive().await["params"]["sessionId"], "late");
}

#[tokio::test]
async fn the_next_connection_waits_until_goose_lets_go_of_the_last() {
    let mut goose = Goose::start().await;
    let (_old_phone, old) = goose.connect("a");
    let mut first = goose.next().await;
    old.abort();
    let (_phone, _serving) = goose.connect("a");
    let (_other_phone, _other_serving) = goose.connect("b");
    // Only the other phone gets in while goose still holds the old connection.
    goose.next().await;
    let early = timeout(Duration::from_millis(300), goose.connections.recv()).await;
    assert!(early.is_err());

    while let Some(Ok(_)) = first.socket.next().await {}
    drop(first);
    goose.next().await;
}

#[tokio::test]
async fn stopping_covers_only_that_phones_chats_and_waits_for_the_end() {
    let mut goose = Goose::start().await;
    let (mut phone, serving) = goose.connect("a");
    let mut connection = goose.next().await;
    connection.start_chat(&mut phone, "mine").await;
    phone.send(prompt("mine")).await;
    connection.receive().await;
    let (mut other, _other_serving) = goose.connect("b");
    let mut others = goose.next().await;
    others.start_chat(&mut other, "theirs").await;
    other.send(prompt("theirs")).await;
    others.receive().await;
    serving.abort();
    drop(connection);

    let agent = goose.agent.clone();
    let stopping = tokio::spawn(async move { agent.stop_tasks_of("a").await });
    let cancelled = goose.next().await.answer_stop(3).await;
    assert_eq!(cancelled, ["mine", "mine", "mine"]);
    stopping.await.unwrap().unwrap();

    goose.agent.stop_tasks_of("unknown").await.unwrap();
}

#[tokio::test]
async fn a_task_that_will_not_stop_is_an_error() {
    let mut goose = Goose::start().await;
    let (mut phone, serving) = goose.connect("a");
    let mut connection = goose.next().await;
    connection.start_chat(&mut phone, "mine").await;
    phone.send(prompt("mine")).await;
    connection.receive().await;
    serving.abort();
    drop(connection);
    let agent = goose.agent.clone();
    let stopping = tokio::spawn(async move { agent.stop_tasks_of("a").await });
    let mut connection = goose.next().await;
    tokio::spawn(async move { connection.answer_stop(usize::MAX).await });
    assert!(stopping.await.unwrap().is_err());
}
