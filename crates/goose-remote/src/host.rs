use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::future::BoxFuture;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch, Semaphore};
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;

use crate::hex;
use crate::identity::{Identity, Pin};
use crate::pairing::{PairingOffer, PendingPairing, TICKET_LIFETIME};
use crate::session::{self, Approver, HostAuth};
use crate::transport::{
    dial, into_stream, parse_relay_url, read_json, send_json, RelayStream, Role, Socket, PING_EVERY,
};
use crate::trust::{TrustStore, TrustedDevice};

const MAX_CONNECTIONS: usize = 8;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const CHECK_TRUST_EVERY: Duration = Duration::from_secs(1);

/// Serves one authorized device stream. Dropped if the device is revoked, or connects
/// again: a phone that lost its network can't say that its old connection is dead.
pub type StreamHandler =
    dyn Fn(TlsStream<RelayStream>, TrustedDevice) -> BoxFuture<'static, Result<()>> + Send + Sync;

/// Ends whatever a device left running. Called with its pin after it is revoked.
pub type RevocationHandler = dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync;

pub struct HostConfig {
    pub relay: String,
    pub identity: Identity,
    pub trust: TrustStore,
    pub approve: Box<Approver>,
    pub handler: Box<StreamHandler>,
    pub revoked: Box<RevocationHandler>,
}

enum Command {
    Ticket([u8; 32], oneshot::Sender<()>),
    SyncDevices,
}

/// The laptop end: keeps a control socket open and serves devices as they arrive.
pub struct Host {
    config: HostConfig,
    pending: Mutex<Option<PendingPairing>>,
    /// The latest connection of each device seen since starting, even if it has ended.
    live: Mutex<HashMap<String, CancellationToken>>,
    slots: Arc<Semaphore>,
    online: watch::Sender<bool>,
    commands: mpsc::UnboundedSender<Command>,
    inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Command>>,
}

impl Host {
    pub fn new(config: HostConfig) -> Result<Arc<Self>> {
        parse_relay_url(&config.relay)?;
        let (commands, inbox) = mpsc::unbounded_channel();
        Ok(Arc::new(Self {
            config,
            pending: Mutex::new(None),
            live: Mutex::new(HashMap::new()),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            online: watch::Sender::new(false),
            commands,
            inbox: tokio::sync::Mutex::new(inbox),
        }))
    }

    /// Whether the relay can be reached.
    pub fn online(&self) -> watch::Receiver<bool> {
        self.online.subscribe()
    }

    /// Runs until dropped, reconnecting with jittered backoff.
    pub async fn run(self: Arc<Self>) -> Result<()> {
        let mut inbox = self.inbox.try_lock().context("host is already running")?;
        tokio::select! {
            result = self.keep_connected(&mut inbox) => result,
            result = self.watch_trust() => result,
        }
    }

    async fn keep_connected(
        self: &Arc<Self>,
        inbox: &mut mpsc::UnboundedReceiver<Command>,
    ) -> Result<()> {
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = tokio::time::Instant::now();
            if let Err(error) = self.serve_control(inbox).await {
                tracing::warn!("relay connection ended: {error:#}");
            }
            self.online.send_replace(false);
            if started.elapsed() > MAX_BACKOFF {
                backoff = Duration::from_secs(1);
            }
            let jitter = f64::from(crate::random::<1>()?[0]) / 255.0;
            tokio::time::sleep(backoff.mul_f64(0.5 + jitter)).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// Issues a single-use offer, replacing any earlier one.
    pub async fn start_pairing(&self) -> Result<PairingOffer> {
        let identity = &self.config.identity;
        let offer = PairingOffer::new(
            self.config.relay.clone(),
            identity.host_id(),
            identity.pin(),
        )?;
        let pending = PendingPairing::new(&offer, TICKET_LIFETIME)?;
        *self.pending.lock().expect("pairing lock poisoned") = Some(pending);

        let (registered, wait) = oneshot::channel();
        self.commands
            .send(Command::Ticket(offer.relay_ticket()?, registered))?;
        tokio::time::timeout(Duration::from_secs(15), wait)
            .await
            .context("the relay did not accept the pairing offer")??;
        Ok(offer)
    }

    /// Withdraws the outstanding offer, if it hasn't been used.
    pub fn cancel_pairing(&self) {
        *self.pending.lock().expect("pairing lock poisoned") = None;
    }

    /// Forgets a device and ends its live connections here, whatever the relay does.
    pub fn revoke(&self, pin: Pin) -> Result<()> {
        self.config.trust.remove(pin)?;
        self.end_revoked()
    }

    /// Notices devices revoked by another process.
    async fn watch_trust(&self) -> Result<()> {
        let mut check = tokio::time::interval(CHECK_TRUST_EVERY);
        loop {
            check.tick().await;
            self.end_revoked()?;
        }
    }

    fn end_revoked(&self) -> Result<()> {
        // If the list can't be read, nobody is trusted.
        let trusted: HashSet<String> = match self.config.trust.devices() {
            Ok(devices) => devices.into_iter().map(|device| device.pin).collect(),
            Err(error) => {
                tracing::error!("disconnecting every device: {error:#}");
                HashSet::new()
            }
        };
        let revoked: Vec<_> = {
            let mut live = self.live.lock().expect("live lock poisoned");
            live.extract_if(|pin, _| !trusted.contains(pin)).collect()
        };
        for (pin, connection) in &revoked {
            connection.cancel();
            tokio::spawn((self.config.revoked)(pin.clone()));
        }
        if !revoked.is_empty() {
            self.commands.send(Command::SyncDevices)?;
        }
        Ok(())
    }

    async fn serve_control(
        self: &Arc<Self>,
        inbox: &mut mpsc::UnboundedReceiver<Command>,
    ) -> Result<()> {
        let identity = &self.config.identity;
        let relay = &self.config.relay;
        let mut socket = dial(relay, &identity.host_id(), identity, Role::Control).await?;
        self.sync_devices(&mut socket).await?;
        self.online.send_replace(true);
        let mut waiting = None;
        let mut ping = tokio::time::interval(PING_EVERY);
        loop {
            tokio::select! {
                message = read_json(&mut socket) => {
                    let message = message?;
                    match message["t"].as_str() {
                        Some("open") => self.open_leg(message["conn"].as_str())?,
                        Some("ticket_ok") => {
                            if let Some(registered) = waiting.take() {
                                let _ = oneshot::Sender::send(registered, ());
                            }
                        }
                        Some("devices_ok") => {}
                        _ => bail!("unknown relay message"),
                    }
                }
                command = inbox.recv() => match command.context("host stopped")? {
                    Command::Ticket(ticket, registered) => {
                        let ttl = u64::try_from(TICKET_LIFETIME.as_millis())?;
                        let hash = hex::encode(&crate::sha256(&ticket));
                        send_json(&mut socket, &json!({"t": "ticket", "hash": hash, "ttlMs": ttl})).await?;
                        waiting = Some(registered);
                    }
                    Command::SyncDevices => self.sync_devices(&mut socket).await?,
                },
                _ = ping.tick() => {
                    use futures::SinkExt as _;
                    socket.send(tokio_tungstenite::tungstenite::Message::text("ping")).await?;
                }
            }
        }
    }

    async fn sync_devices(&self, socket: &mut Socket) -> Result<()> {
        let devices = self.config.trust.devices()?;
        let keys: Vec<_> = devices.iter().map(|device| &device.relay_key).collect();
        send_json(socket, &json!({"t": "devices", "keys": keys})).await
    }

    fn open_leg(self: &Arc<Self>, conn: Option<&str>) -> Result<()> {
        let conn = hex::encode(&hex::decode_array::<16>(
            conn.context("missing connection")?,
        )?);
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            tracing::warn!("refusing device connection: too many open");
            return Ok(());
        };
        let host = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(error) = host.serve_leg(&conn).await {
                tracing::info!("device connection ended: {error:#}");
            }
        });
        Ok(())
    }

    async fn serve_leg(self: &Arc<Self>, conn: &str) -> Result<()> {
        let config = &self.config;
        let identity = &config.identity;
        let role = Role::Leg(conn);
        let socket = dial(&config.relay, &identity.host_id(), identity, role).await?;
        let auth = HostAuth {
            identity,
            trust: &config.trust,
            pending: &self.pending,
            approve: &*config.approve,
        };
        let (stream, device) = session::accept(into_stream(socket), auth).await?;
        self.commands.send(Command::SyncDevices)?;

        let token = CancellationToken::new();
        let replaced = {
            let mut live = self.live.lock().expect("live lock poisoned");
            live.insert(device.pin.clone(), token.clone())
        };
        if let Some(replaced) = replaced {
            replaced.cancel();
        }
        // A revocation between authorization and registration would miss the token.
        if config.trust.find(Pin::parse(&device.pin)?)?.is_none() {
            bail!("device was revoked while connecting");
        }
        tokio::select! {
            result = (config.handler)(stream, device) => result,
            () = token.cancelled() => bail!("device was revoked or connected again"),
        }
    }
}
