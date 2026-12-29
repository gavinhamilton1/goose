use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use agent_client_protocol_schema::v1::{
    CancelNotification, ContentBlock, InitializeRequest, InitializeResponse, LoadSessionRequest,
    Meta, NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind,
    PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionNotification, SessionUpdate,
    StopReason, ToolCallStatus,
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

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum Event {
    /// Something the owner said earlier, when a chat is reopened.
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
    /// goose is still working in the chat being reopened. `Finished` follows later.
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
}

/// Who is waiting for the reply to a request.
enum Waiting {
    Caller(oneshot::Sender<Result<Value>>),
    /// Reported as an event, so it stays in order with the text before it.
    Turn,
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
    is_opening: bool,
    /// A turn that an earlier connection started, so its end isn't a reply to a request.
    earlier_turn: EarlierTurn,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum EarlierTurn {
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

    /// Returns the event this message causes, if any.
    fn receive(&self, line: &str) -> Result<Option<Event>> {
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
                    None
                }
                Some(Waiting::Turn) => Some(turn_ended(result)),
                Some(Waiting::Opening) => {
                    self.state().is_opening = false;
                    Some(match result {
                        Ok(_) => Event::Opened,
                        Err(error) => Event::OpenFailed {
                            message: format!("{error:#}"),
                        },
                    })
                }
                None => None,
            });
        };
        match method {
            // goose may add kinds of update this version doesn't know.
            "session/update" => Ok(serde_json::from_value::<SessionNotification>(params)
                .ok()
                .and_then(|notification| self.event_for(notification.update))),
            "session/request_permission" => {
                let request: RequestPermissionRequest = serde_json::from_value(params)?;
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
                Ok(Some(event))
            }
            _ if id.is_null() => Ok(None),
            _ => {
                let error = json!({"code": METHOD_NOT_FOUND, "message": "not supported"});
                self.send(json!({"jsonrpc": "2.0", "id": id, "error": error}))?;
                Ok(None)
            }
        }
    }

    fn event_for(&self, update: SessionUpdate) -> Option<Event> {
        match update {
            SessionUpdate::SessionInfoUpdate(update) => {
                let meta = update.meta?;
                self.run_changed(!meta.get("goose")?.get("activeRunId")?.is_null())
            }
            // The app already shows what it sends itself.
            SessionUpdate::UserMessageChunk(chunk) if self.state().is_opening => {
                match chunk.content {
                    ContentBlock::Text(text) => Some(Event::UserText { text: text.text }),
                    _ => None,
                }
            }
            update => event_for(update),
        }
    }

    fn run_changed(&self, is_running: bool) -> Option<Event> {
        let mut state = self.state();
        if is_running {
            if !state.is_opening {
                return None;
            }
            state.earlier_turn = EarlierTurn::Running;
            return Some(Event::Working);
        }
        let reason = match std::mem::take(&mut state.earlier_turn) {
            EarlierTurn::None => return None,
            EarlierTurn::Running => StopReason::EndTurn,
            EarlierTurn::Stopping => StopReason::Cancelled,
        };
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
        if let Some(event) = link.receive(&line)? {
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

    /// Starts a chat and returns its ID.
    pub async fn start_chat(&self) -> Result<String, GoslingError> {
        // The laptop chooses the folder; ACP just requires an absolute path.
        let request = NewSessionRequest::new("/");
        let reply: NewSessionResponse = self.link.call("session/new", request).await?;
        Ok(reply.session_id.to_string())
    }

    /// Reopens a chat from an earlier connection. What was said in it arrives through
    /// [`Connection::next_event`], ending with `Opened` or `OpenFailed`. If goose is still
    /// working on it, `Working` comes before that and the rest follows as it happens.
    pub fn open_chat(&self, chat: String) -> Result<(), GoslingError> {
        let mut meta = Meta::new();
        meta.insert("replayTail".into(), json!(REPLAYED_MESSAGES));
        let request = LoadSessionRequest::new(chat, "/").meta(meta);
        self.link.state().is_opening = true;
        Ok(self
            .link
            .request("session/load", request, Waiting::Opening)?)
    }

    /// The reply arrives through [`Connection::next_event`], ending with
    /// `Finished` or `Failed`.
    pub fn send_prompt(&self, chat: String, text: String) -> Result<(), GoslingError> {
        let request = PromptRequest::new(chat, vec![text.into()]);
        Ok(self
            .link
            .request("session/prompt", request, Waiting::Turn)?)
    }

    pub fn stop(&self, chat: String) -> Result<(), GoslingError> {
        let approvals = {
            let mut state = self.link.state();
            if state.earlier_turn == EarlierTurn::Running {
                state.earlier_turn = EarlierTurn::Stopping;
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

fn turn_ended(result: Result<Value>) -> Event {
    let reply = result.and_then(|value| Ok(serde_json::from_value::<PromptResponse>(value)?));
    match reply {
        Ok(reply) => finished(reply.stop_reason),
        Err(error) => Event::Failed {
            message: format!("{error:#}"),
        },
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
