//! A run goes on when its connection is lost, and every client with the session open sees it.

#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common_tests::fixtures::{run_test, start_test_acp_server, TestAcpServer};
use futures::io::BufReader;
use futures::{AsyncBufReadExt, AsyncWriteExt};
use goose::config::GooseMode;
use goose::conversation::message::Message;
use goose::providers::base::{MessageStream, Provider, ProviderUsage, Usage};
use goose_test_support::TEST_MODEL;
use oi_kit_providers::errors::ProviderError;
use oi_kit_providers::model::ModelConfig;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const PATIENCE: Duration = Duration::from_secs(5);

type Reply = mpsc::UnboundedSender<Message>;

/// A model whose replies the test writes as they stream. Like some real model servers, it
/// gives every reply the same ID.
#[derive(Default)]
struct ScriptedModel {
    replies: Mutex<VecDeque<mpsc::UnboundedReceiver<Message>>>,
}

impl ScriptedModel {
    fn next_reply(&self) -> Reply {
        let (tx, rx) = mpsc::unbounded_channel();
        self.replies.lock().unwrap().push_back(rx);
        tx
    }
}

#[async_trait::async_trait]
impl Provider for ScriptedModel {
    fn get_name(&self) -> &str {
        "openai"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[rmcp::model::Tool],
    ) -> Result<MessageStream, ProviderError> {
        let mut reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call");
        Ok(Box::pin(async_stream::try_stream! {
            while let Some(message) = reply.recv().await {
                yield (Some(message), None);
            }
            yield (None, Some(ProviderUsage::new("test".to_string(), Usage::default())));
        }))
    }
}

struct Laptop {
    server: TestAcpServer,
    model: Arc<ScriptedModel>,
    folder: tempfile::TempDir,
    _data: tempfile::TempDir,
}

impl Laptop {
    async fn start(keep_runs: bool) -> Self {
        let data = tempfile::tempdir().unwrap();
        let model = Arc::new(ScriptedModel::default());
        let mut server = start_test_acp_server(
            "http://127.0.0.1:1",
            &["developer".to_string()],
            data.path(),
            GooseMode::Approve,
            None,
            TEST_MODEL,
            true,
        )
        .await;
        server.keep_runs = keep_runs;
        Self {
            server,
            model,
            folder: tempfile::tempdir().unwrap(),
            _data: data,
        }
    }

    async fn connect(&self) -> Phone {
        self.connect_with(json!({})).await
    }

    async fn connect_with(&self, goose: Value) -> Phone {
        let (transport, server) = self.server.serve_client().await;
        let (to_goose, from_goose) = transport.into_parts();
        let mut phone = Phone {
            to_goose: Box::new(to_goose),
            from_goose: BufReader::new(Box::new(from_goose)),
            server,
            next_id: 0,
            seen: Vec::new(),
        };
        phone
            .call(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {"_meta": {"goose": goose}}}),
            )
            .await;
        phone
    }

    async fn new_chat(&self, phone: &mut Phone) -> String {
        let chat = phone.new_chat(self.folder.path()).await;
        let provider: Arc<dyn Provider> = self.model.clone();
        self.server
            .services
            .update_provider(provider, ModelConfig::new(TEST_MODEL), &chat)
            .await
            .unwrap();
        chat
    }

    fn is_running(&self, chat: &str) -> bool {
        self.server.services.runtime.runs.is_active(chat)
    }

    async fn until_idle(&self, chat: &str) {
        tokio::time::timeout(PATIENCE, async {
            while self.is_running(chat) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the run never ended");
    }
}

struct Phone {
    to_goose: Box<dyn futures::AsyncWrite + Send + Unpin>,
    from_goose: BufReader<Box<dyn futures::AsyncRead + Send + Unpin>>,
    server: JoinHandle<()>,
    next_id: u64,
    seen: Vec<Value>,
}

impl Phone {
    async fn send(&mut self, message: Value) {
        self.to_goose
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        self.to_goose.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let reply = self
            .until(|message| message["id"] == id && message.get("method").is_none())
            .await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    async fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let mut line = String::new();
                let length = self.from_goose.read_line(&mut line).await.unwrap();
                assert!(length > 0, "goose closed the connection");
                let message: Value = serde_json::from_str(&line).unwrap();
                self.seen.push(message.clone());
                if wanted(&message) {
                    return message;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never arrived; saw {}", self.summary()))
    }

    async fn new_chat(&mut self, folder: &Path) -> String {
        let chat = self
            .call("session/new", json!({"cwd": folder, "mcpServers": []}))
            .await;
        chat["sessionId"].as_str().unwrap().to_string()
    }

    async fn prompt(&mut self, chat: &str, text: &str) -> u64 {
        let prompt = json!([{"type": "text", "text": text}]);
        self.request(
            "session/prompt",
            json!({"sessionId": chat, "prompt": prompt}),
        )
        .await
    }

    async fn reopen(&mut self, chat: &str, folder: &Path) {
        self.call(
            "session/load",
            json!({"sessionId": chat, "cwd": folder, "mcpServers": []}),
        )
        .await;
    }

    async fn until_text(&mut self, text: &str) {
        if !self.reply().contains(text) {
            self.until(|message| said(message).is_some_and(|said| said.contains(text)))
                .await;
        }
    }

    async fn until_asked(&mut self) -> Value {
        self.until(|message| message["method"] == "session/request_permission")
            .await
    }

    async fn answer(&mut self, question: &Value, option: &str) {
        let outcome = json!({"outcome": "selected", "optionId": option});
        self.send(json!({"jsonrpc": "2.0", "id": question["id"], "result": {"outcome": outcome}}))
            .await;
    }

    async fn until_run_ends(&mut self) {
        self.until(|message| {
            let update = &message["params"]["update"];
            update["sessionUpdate"] == "session_info_update"
                && update.pointer("/_meta/goose/activeRunId") == Some(&Value::Null)
        })
        .await;
    }

    /// Everything goose said to this phone, joined up.
    fn reply(&self) -> String {
        self.seen.iter().filter_map(said).collect()
    }

    fn summary(&self) -> String {
        self.seen
            .iter()
            .map(|message| message.to_string().chars().take(300).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn count(&self, update: &str) -> usize {
        self.seen
            .iter()
            .filter(|message| message["params"]["update"]["sessionUpdate"] == update)
            .count()
    }

    /// The network goes away, without a goodbye.
    async fn vanish(self) {
        let Phone {
            to_goose,
            from_goose,
            server,
            ..
        } = self;
        // Goose sees the end of the stream before its own writes start to fail.
        drop(to_goose);
        tokio::time::timeout(PATIENCE, server)
            .await
            .expect("the connection should end")
            .unwrap();
        drop(from_goose);
    }
}

fn said(message: &Value) -> Option<&str> {
    let update = &message["params"]["update"];
    (update["sessionUpdate"] == "agent_message_chunk")
        .then(|| update["content"]["text"].as_str())
        .flatten()
}

fn text(text: &str) -> Message {
    Message::assistant().with_id("reply").with_text(text)
}

fn shell(command: &str) -> Message {
    let call = rmcp::model::CallToolRequestParams::new("shell")
        .with_arguments(rmcp::object!({"command": command}));
    Message::assistant()
        .with_id("reply")
        .with_tool_request("call-1", Ok(call))
}

#[test]
fn a_reply_goes_on_and_the_next_client_sees_all_of_it_once() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone.vanish().await;

        reply.send(text("two ")).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(laptop.is_running(&chat));

        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        phone.until_text("two ").await;
        reply.send(text("three")).unwrap();
        drop(reply);
        phone.until_run_ends().await;

        assert_eq!(phone.reply(), "one two three");
        assert_eq!(phone.count("user_message_chunk"), 1);
    });
}

#[test]
fn a_reply_that_finished_unwatched_is_in_the_history_once() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone.vanish().await;
        reply.send(text("two")).unwrap();
        drop(reply);
        laptop.until_idle(&chat).await;

        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        assert_eq!(phone.reply(), "one two");

        let reply = laptop.model.next_reply();
        reply.send(text(" again")).unwrap();
        drop(reply);
        let prompt = phone.prompt(&chat, "more").await;
        let done = phone.until(|message| message["id"] == prompt).await;
        assert_eq!(done["result"]["stopReason"], "end_turn");
    });
}

#[test]
fn a_question_waits_for_the_next_client() {
    run_test(async {
        for asked_while_away in [false, true] {
            let laptop = Laptop::start(true).await;
            let first = laptop.model.next_reply();
            let second = laptop.model.next_reply();
            let mut phone = laptop.connect().await;
            let chat = laptop.new_chat(&mut phone).await;
            phone.prompt(&chat, "make a file").await;
            if !asked_while_away {
                first.send(shell("touch made")).unwrap();
                drop(first);
                phone.until_asked().await;
                phone.vanish().await;
            } else {
                phone
                    .until(|message| message.to_string().contains("run_"))
                    .await;
                phone.vanish().await;
                first.send(shell("touch made")).unwrap();
                drop(first);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(laptop.is_running(&chat));
            let made = laptop.folder.path().join("made");
            assert!(!made.exists(), "ran without permission");

            let mut phone = laptop.connect().await;
            phone.reopen(&chat, laptop.folder.path()).await;
            let asked = phone
                .seen
                .iter()
                .find(|message| message["method"] == "session/request_permission")
                .cloned();
            let question = match asked {
                Some(question) => question,
                None => phone.until_asked().await,
            };
            phone.answer(&question, "allow_once").await;
            second.send(text("made it")).unwrap();
            drop(second);
            phone.until_run_ends().await;

            assert!(made.exists());
            assert_eq!(phone.reply(), "made it");
            assert_eq!(phone.count("tool_call"), 1, "{}", phone.summary());
            let questions = phone
                .seen
                .iter()
                .filter(|message| message["method"] == "session/request_permission");
            assert_eq!(questions.count(), 1);
        }
    });
}

#[test]
fn a_tool_result_from_while_nobody_watched_arrives_once() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let first = laptop.model.next_reply();
        let second = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "look").await;
        first.send(shell("sleep 0.3; echo found")).unwrap();
        drop(first);
        let question = phone.until_asked().await;
        phone.answer(&question, "allow_once").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        phone.vanish().await;
        second.send(text("looking ")).unwrap();
        tokio::time::sleep(Duration::from_millis(700)).await;

        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        second.send(text("done")).unwrap();
        drop(second);
        phone.until_run_ends().await;

        assert_eq!(phone.reply(), "looking done");
        let results = phone.seen.iter().filter(|message| {
            message["params"]["update"]["status"] == "completed"
                && message.to_string().contains("found")
        });
        assert_eq!(results.count(), 1, "{}", phone.summary());
    });
}

#[test]
fn a_prompt_goes_through_when_the_client_leaves_right_after_sending_it() {
    run_test(async {
        for _ in 0..20 {
            let laptop = Laptop::start(true).await;
            let reply = laptop.model.next_reply();
            reply.send(text("done")).unwrap();
            drop(reply);
            let mut phone = laptop.connect().await;
            let chat = laptop.new_chat(&mut phone).await;
            phone.prompt(&chat, "hello").await;
            phone
                .until(|message| message.to_string().contains("run_"))
                .await;
            phone.vanish().await;
            laptop.until_idle(&chat).await;

            let mut phone = laptop.connect().await;
            phone.reopen(&chat, laptop.folder.path()).await;
            assert_eq!(phone.reply(), "done");
        }
    });
}

#[test]
fn the_next_client_can_stop_it() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone.vanish().await;

        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        phone
            .send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": chat}}))
            .await;
        laptop.until_idle(&chat).await;
    });
}

#[test]
fn opening_a_chat_someone_is_watching_shows_the_run_to_both() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        let prompt = phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;

        let mut other = laptop.connect().await;
        other.reopen(&chat, laptop.folder.path()).await;
        reply.send(text("two")).unwrap();
        drop(reply);
        let done = phone.until(|message| message["id"] == prompt).await;

        assert_eq!(done["result"]["stopReason"], "end_turn");
        assert_eq!(phone.reply(), "one two");
        other.until_run_ends().await;
        assert_eq!(other.reply(), "one two");
        assert_eq!(other.count("user_message_chunk"), 1);
    });
}

#[test]
fn a_task_started_on_either_client_shows_on_both() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let mut desktop = laptop.connect().await;
        let chat = laptop.new_chat(&mut desktop).await;
        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;

        for (asks, reads) in [(true, "from desktop"), (false, "from phone")] {
            let (sender, watcher) = if asks {
                (&mut desktop, &mut phone)
            } else {
                (&mut phone, &mut desktop)
            };
            let reply = laptop.model.next_reply();
            sender.seen.clear();
            watcher.seen.clear();
            let prompt = sender.prompt(&chat, reads).await;
            watcher
                .until(|message| {
                    let update = &message["params"]["update"];
                    update["sessionUpdate"] == "user_message_chunk"
                        && update["content"]["text"] == reads
                })
                .await;
            reply.send(text("one ")).unwrap();
            watcher.until_text("one ").await;
            reply.send(text("two")).unwrap();
            drop(reply);
            watcher.until_run_ends().await;
            sender.until(|message| message["id"] == prompt).await;
            assert_eq!(watcher.reply(), "one two");
            assert_eq!(sender.reply(), "one two");
            assert_eq!(sender.count("user_message_chunk"), 0);
        }
    });
}

#[test]
fn either_client_can_answer_and_only_the_first_answer_counts() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let first = laptop.model.next_reply();
        let second = laptop.model.next_reply();
        let mut desktop = laptop.connect().await;
        let chat = laptop.new_chat(&mut desktop).await;
        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        let prompt = desktop.prompt(&chat, "make a file").await;
        first.send(shell("touch made")).unwrap();
        drop(first);
        let on_desktop = desktop.until_asked().await;
        let on_phone = phone.until_asked().await;

        phone.answer(&on_phone, "allow_once").await;
        let answered = desktop
            .until(|message| {
                message
                    .pointer("/params/update/_meta/goose/answeredQuestion")
                    .is_some()
            })
            .await;
        assert_eq!(
            answered["params"]["update"]["_meta"]["goose"]["answeredQuestion"],
            on_desktop["params"]["toolCall"]["toolCallId"]
        );
        desktop.answer(&on_desktop, "reject_once").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        second.send(text("made it")).unwrap();
        drop(second);
        let done = desktop.until(|message| message["id"] == prompt).await;
        phone.until_run_ends().await;

        assert_eq!(done["result"]["stopReason"], "end_turn");
        assert!(laptop.folder.path().join("made").exists());
        assert_eq!(phone.reply(), "made it");
    });
}

#[test]
fn either_client_can_stop_a_task_and_the_other_sees_it_end() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut desktop = laptop.connect().await;
        let chat = laptop.new_chat(&mut desktop).await;
        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;
        let prompt = desktop.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone
            .send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": chat}}))
            .await;
        phone.until_run_ends().await;
        let done = desktop.until(|message| message["id"] == prompt).await;
        assert_eq!(done["result"]["stopReason"], "cancelled");
    });
}

#[test]
fn opening_a_chat_just_as_a_task_starts_misses_and_repeats_nothing() {
    run_test(async {
        for round in 0..25 {
            let laptop = Laptop::start(true).await;
            let reply = laptop.model.next_reply();
            let mut desktop = laptop.connect().await;
            let chat = laptop.new_chat(&mut desktop).await;
            let mut phone = laptop.connect().await;
            desktop.prompt(&chat, "hello").await;
            tokio::time::sleep(Duration::from_micros(round * 400)).await;
            reply.send(text("one ")).unwrap();
            phone.reopen(&chat, laptop.folder.path()).await;
            reply.send(text("two")).unwrap();
            drop(reply);
            phone.until_run_ends().await;

            let starts_afresh = phone.seen.iter().rposition(|message| {
                message.pointer("/params/update/_meta/goose/replayStarted") == Some(&json!(true))
            });
            phone.seen.drain(..starts_afresh.unwrap());
            assert_eq!(
                phone.reply(),
                "one two",
                "round {round}\n{}",
                phone.summary()
            );
            assert_eq!(
                phone.count("user_message_chunk"),
                1,
                "round {round}\n{}",
                phone.summary()
            );
        }
    });
}

fn hears<'a>(chat: &'a str, key: &'a str) -> impl Fn(&Value) -> bool + 'a {
    move |message| {
        message["params"]["sessionId"] == chat
            && message["params"]["update"]["_meta"]["goose"][key] == true
    }
}

#[test]
fn a_client_that_asks_hears_about_chats_it_does_not_have_open() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let mut desktop = laptop
            .connect_with(json!({"customNotifications": true, "sessionListChanges": true}))
            .await;
        let mut quiet = laptop.connect().await;
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        let reply = laptop.model.next_reply();
        reply.send(text("done")).unwrap();
        drop(reply);
        phone.prompt(&chat, "hello").await;
        desktop.until(hears(&chat, "listChanged")).await;
        laptop.until_idle(&chat).await;

        phone
            .call(
                "_goose/unstable/session/rename",
                json!({"sessionId": chat, "title": "Renamed"}),
            )
            .await;
        desktop
            .until(|message| message["params"]["update"]["title"] == "Renamed")
            .await;
        desktop.seen.clear();
        phone
            .call("session/delete", json!({"sessionId": chat}))
            .await;
        desktop.until(hears(&chat, "listChanged")).await;
        assert_eq!(desktop.reply(), "");

        quiet.call("session/list", json!({})).await;
        assert!(
            !quiet.summary().contains("listChanged"),
            "{}",
            quiet.summary()
        );
    });
}

#[test]
fn a_client_is_told_to_reload_when_another_one_edits_the_history() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        reply.send(text("done")).unwrap();
        drop(reply);
        let mut desktop = laptop.connect().await;
        let chat = laptop.new_chat(&mut desktop).await;
        let prompt = desktop.prompt(&chat, "hello").await;
        desktop.until(|message| message["id"] == prompt).await;
        let mut phone = laptop.connect().await;
        phone.reopen(&chat, laptop.folder.path()).await;

        desktop
            .call(
                "_goose/unstable/session/conversation/truncate",
                json!({"sessionId": chat, "truncateFrom": 0}),
            )
            .await;
        phone.until(hears(&chat, "historyChanged")).await;
        phone.seen.clear();
        phone.reopen(&chat, laptop.folder.path()).await;
        assert_eq!(phone.reply(), "");
    });
}

#[test]
fn each_client_sees_its_own_projects_recipes() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        for name in ["first", "second"] {
            let recipes = laptop.folder.path().join(name).join(".goose/recipes");
            std::fs::create_dir_all(&recipes).unwrap();
            let recipe = json!({"title": name, "description": name, "prompt": "hi"});
            std::fs::write(recipes.join("mine.json"), recipe.to_string()).unwrap();
        }
        for (name, other) in [("first", "second"), ("second", "first")] {
            let folder = laptop.folder.path().join(name);
            let mut window = laptop.connect_with(json!({"projectFolder": folder})).await;
            let recipes = window
                .call("_goose/unstable/recipes/list", json!({}))
                .await
                .to_string();
            assert!(
                recipes.contains(&format!("{name}/.goose/recipes/mine.json")),
                "{recipes}"
            );
            assert!(!recipes.contains(&format!("{other}/.goose/recipes/mine.json")));
        }
    });
}

#[test]
fn closing_the_session_stops_the_run() {
    run_test(async {
        let laptop = Laptop::start(true).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone
            .request("session/close", json!({"sessionId": chat}))
            .await;
        laptop.until_idle(&chat).await;
    });
}

#[test]
fn losing_the_connection_stops_the_run_unless_the_host_keeps_runs() {
    run_test(async {
        let laptop = Laptop::start(false).await;
        let reply = laptop.model.next_reply();
        let mut phone = laptop.connect().await;
        let chat = laptop.new_chat(&mut phone).await;
        phone.prompt(&chat, "hello").await;
        reply.send(text("one ")).unwrap();
        phone.until_text("one ").await;
        phone.vanish().await;

        laptop.until_idle(&chat).await;
        tokio::time::timeout(PATIENCE, reply.closed())
            .await
            .expect("the model call should have been dropped");
    });
}
