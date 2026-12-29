//! Shares goose with paired phones, driven by goose Desktop.
//!
//! Commands arrive on stdin and events leave on stdout, one JSON object per line. goose
//! runs inside this process, so ending it always ends whatever a phone started. It stops
//! when stdin closes, which also happens if goose Desktop crashes.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use fs2::FileExt;
use goose::acp::server::AcpBuiltinSelection;
use goose::acp::server_factory::{AcpServer, AcpServerFactoryConfig};
use goose::acp::transport::create_router;
use goose::agents::GoosePlatform;
use goose::config::paths::Paths;
use goose_remote::{
    Agent, Host, HostConfig, Identity, PairingRequest, Pin, TrustStore, PAIRING_LIFETIME,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

/// Long enough for an earlier one to finish stopping its tasks.
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Pair { attempt: u64 },
    CancelPairing,
    Answer { id: u64, allow: bool },
    Revoke { id: String },
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum Event {
    Relay {
        online: bool,
    },
    Phones {
        phones: Vec<Phone>,
    },
    PairingCode {
        attempt: u64,
        code: String,
        /// The code as a QR code, in SVG.
        picture: String,
        lifetime_seconds: u64,
    },
    PairingFailed {
        attempt: u64,
        message: String,
    },
    /// The phone shows the same number, if nobody is in between.
    Approval {
        id: u64,
        label: String,
        number: String,
    },
    ApprovalEnded {
        id: u64,
    },
    Failed {
        message: String,
    },
}

#[derive(Serialize)]
struct Phone {
    id: String,
    label: String,
    connected: bool,
}

struct Desktop {
    trust: TrustStore,
    connections: Mutex<HashMap<String, usize>>,
    approval: Mutex<(u64, Option<oneshot::Sender<bool>>)>,
}

impl Desktop {
    fn tell(&self, event: &Event) {
        let Ok(line) = serde_json::to_string(event) else {
            return;
        };
        let mut stdout = std::io::stdout().lock();
        // If goose Desktop has gone, stdin says so too.
        let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
    }

    fn tell_phones(&self) -> Result<()> {
        let connections = self.connections.lock().expect("connections lock poisoned");
        let phones = self.trust.devices()?.into_iter().map(|device| Phone {
            connected: connections.get(&device.pin).is_some_and(|count| *count > 0),
            id: device.pin,
            label: device.label,
        });
        self.tell(&Event::Phones {
            phones: phones.collect(),
        });
        Ok(())
    }

    async fn ask(self: Arc<Self>, request: PairingRequest) -> bool {
        let (sender, answer) = oneshot::channel();
        let id = {
            let mut approval = self.approval.lock().expect("approval lock poisoned");
            // Replacing an earlier request refuses it.
            *approval = (approval.0 + 1, Some(sender));
            approval.0
        };
        let _ended = Ended { desktop: &self, id };
        self.tell(&Event::Approval {
            id,
            label: request.label,
            number: request.code,
        });
        answer.await.unwrap_or(false)
    }

    fn answer(&self, id: u64, allow: bool) {
        let mut approval = self.approval.lock().expect("approval lock poisoned");
        if approval.0 == id {
            if let Some(sender) = approval.1.take() {
                let _ = sender.send(allow);
            }
        }
    }
}

/// Says that a request is over, however it ended.
struct Ended<'a> {
    desktop: &'a Desktop,
    id: u64,
}

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.desktop.tell(&Event::ApprovalEnded { id: self.id });
    }
}

struct Connected {
    desktop: Arc<Desktop>,
    pin: String,
}

impl Connected {
    fn new(desktop: Arc<Desktop>, pin: String) -> Self {
        let connected = Self { desktop, pin };
        connected.count(|count| count + 1);
        connected
    }

    fn count(&self, change: impl FnOnce(usize) -> usize) {
        {
            let connections = self.desktop.connections.lock();
            let mut connections = connections.expect("connections lock poisoned");
            let count = connections.entry(self.pin.clone()).or_default();
            *count = change(*count);
        }
        if let Err(error) = self.desktop.tell_phones() {
            tracing::error!("could not read the paired phones: {error:#}");
        }
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.count(|count| count - 1);
    }
}

pub async fn handle_remote_command(relay: String, folder: PathBuf) -> Result<()> {
    let state = Paths::in_data_dir("remote");
    let desktop = Arc::new(Desktop {
        trust: TrustStore::new(state.join("trust.json")),
        connections: Mutex::default(),
        approval: Mutex::default(),
    });
    let result = share(relay, &folder, &state, &desktop).await;
    if let Err(error) = &result {
        desktop.tell(&Event::Failed {
            message: format!("{error:#}"),
        });
    }
    result
}

async fn share(relay: String, folder: &Path, state: &Path, desktop: &Arc<Desktop>) -> Result<()> {
    let mut commands = read_commands();
    let identity = Identity::load_or_create(&state.join("identity.json"))?;
    let _lock = lock(&state.join("running.lock")).await?;
    let (agent, server) = start_goose(folder.canonicalize()?).await?;
    let (give_up, mut gave_up) = mpsc::unbounded_channel();
    let (asking, serving, stopping) = (desktop.clone(), desktop.clone(), agent.clone());
    let served = agent.clone();
    let host = Host::new(HostConfig {
        relay,
        identity,
        trust: desktop.trust.clone(),
        approve: Box::new(move |request| Box::pin(asking.clone().ask(request))),
        handler: Box::new(move |stream, device| {
            let agent = served.clone();
            let connected = Connected::new(serving.clone(), device.pin.clone());
            Box::pin(async move {
                let _connected = connected;
                agent.serve(stream, device).await
            })
        }),
        revoked: Box::new(move |pin| {
            let agent = stopping.clone();
            let give_up = give_up.clone();
            Box::pin(async move {
                if let Err(error) = agent.stop_tasks_of(&pin).await {
                    let error = error.context("a removed phone's task would not stop");
                    give_up.send(error).ok();
                }
            })
        }),
    })?;
    let running = tokio::spawn(host.clone().run());
    let mut online = host.online();
    online.mark_changed();
    desktop.tell_phones()?;

    let work = async {
        loop {
            tokio::select! {
                changed = online.changed() => {
                    changed?;
                    let online = *online.borrow_and_update();
                    desktop.tell(&Event::Relay { online });
                }
                command = commands.recv() => match command {
                    Some(command) => obey(command, &host, desktop)?,
                    None => return anyhow::Ok(()),
                },
            }
        }
    };
    let result = tokio::select! {
        result = work => result,
        result = running => result?,
        result = server => result?.and(Err(anyhow!("goose stopped"))),
        Some(error) = gave_up.recv() => Err(error),
        () = told_to_stop() => Ok(()),
    };
    if let Err(error) = agent.stop_all_tasks().await {
        tracing::warn!("exiting without waiting for goose's tasks: {error:#}");
    }
    result
}

fn obey(command: Command, host: &Arc<Host>, desktop: &Arc<Desktop>) -> Result<()> {
    match command {
        Command::Pair { attempt } => {
            let (host, desktop) = (host.clone(), desktop.clone());
            tokio::spawn(async move {
                let offer = host.start_pairing().await;
                let code = offer.and_then(|offer| offer.encode());
                let event = match code.and_then(|code| Ok((draw(&code)?, code))) {
                    Ok((picture, code)) => Event::PairingCode {
                        attempt,
                        code,
                        picture,
                        lifetime_seconds: PAIRING_LIFETIME.as_secs(),
                    },
                    Err(error) => Event::PairingFailed {
                        attempt,
                        message: format!("{error:#}"),
                    },
                };
                desktop.tell(&event);
            });
        }
        Command::CancelPairing => host.cancel_pairing(),
        Command::Answer { id, allow } => desktop.answer(id, allow),
        Command::Revoke { id } => {
            host.revoke(Pin::parse(&id)?)?;
            desktop.tell_phones()?;
        }
    }
    Ok(())
}

fn draw(code: &str) -> Result<String> {
    let picture = qrcode::QrCode::with_error_correction_level(code, qrcode::EcLevel::L)?;
    Ok(picture.render::<qrcode::render::svg::Color>().build())
}

/// A thread, because a read from stdin can't be abandoned and would hold up exiting.
fn read_commands() -> mpsc::UnboundedReceiver<Command> {
    let (sender, receiver) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { return };
            match serde_json::from_str(&line) {
                Ok(command) => {
                    if sender.send(command).is_err() {
                        return;
                    }
                }
                Err(error) => tracing::error!("not a command: {error}"),
            }
        }
    });
    receiver
}

async fn lock(path: &Path) -> Result<std::fs::File> {
    let file = std::fs::File::create(path)?;
    let locked = async {
        while file.try_lock_exclusive().is_err() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(LOCK_TIMEOUT, locked)
        .await
        .context("remote access is already running in another goose")?;
    Ok(file)
}

async fn start_goose(folder: PathBuf) -> Result<(Arc<Agent>, tokio::task::JoinHandle<Result<()>>)> {
    let server = Arc::new(AcpServer::new(AcpServerFactoryConfig {
        builtins: AcpBuiltinSelection::from_requested(Vec::new()),
        config_dir: Paths::config_dir(),
        goose_platform: GoosePlatform::GooseCli,
        additional_source_roots: crate::cli::additional_source_roots(),
        session_cwd: None,
        enable_scheduler: false,
        keep_runs: true,
    }));
    let secret = crate::cli::generate_serve_secret_key();
    let router = create_router(server, secret.clone(), true, Vec::new());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = format!("ws://{}/acp", listener.local_addr()?);
    let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let serving = tokio::spawn(async move { Ok(axum::serve(listener, service).await?) });
    Ok((Agent::new(address, secret, folder), serving))
}

async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminated) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminated.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
