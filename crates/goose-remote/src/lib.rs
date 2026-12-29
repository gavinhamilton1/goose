//! Remote access to goose through a relay that cannot read the traffic.
//!
//! Laptop and phone each dial out to the relay, which joins the two sockets.
//! A mutually authenticated TLS 1.3 session runs inside that joined stream, so
//! the relay handles ciphertext only. The laptop decides who may connect.
//!
//! Prototype: role checks, step-up approval and auditing are not here yet, so
//! an accepted device gets everything [`Agent`] lets through.

mod agent;
mod device;
mod hex;
mod host;
mod identity;
mod pairing;
pub mod session;
mod storage;
mod tls;
mod transport;
mod trust;

pub use agent::Agent;
pub use device::{Device, PairedHost};
pub use host::{Host, HostConfig, RevocationHandler, StreamHandler};
pub use identity::{Identity, IdentitySigner, Pin};
pub use pairing::{PairingOffer, PairingRequest, TICKET_LIFETIME as PAIRING_LIFETIME};
pub use session::DeviceRefused;
pub use transport::{RelayClosed, RelayStream};
pub use trust::{TrustStore, TrustedDevice};

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes);
    let mut out = [0; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

pub(crate) fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut bytes = [0; N];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| anyhow::anyhow!("no system randomness"))?;
    Ok(bytes)
}
