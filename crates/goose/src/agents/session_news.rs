use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::conversation::message::Message;
use crate::session::SessionNameUpdate;

/// Something that happened in a session, for the connections that didn't cause it.
pub(crate) enum SessionNews {
    RunStarted {
        connection: u64,
        session_id: String,
        run_id: String,
        /// `None` when an earlier turn goes on.
        prompt: Option<Box<Message>>,
    },
    Answered {
        session_id: String,
        question_id: String,
    },
    /// Messages were removed or replaced, so what other clients show is out of date.
    HistoryChanged {
        connection: u64,
        session_id: String,
    },
    SettingsChanged {
        connection: u64,
        session_id: String,
    },
    Renamed(SessionNameUpdate),
    /// The session appeared in, left or moved in the list of sessions.
    ListChanged {
        session_id: String,
    },
}

type Listener = Arc<dyn Fn(&SessionNews) + Send + Sync>;

#[derive(Default)]
pub(crate) struct NewsListeners(Mutex<HashMap<u64, Listener>>);

impl NewsListeners {
    pub(crate) fn listen(
        &self,
        connection: u64,
        listener: impl Fn(&SessionNews) + Send + Sync + 'static,
    ) {
        let mut listeners = self.0.lock().expect("news listeners poisoned");
        listeners.insert(connection, Arc::new(listener));
    }

    pub(crate) fn stop_listening(&self, connection: u64) {
        let mut listeners = self.0.lock().expect("news listeners poisoned");
        listeners.remove(&connection);
    }

    pub(crate) fn tell(&self, news: SessionNews) {
        let listeners: Vec<Listener> = {
            let listeners = self.0.lock().expect("news listeners poisoned");
            listeners.values().cloned().collect()
        };
        for listener in listeners {
            listener(&news);
        }
    }
}
