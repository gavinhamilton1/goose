use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use agent_client_protocol_schema::v1::{
    CancelNotification, ContentBlock, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, Meta, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate, StopReason, ToolCallStatus,
};
use agent_client_protocol_schema::ProtocolVersion;
use anyhow::{anyhow, Context, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::GoslingError;

const METHOD_NOT_FOUND: i32 = -32601;
/// About how much of a reopened chat to fetch.
const REPLAYED_MESSAGES: u32 = 100;

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AgentInfo {
    pub name: String,
    pub version: String,
}

/// A chat on the laptop, wherever it was started.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub folder: String,
    /// In seconds since 1970, if goose knows.
    pub updated_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ChatPage {
    pub chats: Vec<Chat>,
    /// Where the next page starts, if there is one.
    pub next: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum Event {
    /// The chat being opened follows from its beginning. Events before this one belong to
    /// what was open earlier.
    Opening,
    /// Something the owner said, when a chat is opened or from another device.
    UserText {
        text: String,
    },
    /// The next piece of the reply.
    Text {
        text: String,
    },
    ToolStarted {
        id: String,
        title: String,
    },
    ToolFinished {
        id: String,
        succeeded: bool,
    },
    /// goose is waiting for [`Connection::answer`].
    ApprovalNeeded {
        id: String,
        title: String,
        details: String,
    },
    /// An approval was answered on another device.
    ApprovalEnded {
        id: String,
    },
    /// goose is working on something this connection didn't ask for. `Finished` follows later.
    Working,
    /// Everything said so far in the reopened chat has been reported.
    Opened,
    /// The chat can't be reopened.
    OpenFailed {
        message: String,
    },
    /// The turn ended.
    Finished {
        reason: String,
    },
    Failed {
        message: String,
    },
    /// What was said in the open chat has changed, so it has to be opened again.
    Outdated,
    /// The list of chats has changed.
    ChatsChanged,
}

/// Who is waiting for the reply to a request.
enum Waiting {
    Caller(oneshot::Sender<Result<Value>>),
    /// Reported as an event, so it stays in order with the text before it.
    Turn {
        chat: String,
    },
    /// Also reported as an event.
    Opening,
}

struct Approval {
    request_id: Value,
    options: Vec<PermissionOption>,
}

#[derive(Default)]
struct State {
    last_id: u64,
    waiting: HashMap<u64, Waiting>,
    approvals: HashMap<String, Approval>,
    /// The chat on screen. goose also reports on others that were open before.
    chat: Option<String>,
    /// How often the chat on screen was left.
    departures: u64,
    opening: Option<Opening>,
    is_running: bool,
    /// A turn that this connection didn't start, so its end isn't a reply to a request.
    others_turn: OthersTurn,
}

#[derive(Clone, Copy, PartialEq)]
enum Opening {
    /// What arrives now was sent before goose began to send the chat.
    Requested,
    Started,
}

impl State {
    fn leave_chat(&mut self) {
        self.chat = None;
        self.departures += 1;
        self.opening = None;
        self.is_running = false;
        self.others_turn = OthersTurn::None;
        self.approvals.clear();
        self.waiting
            .retain(|_, waiting| matches!(waiting, Waiting::Caller(_)));
    }

    fn shows(&self, chat: &str) -> bool {
        self.chat.as_deref() == Some(chat) && self.opening != Some(Opening::Requested)
    }

    fn has_own_turn(&self) -> bool {
        let mut waiting = self.waiting.values();
        waiting.any(|waiting| match waiting {
            Waiting::Turn { chat } => self.chat.as_ref() == Some(chat),
            _ => false,
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum OthersTurn {
    #[default]
    None,
    Running,
    Stopping,
}

/// A live connection to goose. Dropping it disconnects.
#[derive(uniffi::Object)]
pub struct Connection {
    agent: AgentInfo,
    link: Link,
    closing: CancellationToken,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    _running: AbortOnDropHandle<()>,
}

/// ACP's JSON-RPC messages, one per line. The official library isn't used
/// because it also starts agent processes, which doesn't build for iOS.
#[derive(Clone)]
struct Link {
    state: Arc<Mutex<State>>,
    outgoing: mpsc::UnboundedSender<Value>,
}

impl Link {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("lock poisoned")
    }

    fn send(&self, message: Value) -> Result<()> {
        self.outgoing
            .send(message)
            .map_err(|_| anyhow!("The connection to your laptop was lost."))
    }

    fn request(&self, method: &str, params: impl Serialize, waiting: Waiting) -> Result<()> {
        let params = serde_json::to_value(params)?;
        let id = {
            let mut state = self.state();
            state.last_id += 1;
            let id = state.last_id;
            state.waiting.insert(id, waiting);
            id
        };
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, params: impl Serialize) -> Result<T> {
        let (sender, reply) = oneshot::channel();
        self.request(method, params, Waiting::Caller(sender))?;
        let reply = reply
            .await
            .context("The connection to your laptop was lost.")??;
        Ok(serde_json::from_value(reply)?)
    }

    fn respond(&self, approval: Approval, outcome: RequestPermissionOutcome) -> Result<()> {
        let result = serde_json::to_value(RequestPermissionResponse::new(outcome))?;
        self.send(json!({"jsonrpc": "2.0", "id": approval.request_id, "result": result}))
    }

    /// Returns the events this message causes.
    fn receive(&self, line: &str) -> Result<Vec<Event>> {
        let mut message: Value = serde_json::from_str(line)?;
        let id = message["id"].take();
        let params = message["params"].take();
        let Some(method) = message["method"].as_str() else {
            let waiting = id.as_u64().and_then(|id| self.state().waiting.remove(&id));
            let result = match message.get_mut("error") {
                Some(error) => Err(anyhow!("{}", describe(error))),
                None => Ok(message["result"].take()),
            };
            return Ok(match waiting {
                Some(Waiting::Caller(caller)) => {
                    let _ = caller.send(result);
                    vec![]
                }
                Some(Waiting::Turn { chat }) if self.state().chat.as_ref() == Some(&chat) => {
                    self.turn_ended(result)
                }
                Some(Waiting::Turn { .. }) => vec![],
                Some(Waiting::Opening) => self.opened(result),
                None => vec![],
            });
        };
        match method {
            // goose may add kinds of update this version doesn't know.
            "session/update" => Ok(serde_json::from_value::<SessionNotification>(params)
                .map(|notification| self.updated(notification))
                .unwrap_or_default()),
            "session/request_permission" => {
                let request: RequestPermissionRequest = serde_json::from_value(params)?;
                // Left unanswered, as another device may still answer it. Opening the chat
                // asks again.
                if !self.state().shows(&request.session_id.0) {
                    return Ok(vec![]);
                }
                let id_in_app = request.tool_call.tool_call_id.to_string();
                let title = request.tool_call.fields.title.as_deref();
                let event = Event::ApprovalNeeded {
                    id: id_in_app.clone(),
                    title: visible(title.unwrap_or("Use a tool")),
                    details: details(&request),
                };
                let approval = Approval {
                    request_id: id,
                    options: request.options,
                };
                self.state().approvals.insert(id_in_app, approval);
                Ok(vec![event])
            }
            _ if id.is_null() => Ok(vec![]),
            _ => {
                let error = json!({"code": METHOD_NOT_FOUND, "message": "not supported"});
                self.send(json!({"jsonrpc": "2.0", "id": id, "error": error}))?;
                Ok(vec![])
            }
        }
    }

    fn updated(&self, notification: SessionNotification) -> Vec<Event> {
        let chat = notification.session_id.0;
        let info = match notification.update {
            SessionUpdate::SessionInfoUpdate(info) => info,
            update if self.state().shows(&chat) => return event_for(update).into_iter().collect(),
            _ => return vec![],
        };
        let mut events = Vec::new();
        if !info.title.is_undefined() {
            events.push(Event::ChatsChanged);
        }
        let Some(news) = info.meta.as_ref().and_then(|meta| meta.get("goose")) else {
            return events;
        };
        if news["listChanged"] == true {
            events.push(Event::ChatsChanged);
        }
        let mut state = self.state();
        if state.chat.as_deref() != Some(&*chat) {
            return events;
        }
        if news["replayStarted"] == true && state.opening.is_some() {
            state.opening = Some(Opening::Started);
            events.push(Event::Opening);
        }
        if !state.shows(&chat) {
            return events;
        }
        if news["historyChanged"] == true {
            events.push(Event::Outdated);
        }
        if let Some(id) = news["answeredQuestion"].as_str() {
            if state.approvals.remove(id).is_some() {
                events.push(Event::ApprovalEnded { id: id.into() });
            }
        }
        if let Some(run) = news.get("activeRunId") {
            events.extend(state.run_changed(!run.is_null()));
        }
        events
    }

    fn opened(&self, result: Result<Value>) -> Vec<Event> {
        let mut state = self.state();
        let opening = state.opening.take();
        match result {
            Ok(_) if opening == Some(Opening::Started) => vec![Event::Opened],
            Ok(_) => vec![Event::Opening, Event::Opened],
            Err(error) => {
                state.leave_chat();
                let message = format!("{error:#}");
                vec![Event::OpenFailed { message }]
            }
        }
    }

    fn turn_ended(&self, result: Result<Value>) -> Vec<Event> {
        let reply = result.and_then(|value| Ok(serde_json::from_value::<PromptResponse>(value)?));
        let mut state = self.state();
        match reply {
            Ok(reply) => vec![finished(reply.stop_reason)],
            Err(error) => {
                let message = format!("{error:#}");
                let mut events = vec![Event::Failed { message }];
                // Another device was first, so goose works on that instead.
                if state.is_running {
                    state.others_turn = OthersTurn::Running;
                    events.push(Event::Working);
                }
                events
            }
        }
    }
}

impl State {
    fn run_changed(&mut self, is_running: bool) -> Option<Event> {
        self.is_running = is_running;
        if is_running {
            if self.has_own_turn() {
                return None;
            }
            self.others_turn = OthersTurn::Running;
            return Some(Event::Working);
        }
        let reason = match std::mem::take(&mut self.others_turn) {
            OthersTurn::None => return None,
            OthersTurn::Running => StopReason::EndTurn,
            OthersTurn::Stopping => StopReason::Cancelled,
        };
        self.approvals.clear();
        Some(finished(reason))
    }
}

async fn read_messages(
    reader: impl AsyncRead + Unpin,
    link: &Link,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<()> {
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        for event in link.receive(&line)? {
            events.send(event)?;
        }
    }
    Ok(())
}

async fn write_messages(
    mut writer: impl AsyncWrite + Unpin,
    mut outgoing: mpsc::UnboundedReceiver<Value>,
) -> Result<()> {
    while let Some(message) = outgoing.recv().await {
        writer.write_all(format!("{message}\n").as_bytes()).await?;
        writer.flush().await?;
    }
    Ok(())
}

impl Connection {
    pub async fn over(
        stream: impl AsyncRead + AsyncWrite + Send + 'static,
    ) -> Result<Self, GoslingError> {
        let (reader, writer) = tokio::io::split(stream);
        let (outgoing, queue) = mpsc::unbounded_channel();
        let (sender, events) = mpsc::unbounded_channel();
        let link = Link {
            state: Arc::default(),
            outgoing,
        };
        let closing = CancellationToken::new();
        let running = tokio::spawn({
            let link = link.clone();
            let closing = closing.clone();
            async move {
                // The app sees the events stop, and says so in its own words.
                let _ = tokio::select! {
                    result = read_messages(reader, &link, &sender) => result,
                    result = write_messages(writer, queue) => result,
                    () = closing.cancelled() => Ok(()),
                };
                // Dropping these tells everyone waiting that no reply is coming.
                let mut state = link.state();
                state.waiting.clear();
                state.approvals.clear();
            }
        });
        let running = AbortOnDropHandle::new(running);

        let hello = InitializeRequest::new(ProtocolVersion::LATEST);
        let reply: InitializeResponse = link.call("initialize", hello).await?;
        let agent = reply.agent_info.context("goose didn't say who it is")?;
        Ok(Self {
            agent: AgentInfo {
                name: agent.name,
                version: agent.version,
            },
            link,
            closing,
            events: tokio::sync::Mutex::new(events),
            _running: running,
        })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    pub fn agent(&self) -> AgentInfo {
        self.agent.clone()
    }

    /// The chats on the laptop, most recent first. `after` is where an earlier page ended.
    pub async fn list_chats(&self, after: Option<String>) -> Result<ChatPage, GoslingError> {
        let request = ListSessionsRequest::new().cursor(after);
        let page: ListSessionsResponse = self.link.call("session/list", request).await?;
        let chats = page.sessions.into_iter().map(|session| Chat {
            id: session.session_id.to_string(),
            title: visible(session.title.as_deref().unwrap_or_default()),
            folder: visible(&session.cwd.to_string_lossy()),
            updated_at: session
                .updated_at
                .and_then(|time| chrono::DateTime::parse_from_rfc3339(&time).ok())
                .map(|time| time.timestamp()),
        });
        Ok(ChatPage {
            chats: chats.collect(),
            next: page.next_cursor,
        })
    }

    /// Starts a chat, leaves the one that was open, and returns the new one's ID.
    pub async fn start_chat(&self) -> Result<String, GoslingError> {
        let departures = {
            let mut state = self.link.state();
            state.leave_chat();
            state.departures
        };
        // The laptop chooses the folder; ACP just requires an absolute path.
        let request = NewSessionRequest::new("/");
        let reply: NewSessionResponse = self.link.call("session/new", request).await?;
        let chat = reply.session_id.to_string();
        let mut state = self.link.state();
        // Unless another chat was opened meanwhile.
        if state.departures == departures {
            state.chat = Some(chat.clone());
        }
        Ok(chat)
    }

    /// Opens a chat instead of the one that was open. `Opening` and what was said in it
    /// arrive through [`Connection::next_event`], ending with `Opened` or `OpenFailed`. If
    /// goose is working on it, `Working` comes before that and the rest follows as it
    /// happens, as does whatever other devices do in it later.
    pub fn open_chat(&self, chat: String) -> Result<(), GoslingError> {
        let mut meta = Meta::new();
        meta.insert("replayTail".into(), json!(REPLAYED_MESSAGES));
        let request = LoadSessionRequest::new(chat.clone(), "/").meta(meta);
        {
            let mut state = self.link.state();
            state.leave_chat();
            state.chat = Some(chat);
            state.opening = Some(Opening::Requested);
        }
        Ok(self
            .link
            .request("session/load", request, Waiting::Opening)?)
    }

    /// Stops reporting on the open chat. Its task goes on.
    pub fn leave_chat(&self) {
        self.link.state().leave_chat();
    }

    /// The reply arrives through [`Connection::next_event`], ending with
    /// `Finished` or `Failed`.
    pub fn send_prompt(&self, chat: String, text: String) -> Result<(), GoslingError> {
        let request = PromptRequest::new(chat.clone(), vec![text.into()]);
        Ok(self
            .link
            .request("session/prompt", request, Waiting::Turn { chat })?)
    }

    pub fn stop(&self, chat: String) -> Result<(), GoslingError> {
        let approvals = {
            let mut state = self.link.state();
            if state.others_turn == OthersTurn::Running {
                state.others_turn = OthersTurn::Stopping;
            }
            std::mem::take(&mut state.approvals)
        };
        for approval in approvals.into_values() {
            self.link
                .respond(approval, RequestPermissionOutcome::Cancelled)?;
        }
        let params =
            serde_json::to_value(CancelNotification::new(chat)).map_err(anyhow::Error::from)?;
        let cancel = json!({"jsonrpc": "2.0", "method": "session/cancel", "params": params});
        Ok(self.link.send(cancel)?)
    }

    /// Answers one approval, once. "Always allow" is deliberately not offered.
    pub fn answer(&self, id: String, allow: bool) -> Result<(), GoslingError> {
        let approval = self.link.state().approvals.remove(&id);
        let approval = approval.context("That approval is no longer waiting.")?;
        let wanted = if allow {
            PermissionOptionKind::AllowOnce
        } else {
            PermissionOptionKind::RejectOnce
        };
        let choice = approval
            .options
            .iter()
            .find(|option| option.kind == wanted)
            .map(|option| SelectedPermissionOutcome::new(option.option_id.clone()));
        let outcome = choice.map_or(
            RequestPermissionOutcome::Cancelled,
            RequestPermissionOutcome::Selected,
        );
        Ok(self.link.respond(approval, outcome)?)
    }

    pub fn disconnect(&self) {
        self.closing.cancel();
    }

    /// Waits for the next event. `None` means the connection has ended.
    pub async fn next_event(&self) -> Option<Event> {
        self.events.lock().await.recv().await
    }
}

fn finished(reason: StopReason) -> Event {
    Event::Finished {
        reason: format!("{reason:?}"),
    }
}

fn describe(error: &Value) -> String {
    let message = error["message"]
        .as_str()
        .unwrap_or("goose reported an error");
    match error["data"].as_str() {
        Some(data) => format!("{message}: {data}"),
        None => message.to_string(),
    }
}

fn event_for(update: SessionUpdate) -> Option<Event> {
    match update {
        SessionUpdate::UserMessageChunk(chunk) => match chunk.content {
            ContentBlock::Text(text) => Some(Event::UserText { text: text.text }),
            _ => None,
        },
        SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
            ContentBlock::Text(text) => Some(Event::Text { text: text.text }),
            _ => None,
        },
        SessionUpdate::ToolCall(call) => Some(Event::ToolStarted {
            id: call.tool_call_id.to_string(),
            title: visible(&call.title),
        }),
        SessionUpdate::ToolCallUpdate(update) => {
            let succeeded = match update.fields.status? {
                ToolCallStatus::Completed => true,
                ToolCallStatus::Failed => false,
                _ => return None,
            };
            Some(Event::ToolFinished {
                id: update.tool_call_id.to_string(),
                succeeded,
            })
        }
        _ => None,
    }
}

fn details(request: &RequestPermissionRequest) -> String {
    let input = request.tool_call.fields.raw_input.as_ref();
    let input = input.and_then(|value| serde_json::to_string_pretty(value).ok());
    visible(&input.unwrap_or_default())
}

/// Spells out invisible and direction-changing characters, which could make a
/// command read differently from what will run.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
        if hidden || (c.is_control() && c != '\n' && c != '\t') {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}
