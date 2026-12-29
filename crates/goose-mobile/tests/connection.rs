//! Drives the phone's side against a scripted agent.

use std::time::Duration;

use goose_mobile::{Connection, Event, GoslingError};
use serde_json::{json, Value};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::time::timeout;

struct Laptop {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    writer: WriteHalf<DuplexStream>,
}

impl Laptop {
    async fn receive(&mut self) -> Value {
        let line = timeout(Duration::from_secs(5), self.lines.next_line()).await;
        serde_json::from_str(&line.unwrap().unwrap().unwrap()).unwrap()
    }

    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.writer.write_all(line.as_bytes()).await.unwrap();
    }

    async fn reply(&mut self, request: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
            .await;
    }

    async fn update(&mut self, update: Value) {
        let params = json!({"sessionId": "chat", "update": update});
        self.send(json!({"jsonrpc": "2.0", "method": "session/update", "params": params}))
            .await;
    }

    async fn say(&mut self, kind: &str, text: &str) {
        let content = json!({"type": "text", "text": text});
        self.update(json!({"sessionUpdate": kind, "content": content}))
            .await;
    }

    async fn running(&mut self, run: Option<&str>) {
        let meta = json!({"goose": {"activeRunId": run}});
        self.update(json!({"sessionUpdate": "session_info_update", "_meta": meta}))
            .await;
    }

    async fn ask(&mut self, id: &str, command: &str) {
        let options: Vec<Value> = ["allow_always", "allow_once", "reject_once", "reject_always"]
            .iter()
            .map(|kind| json!({"optionId": format!("id-{kind}"), "name": kind, "kind": kind}))
            .collect();
        let call = json!({"toolCallId": id, "title": "shell", "rawInput": {"command": command}});
        let params = json!({"sessionId": "chat", "toolCall": call, "options": options});
        self.send(json!({
            "jsonrpc": "2.0", "id": format!("ask-{id}"),
            "method": "session/request_permission", "params": params,
        }))
        .await;
    }
}

async fn connected() -> (Connection, Laptop) {
    let (near, far) = tokio::io::duplex(1 << 16);
    let (reader, writer) = tokio::io::split(far);
    let mut laptop = Laptop {
        lines: BufReader::new(reader).lines(),
        writer,
    };
    let greet = async {
        let hello = laptop.receive().await;
        assert_eq!(hello["method"], "initialize");
        let info = json!({"name": "goose", "version": "1.2.3"});
        laptop
            .reply(&hello, json!({"protocolVersion": 1, "agentInfo": info}))
            .await;
    };
    let (connection, ()) = tokio::join!(Connection::over(near), greet);
    (connection.unwrap(), laptop)
}

async fn next(connection: &Connection) -> Option<Event> {
    timeout(Duration::from_secs(5), connection.next_event())
        .await
        .expect("no event")
}

#[tokio::test]
async fn a_reply_arrives_in_order() {
    let (connection, mut laptop) = connected().await;
    assert_eq!(connection.agent().version, "1.2.3");

    let start = async {
        let request = laptop.receive().await;
        assert_eq!(request["method"], "session/new");
        laptop.reply(&request, json!({"sessionId": "chat"})).await;
    };
    let (chat, ()) = tokio::join!(connection.start_chat(), start);
    connection.send_prompt(chat.unwrap(), "hi".into()).unwrap();

    let prompt = laptop.receive().await;
    assert_eq!(prompt["params"]["prompt"][0]["text"], "hi");
    for text in ["Hel", "lo"] {
        let content = json!({"type": "text", "text": text});
        laptop
            .update(json!({"sessionUpdate": "agent_message_chunk", "content": content}))
            .await;
    }
    laptop
        .update(json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "ls"}))
        .await;
    laptop
        .update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "failed"}))
        .await;
    laptop
        .reply(&prompt, json!({"stopReason": "end_turn"}))
        .await;

    let text = |text: &str| Some(Event::Text { text: text.into() });
    assert_eq!(next(&connection).await, text("Hel"));
    assert_eq!(next(&connection).await, text("lo"));
    let (id, title) = ("t".to_string(), "ls".to_string());
    let started = Event::ToolStarted {
        id: id.clone(),
        title,
    };
    assert_eq!(next(&connection).await, Some(started));
    let succeeded = false;
    assert_eq!(
        next(&connection).await,
        Some(Event::ToolFinished { id, succeeded })
    );
    assert!(matches!(
        next(&connection).await,
        Some(Event::Finished { .. })
    ));
}

#[tokio::test]
async fn an_answer_applies_once_and_never_means_always() {
    let (connection, mut laptop) = connected().await;
    for (id, allow, expected) in [("a", true, "id-allow_once"), ("b", false, "id-reject_once")] {
        laptop.ask(id, "rm -rf build").await;
        let Some(Event::ApprovalNeeded { details, .. }) = next(&connection).await else {
            panic!("expected an approval");
        };
        assert!(details.contains("rm -rf build"));
        connection.answer(id.into(), allow).unwrap();
        let answer = laptop.receive().await;
        assert_eq!(answer["id"], format!("ask-{id}"));
        assert_eq!(answer["result"]["outcome"]["optionId"], expected);
        assert!(connection.answer(id.into(), true).is_err());
    }
}

#[tokio::test]
async fn hidden_characters_in_a_command_are_shown() {
    let (connection, mut laptop) = connected().await;
    laptop.ask("a", "ls \u{202e}txt.exe").await;
    let Some(Event::ApprovalNeeded { details, .. }) = next(&connection).await else {
        panic!("expected an approval");
    };
    assert!(details.contains("\\u{202e}txt.exe"), "{details}");
}

#[tokio::test]
async fn stopping_withdraws_waiting_approvals() {
    let (connection, mut laptop) = connected().await;
    laptop.ask("a", "ls").await;
    next(&connection).await;
    connection.stop("chat".into()).unwrap();
    let answer = laptop.receive().await;
    assert_eq!(answer["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(laptop.receive().await["method"], "session/cancel");
    assert!(connection.answer("a".into(), true).is_err());
}

#[tokio::test]
async fn losing_the_laptop_ends_the_events() {
    let (connection, mut laptop) = connected().await;
    connection.send_prompt("chat".into(), "hi".into()).unwrap();
    laptop.receive().await;
    drop(laptop);
    assert_eq!(next(&connection).await, None);
    assert!(connection.start_chat().await.is_err());
}

#[tokio::test]
async fn disconnecting_releases_everyone_waiting() {
    let (connection, mut laptop) = connected().await;
    let hang_up = async {
        laptop.receive().await;
        connection.disconnect();
    };
    let (chat, event, ()) = tokio::join!(connection.start_chat(), next(&connection), hang_up);
    assert!(chat.is_err());
    assert_eq!(event, None);
}

#[tokio::test]
async fn reopening_a_chat_catches_up_with_a_running_turn() {
    let (connection, mut laptop) = connected().await;
    connection.open_chat("chat".into()).unwrap();
    let load = laptop.receive().await;
    assert_eq!(load["method"], "session/load");
    assert_eq!(load["params"]["sessionId"], "chat");

    laptop.say("user_message_chunk", "count").await;
    laptop.say("agent_message_chunk", "one ").await;
    laptop.running(Some("run")).await;
    laptop.reply(&load, json!({})).await;
    laptop.say("user_message_chunk", "ignored").await;
    laptop.say("agent_message_chunk", "two").await;
    laptop.running(None).await;

    let text = |text: &str| Event::Text { text: text.into() };
    let expected = [
        Event::UserText {
            text: "count".into(),
        },
        text("one "),
        Event::Working,
        Event::Opened,
        text("two"),
        Event::Finished {
            reason: "EndTurn".into(),
        },
    ];
    for event in expected {
        assert_eq!(next(&connection).await, Some(event));
    }

    // A turn this connection starts itself ends with its own reply, and only once.
    connection
        .send_prompt("chat".into(), "more".into())
        .unwrap();
    let prompt = laptop.receive().await;
    laptop.running(Some("run 2")).await;
    laptop.running(None).await;
    laptop
        .reply(&prompt, json!({"stopReason": "max_tokens"}))
        .await;
    let reason = "MaxTokens".into();
    assert_eq!(next(&connection).await, Some(Event::Finished { reason }));
}

#[tokio::test]
async fn a_reopened_turn_can_be_stopped() {
    let (connection, mut laptop) = connected().await;
    connection.open_chat("chat".into()).unwrap();
    let load = laptop.receive().await;
    laptop.running(Some("run")).await;
    laptop.reply(&load, json!({})).await;
    assert_eq!(next(&connection).await, Some(Event::Working));
    assert_eq!(next(&connection).await, Some(Event::Opened));
    connection.stop("chat".into()).unwrap();
    assert_eq!(laptop.receive().await["method"], "session/cancel");
    laptop.running(None).await;
    let reason = "Cancelled".into();
    assert_eq!(next(&connection).await, Some(Event::Finished { reason }));
}

#[tokio::test]
async fn a_chat_that_is_gone_is_reported() {
    let (connection, mut laptop) = connected().await;
    connection.open_chat("chat".into()).unwrap();
    let load = laptop.receive().await;
    let error = json!({"code": -32002, "message": "Resource not found"});
    laptop
        .send(json!({"jsonrpc": "2.0", "id": load["id"], "error": error}))
        .await;
    let message = "Resource not found".into();
    assert_eq!(next(&connection).await, Some(Event::OpenFailed { message }));
}

#[test]
fn a_removed_phone_is_told_to_pair_again() {
    let error = GoslingError::from(anyhow::Error::from(goose_remote::DeviceRefused));
    assert!(matches!(error, GoslingError::NotAccepted));
}
