//! Establishes an authorized session over any byte stream.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::future::BoxFuture;
use rustls::pki_types::ServerName;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;
use tokio_rustls::{client, server, TlsAcceptor, TlsConnector};

use crate::hex;
use crate::identity::{Identity, Pin};
pub use crate::pairing::PendingPairing;
use crate::pairing::{PairingOffer, PairingRequest};
use crate::tls;
use crate::trust::{TrustStore, TrustedDevice};

#[derive(Debug, thiserror::Error)]
#[error("the laptop refused this device")]
pub struct DeviceRefused;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_FRAME: usize = 4096;
const MAX_LABEL_CHARS: usize = 40;

pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// Asks the person at the laptop whether to accept a device.
pub type Approver = dyn Fn(PairingRequest) -> BoxFuture<'static, bool> + Send + Sync;

#[derive(Serialize, Deserialize)]
struct DeviceHello {
    label: String,
    relay_key: String,
    proof: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HostReply {
    Ready,
    ConfirmOnLaptop,
    Rejected,
}

async fn write_frame(io: &mut impl Io, value: &impl Serialize) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    io.write_u32(u32::try_from(body.len())?).await?;
    io.write_all(&body).await?;
    io.flush().await?;
    Ok(())
}

async fn read_frame<T: DeserializeOwned>(io: &mut impl Io) -> Result<T> {
    let length = io.read_u32().await? as usize;
    if length > MAX_FRAME {
        bail!("handshake frame too large");
    }
    let mut body = vec![0; length];
    io.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

fn exporter(connection: &rustls::ConnectionCommon<impl Sized>, label: &[u8]) -> Result<[u8; 32]> {
    Ok(connection.export_keying_material([0; 32], label, None)?)
}

fn comparison_code(connection: &rustls::ConnectionCommon<impl Sized>) -> Result<String> {
    let bytes = exporter(connection, b"goose-remote comparison code")?;
    let number = u64::from_be_bytes(bytes[..8].try_into()?) % 1_000_000;
    Ok(format!("{:03} {:03}", number / 1000, number % 1000))
}

fn printable(label: &str) -> String {
    label
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\'' | '(' | ')'))
        .take(MAX_LABEL_CHARS)
        .collect()
}

pub struct HostAuth<'a> {
    pub identity: &'a Identity,
    pub trust: &'a TrustStore,
    pub pending: &'a Mutex<Option<PendingPairing>>,
    pub approve: &'a Approver,
}

/// Laptop side. Returns only once the device is authorized.
pub async fn accept<S: Io>(
    io: S,
    auth: HostAuth<'_>,
) -> Result<(server::TlsStream<S>, TrustedDevice)> {
    let acceptor = TlsAcceptor::from(tls::host_config(auth.identity)?);
    let (mut stream, hello) = timeout(HANDSHAKE_TIMEOUT, async {
        let mut stream = acceptor.accept(io).await?;
        let hello: DeviceHello = read_frame(&mut stream).await?;
        anyhow::Ok((stream, hello))
    })
    .await
    .context("handshake timed out")??;

    let connection = stream.get_ref().1;
    let certificate = connection
        .peer_certificates()
        .and_then(<[_]>::first)
        .context("device sent no certificate")?;
    let pin = Pin::of_certificate(certificate)?;

    if let Some(device) = auth.trust.find(pin)? {
        write_frame(&mut stream, &HostReply::Ready).await?;
        return Ok((stream, device));
    }

    let code = comparison_code(connection)?;
    let proof_context = exporter(connection, b"goose-remote pairing proof")?;
    if !redeem(auth.pending, hello.proof.as_deref(), &proof_context) {
        write_frame(&mut stream, &HostReply::Rejected).await.ok();
        bail!("device {pin} is not paired");
    }

    hex::decode_array::<32>(&hello.relay_key)?;
    let device = TrustedDevice {
        pin: pin.to_string(),
        relay_key: hello.relay_key,
        label: printable(&hello.label),
    };
    write_frame(&mut stream, &HostReply::ConfirmOnLaptop).await?;
    let request = PairingRequest {
        label: device.label.clone(),
        code,
        pin,
    };
    let approved = timeout(APPROVAL_TIMEOUT, (auth.approve)(request)).await;
    if !matches!(approved, Ok(true)) {
        write_frame(&mut stream, &HostReply::Rejected).await.ok();
        bail!("pairing was not approved");
    }
    auth.trust.add(device.clone())?;
    write_frame(&mut stream, &HostReply::Ready).await?;
    Ok((stream, device))
}

/// A valid proof uses the offer up, whether or not the owner then approves.
fn redeem(
    pending: &Mutex<Option<PendingPairing>>,
    proof: Option<&str>,
    context: &[u8; 32],
) -> bool {
    let Some(Ok(proof)) = proof.map(hex::decode_array::<32>) else {
        return false;
    };
    let mut pending = pending.lock().expect("pairing lock poisoned");
    let valid = pending
        .as_ref()
        .is_some_and(|offer| offer.accepts(&proof, context));
    if valid {
        *pending = None;
    }
    valid
}

/// Phone side, for a laptop that already trusts this device.
pub async fn connect<S: Io>(
    io: S,
    identity: &Identity,
    host: Pin,
    label: &str,
) -> Result<client::TlsStream<S>> {
    open(io, identity, host, label, None, |_| {}).await
}

/// Phone side of first contact. `show_code` receives the code to compare.
pub async fn pair<S: Io>(
    io: S,
    identity: &Identity,
    offer: &PairingOffer,
    label: &str,
    show_code: impl FnOnce(String),
) -> Result<client::TlsStream<S>> {
    let host = Pin::parse(&offer.host_pin)?;
    open(io, identity, host, label, Some(offer), show_code).await
}

async fn open<S: Io>(
    io: S,
    identity: &Identity,
    host: Pin,
    label: &str,
    offer: Option<&PairingOffer>,
    show_code: impl FnOnce(String),
) -> Result<client::TlsStream<S>> {
    let connector = TlsConnector::from(tls::device_config(identity, host)?);
    let name = ServerName::try_from(tls::SERVER_NAME)?;
    let (mut stream, reply) = timeout(HANDSHAKE_TIMEOUT, async {
        let mut stream = connector.connect(name, io).await?;
        let context = exporter(stream.get_ref().1, b"goose-remote pairing proof")?;
        let proof = offer
            .map(|offer| offer.proof(&context))
            .transpose()?
            .map(|proof| hex::encode(&proof));
        let hello = DeviceHello {
            label: label.to_string(),
            relay_key: hex::encode(&identity.relay_key()),
            proof,
        };
        write_frame(&mut stream, &hello).await?;
        let reply: HostReply = read_frame(&mut stream).await?;
        anyhow::Ok((stream, reply))
    })
    .await
    .context("handshake timed out")??;

    let reply = if reply == HostReply::ConfirmOnLaptop && offer.is_some() {
        show_code(comparison_code(stream.get_ref().1)?);
        timeout(
            APPROVAL_TIMEOUT + HANDSHAKE_TIMEOUT,
            read_frame(&mut stream),
        )
        .await
        .context("no answer from the laptop")??
    } else {
        reply
    };
    match reply {
        HostReply::Ready => Ok(stream),
        _ => bail!(DeviceRefused),
    }
}
