use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use futures::stream::{BoxStream, StreamExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tracing::warn;

use crate::agents::AgentEvent;
use crate::conversation::message::{ActionRequiredData, Message, MessageContent};
use crate::conversation::Conversation;

type Output = Result<AgentEvent, String>;
type EventStream = BoxStream<'static, anyhow::Result<AgentEvent>>;

/// How many saved messages have each ID. Some model servers reuse one ID for every reply.
type SavedMessages = HashMap<String, usize>;

fn count_saved(conversation: &Conversation) -> SavedMessages {
    let mut saved = SavedMessages::new();
    for id in conversation.messages().iter().filter_map(|m| m.id.clone()) {
        *saved.entry(id).or_default() += 1;
    }
    saved
}

/// What a run produces, for the one connection watching it. A run can outlive that
/// connection, so messages the session record may not hold yet are kept for the next.
#[derive(Default)]
pub(crate) struct RunOutput {
    state: Mutex<OutputState>,
}

#[derive(Default)]
struct OutputState {
    /// The session's messages when `unsaved` was last emptied; `None` when the run stops
    /// with its connection, so nobody can pick it up.
    saved: Option<SavedMessages>,
    unsaved: Vec<Message>,
    watcher: Option<mpsc::UnboundedSender<Output>>,
    running: bool,
}

impl RunOutput {
    pub(crate) fn publish(&self, event: Output) {
        let mut state = self.state.lock().expect("run output poisoned");
        if let (Some(_), Ok(AgentEvent::Message(message))) = (&state.saved, &event) {
            state.unsaved.push(message.clone());
        }
        let unseen = match &state.watcher {
            Some(watcher) => watcher.send(event).err().map(|unsent| unsent.0),
            None => Some(event),
        };
        if let Some(Err(error)) = unseen {
            warn!(%error, "Run failed with no connection watching");
        }
    }

    pub(crate) fn finish(&self) {
        let mut state = self.state.lock().expect("run output poisoned");
        state.running = false;
        state.watcher = None;
    }

    /// Everything published so far is in `conversation`.
    pub(crate) fn all_saved(&self, conversation: &Conversation) {
        let mut state = self.state.lock().expect("run output poisoned");
        state.saved = Some(count_saved(conversation));
        state.unsaved.clear();
    }

    /// Called once, by the connection that starts the run.
    pub(crate) fn begin(&self) -> EventStream {
        self.state.lock().expect("run output poisoned").running = true;
        self.watch()
            .expect("nobody else can watch before this")
            .events
    }

    /// Starts watching: first the messages that may not be saved yet, then live output.
    /// Read the session record after this, not before, or a message saved in between is
    /// missed. `None` when the run is over or a connection is already watching.
    pub(crate) fn watch(&self) -> Option<PickedUpRun> {
        let mut state = self.state.lock().expect("run output poisoned");
        let watched = state.watcher.as_ref().is_some_and(|tx| !tx.is_closed());
        if !state.running || watched {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        for message in &state.unsaved {
            let _ = tx.send(Ok(AgentEvent::Message(message.clone())));
        }
        state.watcher = Some(tx);
        Some(PickedUpRun {
            events: UnboundedReceiverStream::new(rx)
                .map(|event| event.map_err(|error| anyhow!(error)))
                .boxed(),
            saved: state.saved.clone().unwrap_or_default(),
        })
    }

    /// The question was answered, so the next connection must not be asked it again.
    pub(crate) fn forget_question(&self, question_id: &str) {
        self.state
            .lock()
            .expect("run output poisoned")
            .unsaved
            .retain(|message| !asks(message, question_id));
    }
}

pub(crate) struct PickedUpRun {
    events: EventStream,
    saved: SavedMessages,
}

impl PickedUpRun {
    /// The run's output without the messages `conversation` already has. Chunks in a row
    /// with one ID are one saved message.
    pub(crate) fn events_after(self, conversation: &Conversation) -> EventStream {
        let mut already_there = count_saved(conversation);
        for (id, count) in self.saved {
            if let Some(there) = already_there.get_mut(&id) {
                *there = there.saturating_sub(count);
            }
        }
        let mut current: Option<(String, bool)> = None;
        self.events
            .filter(move |event| {
                let mut keep = true;
                if let Ok(AgentEvent::Message(Message { id: Some(id), .. })) = event {
                    keep = match &current {
                        Some((current_id, keep)) if current_id == id => *keep,
                        _ => {
                            let there = already_there.entry(id.clone()).or_default();
                            let is_there = *there > 0;
                            *there = there.saturating_sub(1);
                            !is_there
                        }
                    };
                    current = Some((id.clone(), keep));
                }
                futures::future::ready(keep)
            })
            .boxed()
    }
}

fn asks(message: &Message, question_id: &str) -> bool {
    message.content.iter().any(|content| {
        let MessageContent::ActionRequired(action) = content else {
            return false;
        };
        matches!(
            &action.data,
            ActionRequiredData::ToolConfirmation { id, .. }
                | ActionRequiredData::Elicitation { id, .. } if id == question_id
        )
    })
}

pub(crate) type SharedRunOutput = Arc<RunOutput>;

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, text: &str) -> Message {
        Message::assistant().with_id(id).with_text(text)
    }

    fn conversation(messages: &[Message]) -> Conversation {
        Conversation::new_unvalidated(messages.iter().cloned())
    }

    /// A run in a session that holds `saved`, whose connection has gone away.
    fn unwatched(saved: &[Message]) -> RunOutput {
        let output = RunOutput::default();
        output.all_saved(&conversation(saved));
        drop(output.begin());
        output
    }

    fn publish(output: &RunOutput, message: &Message) {
        output.publish(Ok(AgentEvent::Message(message.clone())));
    }

    async fn texts(events: EventStream) -> Vec<String> {
        events
            .filter_map(|event| async move {
                match event.unwrap() {
                    AgentEvent::Message(message) => Some(message.as_concat_text()),
                    _ => None,
                }
            })
            .collect()
            .await
    }

    #[tokio::test]
    async fn the_next_watcher_gets_unsaved_messages_then_live_ones() {
        let output = unwatched(&[]);
        let saved = [message("1", "saved")];
        publish(&output, &saved[0]);
        output.all_saved(&conversation(&saved));
        publish(&output, &message("2", "unsaved"));

        let run = output.watch().unwrap();
        publish(&output, &message("2", "live"));
        output.finish();

        let events = run.events_after(&conversation(&saved));
        assert_eq!(texts(events).await, ["unsaved", "live"]);
    }

    #[tokio::test]
    async fn a_message_saved_while_picking_up_is_not_repeated() {
        let output = unwatched(&[]);
        publish(&output, &message("1", "a"));
        let run = output.watch().unwrap();
        publish(&output, &message("1", "b"));
        publish(&output, &message("2", "next"));
        output.finish();

        let events = run.events_after(&conversation(&[message("1", "ab")]));
        assert_eq!(texts(events).await, ["next"]);
    }

    #[tokio::test]
    async fn replies_that_share_an_id_are_told_apart() {
        let before = [message("x", "earlier reply")];
        let output = unwatched(&before);
        publish(&output, &message("x", "first"));
        publish(&output, &message("tool", "result"));
        publish(&output, &message("x", "second "));
        let run = output.watch().unwrap();
        publish(&output, &message("x", "reply"));
        output.finish();

        let [earlier] = before;
        let saved = [earlier, message("x", "first"), message("tool", "result")];
        let events = run.events_after(&conversation(&saved));
        assert_eq!(texts(events).await, ["second ", "reply"]);
    }

    #[test]
    fn only_one_connection_watches_and_only_while_it_runs() {
        let output = RunOutput::default();
        assert!(output.watch().is_none());
        let first = output.begin();
        assert!(output.watch().is_none());

        drop(first);
        assert!(output.watch().is_some());

        output.finish();
        assert!(output.watch().is_none());
    }

    #[tokio::test]
    async fn an_answered_question_is_not_asked_again() {
        let output = unwatched(&[]);
        publish(
            &output,
            &Message::assistant().with_action_required(
                "question",
                "tool".to_string(),
                Default::default(),
                None,
            ),
        );
        output.forget_question("question");

        let run = output.watch().unwrap();
        output.finish();
        assert_eq!(run.events_after(&Conversation::empty()).count().await, 0);
    }
}
