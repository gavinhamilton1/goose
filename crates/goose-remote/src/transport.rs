//! Carries a byte stream over the relay's WebSocket.
//!
//! Frames are `0 | data` or `1 | u32 bytes acknowledged`. The window keeps a slow
//! phone from making the relay buffer without limit.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Bytes, Message};
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};
use url::Url;

use crate::hex;
use crate::identity::Identity;

pub type RelayStream = DuplexStream;
pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CHUNK: usize = 64 * 1024;
const WINDOW: usize = 1024 * 1024;
const ACK_EVERY: usize = 128 * 1024;
const RELAY_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const PING_EVERY: Duration = Duration::from_secs(25);

#[derive(Debug, thiserror::Error)]
#[error("relay closed the connection: {reason} ({code})")]
pub struct RelayClosed {
    pub code: u16,
    pub reason: String,
}

impl RelayClosed {
    pub const UNAUTHORIZED: u16 = 4003;
    pub const HOST_OFFLINE: u16 = 4004;
    pub const REVOKED: u16 = 4011;
    /// Too many connections or too much traffic.
    pub const BUSY: u16 = 4029;
}

#[derive(Clone, Copy)]
pub(crate) enum Role<'a> {
    Control,
    Leg(&'a str),
    Device(Option<[u8; 32]>),
}

pub(crate) fn parse_relay_url(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "wss" => Ok(url),
        "ws" if loopback => Ok(url),
        _ => bail!("the relay must use wss://"),
    }
}

fn outer_tls() -> Result<Connector> {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

/// Opens a relay socket and proves possession of the relay key.
pub(crate) async fn dial(
    relay: &str,
    host_id: &str,
    identity: &Identity,
    role: Role<'_>,
) -> Result<Socket> {
    timeout(RELAY_TIMEOUT, async {
        let path = match role {
            Role::Control => "control".to_string(),
            Role::Leg(conn) => format!("legs/{conn}"),
            Role::Device(_) => "device".to_string(),
        };
        let url = parse_relay_url(relay)?.join(&format!("/v1/hosts/{host_id}/{path}"))?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(CHUNK + 1))
            .max_frame_size(Some(CHUNK + 1));
        let (mut socket, _) =
            connect_async_tls_with_config(url.as_str(), Some(config), true, Some(outer_tls()?))
                .await
                .map_err(refused)?;

        let challenge = read_json(&mut socket).await?;
        let nonce = challenge["nonce"].as_str().context("bad challenge")?;
        let conn = challenge["conn"].as_str().context("bad challenge")?;
        let (name, ticket) = match role {
            Role::Control => ("control", None),
            Role::Leg(expected) if expected != conn => bail!("relay sent the wrong connection"),
            Role::Leg(_) => ("leg", None),
            Role::Device(ticket) => ("device", ticket),
        };
        let message = format!("goose-remote-relay-v1|{name}|{host_id}|{conn}|{nonce}");
        let mut answer = json!({
            "key": hex::encode(&identity.relay_key()),
            "sig": hex::encode(&identity.sign_for_relay(message.as_bytes())),
        });
        if let Some(ticket) = ticket {
            answer["ticket"] = Value::String(hex::encode(&ticket));
        }
        send_json(&mut socket, &answer).await?;

        let expected = if name == "control" { "ok" } else { "ready" };
        if read_json(&mut socket).await?["t"] != expected {
            bail!("unexpected relay reply");
        }
        Ok(socket)
    })
    .await
    .context("the relay did not answer")?
}

fn refused(error: tungstenite::Error) -> anyhow::Error {
    match error {
        tungstenite::Error::Http(response)
            if response.status() == tungstenite::http::StatusCode::TOO_MANY_REQUESTS =>
        {
            RelayClosed {
                code: RelayClosed::BUSY,
                reason: "too many connections".into(),
            }
            .into()
        }
        error => error.into(),
    }
}

pub(crate) async fn send_json(socket: &mut Socket, value: &Value) -> Result<()> {
    Ok(socket.send(Message::text(value.to_string())).await?)
}

/// The next JSON message, skipping keepalive replies.
pub(crate) async fn read_json(socket: &mut Socket) -> Result<Value> {
    loop {
        match socket.next().await.context("relay connection lost")?? {
            Message::Text(text) if text.as_str() == "pong" => {}
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(frame) => return Err(closed(frame).into()),
            Message::Binary(_) => bail!("unexpected relay data"),
            _ => {}
        }
    }
}

fn closed(frame: Option<tokio_tungstenite::tungstenite::protocol::CloseFrame>) -> RelayClosed {
    frame.map_or(
        RelayClosed {
            code: 1006,
            reason: "no reason given".into(),
        },
        |frame| RelayClosed {
            code: frame.code.into(),
            reason: frame.reason.to_string(),
        },
    )
}

enum Signal {
    /// The peer consumed this many of our bytes.
    Credit(usize),
    /// We consumed this many of the peer's bytes.
    Consumed(usize),
}

/// Adapts a joined socket to a byte stream. Dropping the stream closes the socket.
pub(crate) fn into_stream(socket: Socket) -> RelayStream {
    let (near, far) = tokio::io::duplex(CHUNK);
    tokio::spawn(async move {
        let (reader, writer) = tokio::io::split(far);
        let (sink, source) = socket.split();
        let (signals, inbox) = mpsc::unbounded_channel();
        let (received, queue) = mpsc::unbounded_channel();
        let queued = AtomicUsize::new(0);
        let inbound = async {
            // Keeps delivering what already arrived after the socket closes.
            let (received, delivered) = tokio::join!(
                receive_loop(source, received, &queued, signals.clone()),
                deliver_loop(writer, queue, &queued, signals),
            );
            received.and(delivered)
        };
        tokio::pin!(inbound);
        let result = tokio::select! {
            result = &mut inbound => result,
            sent = send_loop(sink, reader, inbox) => {
                // On success our close frame is queued behind the last data, and
                // dropping the socket now could discard both. On failure, data we
                // already received may still be undelivered. Either way, wait for
                // the socket to finish.
                match sent {
                    Ok(()) => timeout(CLOSE_TIMEOUT, inbound).await.unwrap_or(Ok(())),
                    Err(error) => inbound.await.and(Err(error)),
                }
            }
        };
        if let Err(error) = result {
            tracing::debug!("relay stream ended: {error:#}");
        }
    });
    near
}

async fn send_loop(
    mut sink: SplitSink<Socket, Message>,
    mut reader: ReadHalf<DuplexStream>,
    mut inbox: mpsc::UnboundedReceiver<Signal>,
) -> Result<()> {
    let mut chunk = vec![0; CHUNK];
    let mut unacknowledged = 0;
    let mut consumed = 0;
    let mut ping = tokio::time::interval(PING_EVERY);
    loop {
        tokio::select! {
            signal = inbox.recv() => match signal.context("receiver stopped")? {
                Signal::Credit(bytes) => {
                    unacknowledged = usize::saturating_sub(unacknowledged, bytes);
                }
                Signal::Consumed(bytes) => {
                    consumed += bytes;
                    if consumed >= ACK_EVERY {
                        let mut frame = vec![1];
                        frame.extend(u32::try_from(consumed)?.to_be_bytes());
                        sink.send(Message::binary(frame)).await?;
                        consumed = 0;
                    }
                }
            },
            read = reader.read(&mut chunk), if unacknowledged + CHUNK <= WINDOW => {
                let length = read?;
                if length == 0 {
                    sink.close().await?;
                    return Ok(());
                }
                let mut frame = Vec::with_capacity(length + 1);
                frame.push(0);
                frame.extend(chunk.iter().take(length));
                unacknowledged += length;
                sink.send(Message::binary(frame)).await?;
            }
            _ = ping.tick() => sink.send(Message::text("ping")).await?,
        }
    }
}

/// Never waits for the application, because credit may be behind data in the
/// socket: waiting would deadlock two endpoints that are both sending. The
/// peer's window is what bounds the queue, so exceeding it is an error.
async fn receive_loop(
    mut source: SplitStream<Socket>,
    received: mpsc::UnboundedSender<Bytes>,
    queued: &AtomicUsize,
    signals: mpsc::UnboundedSender<Signal>,
) -> Result<()> {
    while let Some(message) = source.next().await {
        match message? {
            Message::Binary(frame) => match frame.first() {
                Some(0) => {
                    let data = frame.slice(1..);
                    if received.is_closed() {
                        continue;
                    }
                    if queued.fetch_add(data.len(), Ordering::Relaxed) + data.len() > WINDOW {
                        bail!("peer ignored flow control");
                    }
                    // Fails only once the application has hung up.
                    let _ = received.send(data);
                }
                Some(1) => {
                    let count: [u8; 4] = frame.slice(1..).as_ref().try_into().context("bad ack")?;
                    let count = u32::from_be_bytes(count);
                    let _ = signals.send(Signal::Credit(count as usize));
                }
                _ => bail!("unknown frame"),
            },
            Message::Close(frame) => return Err(closed(frame).into()),
            _ => {}
        }
    }
    Ok(())
}

async fn deliver_loop(
    mut writer: WriteHalf<DuplexStream>,
    mut queue: mpsc::UnboundedReceiver<Bytes>,
    queued: &AtomicUsize,
    signals: mpsc::UnboundedSender<Signal>,
) -> Result<()> {
    while let Some(data) = queue.recv().await {
        writer.write_all(&data).await?;
        queued.fetch_sub(data.len(), Ordering::Relaxed);
        let _ = signals.send(Signal::Consumed(data.len()));
    }
    Ok(())
}
