use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use futures::stream::{BoxStream, StreamExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::{CancellationToken, DropGuard};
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

/// What a run produces, for every connection watching it. A run can outlive them all, so
/// messages the session record may not hold yet are kept for whoever watches next.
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
    /// The message that started the run.
    prompt: Option<Message>,
    watchers: HashMap<u64, Watcher>,
    /// Several clients may be asked the same question; only the first answer counts.
    answered: HashSet<String>,
    running: bool,
}

struct Watcher {
    events: mpsc::UnboundedSender<Output>,
    /// Ends the stream at once when the connection starts watching afresh.
    _replaced: DropGuard,
}

impl RunOutput {
    pub(crate) fn publish(&self, event: Output) {
        let mut state = self.state.lock().expect("run output poisoned");
        if let (Some(_), Ok(AgentEvent::Message(message))) = (&state.saved, &event) {
            state.unsaved.push(message.clone());
        }
        state
            .watchers
            .retain(|_, watcher| watcher.events.send(event.clone()).is_ok());
        if let (true, Err(error)) = (state.watchers.is_empty(), event) {
            warn!(%error, "Run failed with no connection watching");
        }
    }

    pub(crate) fn finish(&self) {
        let mut state = self.state.lock().expect("run output poisoned");
        state.running = false;
        for (_, watcher) in state.watchers.drain() {
            // What is already queued must still arrive.
            watcher._replaced.disarm();
        }
    }

    /// Everything published so far is in `conversation`.
    pub(crate) fn all_saved(&self, conversation: &Conversation) {
        let mut state = self.state.lock().expect("run output poisoned");
        state.saved = Some(count_saved(conversation));
        state.unsaved.clear();
    }

    /// Called once, by the connection that starts the run.
    pub(crate) fn begin(&self, connection: u64, prompt: Option<Message>) -> EventStream {
        let mut state = self.state.lock().expect("run output poisoned");
        state.running = true;
        state.prompt = prompt;
        state.add_watcher(connection)
    }

    /// Watches a run from its start, for a connection that has the session open. Only valid
    /// before the run produces anything.
    pub(crate) fn follow(&self, connection: u64) -> EventStream {
        let mut state = self.state.lock().expect("run output poisoned");
        state.add_watcher(connection)
    }

    /// Starts watching: first the messages that may not be saved yet, then live output.
    /// Read the session record after this, not before, or a message saved in between is
    /// missed. Replaces the connection's earlier watch. `None` when the run is over, or
    /// stops with its connection.
    pub(crate) fn watch(&self, connection: u64) -> Option<PickedUpRun> {
        let mut state = self.state.lock().expect("run output poisoned");
        let saved = state.saved.clone().filter(|_| state.running)?;
        let events = state.add_watcher(connection);
        let watcher = &state.watchers[&connection];
        for message in &state.unsaved {
            let _ = watcher
                .events
                .send(Ok(AgentEvent::Message(message.clone())));
        }
        Some(PickedUpRun {
            events,
            saved,
            prompt: state.prompt.clone(),
        })
    }

    pub(crate) fn is_watched_by_others(&self, connection: u64) -> bool {
        let state = self.state.lock().expect("run output poisoned");
        let mut watchers = state.watchers.iter();
        watchers.any(|(id, watcher)| *id != connection && !watcher.events.is_closed())
    }

    pub(crate) fn is_answered(&self, question_id: &str) -> bool {
        let state = self.state.lock().expect("run output poisoned");
        state.answered.contains(question_id)
    }

    /// Whether this answer is the first, and so the one that counts.
    pub(crate) fn accept_answer(&self, question_id: &str) -> bool {
        let mut state = self.state.lock().expect("run output poisoned");
        state.answered.insert(question_id.to_string())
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

impl OutputState {
    fn add_watcher(&mut self, connection: u64) -> EventStream {
        let (events, received) = mpsc::unbounded_channel();
        let replaced = CancellationToken::new();
        let watcher = Watcher {
            events,
            _replaced: replaced.clone().drop_guard(),
        };
        self.watchers.insert(connection, watcher);
        UnboundedReceiverStream::new(received)
            .take_until(replaced.cancelled_owned())
            .map(|event| event.map_err(|error| anyhow!(error)))
            .boxed()
    }
}

pub(crate) struct PickedUpRun {
    events: EventStream,
    saved: SavedMessages,
    prompt: Option<Message>,
}

impl PickedUpRun {
    /// The message that started the run, when it was too new to be in `conversation`.
    pub(crate) fn prompt_missing_from(&self, conversation: &Conversation) -> Option<Message> {
        let prompt = self.prompt.as_ref()?;
        let mut messages = conversation.messages().iter();
        let is_there = messages.any(|message| message.id == prompt.id);
        (!is_there).then(|| prompt.clone())
    }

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
        drop(output.begin(1, None));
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

        let run = output.watch(2).unwrap();
        publish(&output, &message("2", "live"));
        output.finish();

        let events = run.events_after(&conversation(&saved));
        assert_eq!(texts(events).await, ["unsaved", "live"]);
    }

    #[tokio::test]
    async fn a_message_saved_while_picking_up_is_not_repeated() {
        let output = unwatched(&[]);
        publish(&output, &message("1", "a"));
        let run = output.watch(2).unwrap();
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
        let run = output.watch(2).unwrap();
        publish(&output, &message("x", "reply"));
        output.finish();

        let [earlier] = before;
        let saved = [earlier, message("x", "first"), message("tool", "result")];
        let events = run.events_after(&conversation(&saved));
        assert_eq!(texts(events).await, ["second ", "reply"]);
    }

    #[tokio::test]
    async fn everyone_watching_gets_everything_while_it_runs() {
        let output = RunOutput::default();
        assert!(output.watch(1).is_none());
        output.all_saved(&Conversation::empty());
        let first = output.begin(1, None);
        let second = output.follow(2);
        publish(&output, &message("1", "a"));
        let third = output.watch(3).unwrap();
        publish(&output, &message("1", "b"));
        output.finish();

        assert!(output.watch(4).is_none());
        assert_eq!(texts(first).await, ["a", "b"]);
        assert_eq!(texts(second).await, ["a", "b"]);
        let third = third.events_after(&Conversation::empty());
        assert_eq!(texts(third).await, ["a", "b"]);
    }

    #[tokio::test]
    async fn watching_afresh_ends_the_earlier_watch() {
        let output = RunOutput::default();
        output.all_saved(&Conversation::empty());
        let earlier = output.begin(1, None);
        publish(&output, &message("1", "a"));
        let again = output.watch(1).unwrap();
        assert_eq!(texts(earlier).await, [""; 0]);
        assert!(!output.is_watched_by_others(1));
        output.finish();
        let again = again.events_after(&Conversation::empty());
        assert_eq!(texts(again).await, ["a"]);
    }

    #[test]
    fn a_run_that_stops_with_its_connection_cannot_be_picked_up() {
        let output = RunOutput::default();
        let _events = output.begin(1, None);
        assert!(output.watch(2).is_none());
    }

    #[test]
    fn only_the_first_answer_counts() {
        let output = RunOutput::default();
        assert!(!output.is_answered("question"));
        assert!(output.accept_answer("question"));
        assert!(!output.accept_answer("question"));
        assert!(output.is_answered("question"));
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

        let run = output.watch(2).unwrap();
        output.finish();
        assert_eq!(run.events_after(&Conversation::empty()).count().await, 0);
    }
}
