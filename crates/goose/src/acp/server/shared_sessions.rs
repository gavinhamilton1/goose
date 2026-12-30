//! Keeps a session the same in every client that has it open, on a server that keeps runs.

use super::load_session::{replay_message, tool_requests_in, WatchedRun};
use super::*;
use crate::agents::session_news::SessionNews;

/// What this connection's client has been shown of a session.
pub(super) enum OpenSession {
    /// About to be replayed. A run that starts meanwhile makes the replay out of date.
    Loading {
        outdated: bool,
    },
    Current,
    /// The client was told to load it again, so nothing more is sent until it does.
    Outdated,
}

fn goose_info_update(session_id: &str, key: &str, value: serde_json::Value) -> SessionNotification {
    let mut meta = Meta::new();
    meta.insert("goose".to_string(), serde_json::json!({ key: value }));
    SessionNotification::new(
        SessionId::new(session_id.to_string()),
        SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new().meta(meta)),
    )
}

impl AcpConnection {
    pub(super) fn listen_for_news(self: &Arc<Self>) {
        if !self.keep_runs || self.listening.set(()).is_err() {
            return;
        }
        let connection = Arc::downgrade(self);
        self.services
            .runtime
            .news
            .listen(self.connection_id, move |news| {
                let Some(connection) = connection.upgrade() else {
                    return;
                };
                if let Err(error) = connection.hear(news) {
                    warn!(
                        ?error,
                        "Failed to tell a client about another client's change"
                    );
                }
            });
    }

    pub(super) fn tell(&self, news: SessionNews) {
        self.services.runtime.news.tell(news);
    }

    pub(super) fn tell_list_changed(&self, session_id: &str) {
        self.tell(SessionNews::ListChanged {
            session_id: session_id.to_string(),
        });
    }

    pub(super) fn tell_settings_changed(&self, session_id: &str) {
        self.tell(SessionNews::SettingsChanged {
            connection: self.connection_id,
            session_id: session_id.to_string(),
        });
    }

    pub(super) fn open_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, OpenSession>> {
        self.open_sessions.lock().expect("open sessions poisoned")
    }

    pub(super) fn mark_current(&self, session_id: &str) {
        self.open_sessions()
            .insert(session_id.to_string(), OpenSession::Current);
    }

    fn shows(&self, session_id: &str) -> bool {
        matches!(
            self.open_sessions().get(session_id),
            Some(OpenSession::Current)
        )
    }

    fn hear(self: &Arc<Self>, news: &SessionNews) -> Result<(), agent_client_protocol::Error> {
        let Some(cx) = self.client_cx.get() else {
            return Ok(());
        };
        match news {
            SessionNews::RunStarted {
                connection,
                session_id,
                run_id,
                prompt,
            } if *connection != self.connection_id => {
                // Held until the run is followed, so it can't slip in between a replay's
                // messages.
                let mut open = self.open_sessions();
                match open.get_mut(session_id) {
                    Some(OpenSession::Loading { outdated }) => *outdated = true,
                    Some(OpenSession::Current) => {
                        self.follow_run(cx, session_id, run_id, prompt.as_deref())?;
                    }
                    Some(OpenSession::Outdated) | None => {}
                }
            }
            SessionNews::Answered {
                session_id,
                question_id,
            } if self.shows(session_id) => {
                cx.send_notification(goose_info_update(
                    session_id,
                    "answeredQuestion",
                    question_id.as_str().into(),
                ))?;
            }
            SessionNews::HistoryChanged {
                connection,
                session_id,
            } if *connection != self.connection_id => self.mark_outdated(cx, session_id)?,
            SessionNews::SettingsChanged {
                connection,
                session_id,
            } if *connection != self.connection_id && self.shows(session_id) => {
                let _ = self.thinking_effort_update_tx.send(session_id.clone());
            }
            SessionNews::Renamed(update)
                if self.shows(&update.session_id) || self.wants_list_changes() =>
            {
                cx.send_notification(session_name_notification(update))?;
            }
            SessionNews::ListChanged { session_id } if self.wants_list_changes() => {
                cx.send_notification(goose_info_update(session_id, "listChanged", true.into()))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn wants_list_changes(&self) -> bool {
        self.client_wants_list_changes
            .get()
            .copied()
            .unwrap_or_default()
    }

    /// Asks the client to load the session again.
    pub(super) fn mark_outdated(
        &self,
        cx: &ConnectionTo<Client>,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        let mut open = self.open_sessions();
        match open.get_mut(session_id) {
            Some(OpenSession::Loading { outdated }) => *outdated = true,
            Some(state @ OpenSession::Current) => {
                *state = OpenSession::Outdated;
                cx.send_notification(goose_info_update(session_id, "historyChanged", true.into()))?;
            }
            Some(OpenSession::Outdated) | None => {}
        }
        Ok(())
    }

    /// Tells the client that what it gets for the session from here on starts afresh.
    pub(super) fn announce_replay(
        &self,
        cx: &ConnectionTo<Client>,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        if !self.keep_runs {
            return Ok(());
        }
        cx.send_notification(goose_info_update(session_id, "replayStarted", true.into()))
    }

    /// Shows this client a run that another one started.
    fn follow_run(
        self: &Arc<Self>,
        cx: &ConnectionTo<Client>,
        session_id: &str,
        run_id: &str,
        prompt: Option<&Message>,
    ) -> Result<(), agent_client_protocol::Error> {
        let (Some(output), Some(cancel_token)) = (
            self.runs().agent_run_output(session_id),
            self.runs().agent_cancel_token(session_id),
        ) else {
            return Ok(());
        };
        let run = WatchedRun {
            run_id: run_id.to_string(),
            cancel_token: cancel_token.clone(),
            stream: output.follow(self.connection_id),
            task: None,
        };
        let acp_session_id = SessionId::new(session_id.to_string());
        if let Some(prompt) = prompt {
            replay_message(cx, &acp_session_id, prompt)?;
        }
        Self::send_active_run_update(cx, &acp_session_id, Some(run_id))?;

        let connection = Arc::clone(self);
        let task_cx = cx.clone();
        let session_id = session_id.to_string();
        let resumed = prompt.is_none();
        cx.spawn(async move {
            // A session that had been released from memory is opened again.
            if !connection.has_session(&session_id) {
                connection.attach_session(&task_cx, &session_id).await;
            }
            let mut tool_requests = HashMap::new();
            if resumed {
                let session = connection
                    .services
                    .session_manager
                    .get_session(&session_id, true)
                    .await
                    .internal_err_ctx("Failed to load session")?;
                let conversation = session.conversation.unwrap_or_default();
                tool_requests = tool_requests_in(&conversation);
                connection.resend_pending_tool_permissions(
                    &task_cx,
                    &session_id,
                    &pending_tool_confirmations(&conversation),
                    Some(cancel_token),
                )?;
            }
            connection
                .watch_run(&task_cx, &session_id, run, tool_requests, true)
                .await;
            Ok(())
        })
    }
}
