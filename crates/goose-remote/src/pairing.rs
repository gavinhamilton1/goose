//! Pairing material. The QR code carries one random ticket; two unrelated values
//! are derived from it. The relay sees only the first, so it cannot produce the
//! proof the laptop demands inside the encrypted channel.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use aws_lc_rs::hmac;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::hex;
use crate::identity::{validate_host_id, Pin};

pub const TICKET_LIFETIME: Duration = Duration::from_secs(120);
const OFFER_PREFIX: &str = "gosling-pair:1:";

/// Contents of the pairing QR code. Secret until used or expired.
#[derive(Clone, Serialize, Deserialize)]
pub struct PairingOffer {
    pub relay: String,
    pub host_id: String,
    pub host_pin: String,
    ticket: String,
}

impl PairingOffer {
    pub fn new(relay: String, host_id: String, host_pin: Pin) -> Result<Self> {
        Ok(Self {
            relay,
            host_id,
            host_pin: host_pin.to_string(),
            ticket: hex::encode(&crate::random::<32>()?),
        })
    }

    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{OFFER_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn decode(value: &str) -> Result<Self> {
        let body = value
            .trim()
            .strip_prefix(OFFER_PREFIX)
            .context("not a pairing code")?;
        let offer: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body)?)?;
        validate_host_id(&offer.host_id)?;
        Pin::parse(&offer.host_pin)?;
        offer.ticket()?;
        Ok(offer)
    }

    fn ticket(&self) -> Result<[u8; 32]> {
        hex::decode_array(&self.ticket)
    }

    pub fn relay_ticket(&self) -> Result<[u8; 32]> {
        Ok(derive(&self.ticket()?, b"goose-remote relay ticket v1"))
    }

    pub(crate) fn proof(&self, exporter: &[u8; 32]) -> Result<[u8; 32]> {
        Ok(derive(&proof_key(&self.ticket()?), exporter))
    }
}

fn derive(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), message);
    let mut out = [0; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn proof_key(ticket: &[u8; 32]) -> [u8; 32] {
    derive(ticket, b"goose-remote host proof v1")
}

/// The laptop's side of an outstanding offer.
pub struct PendingPairing {
    proof_key: [u8; 32],
    expires_at: Instant,
}

impl PendingPairing {
    pub fn new(offer: &PairingOffer, lifetime: Duration) -> Result<Self> {
        Ok(Self {
            proof_key: proof_key(&offer.ticket()?),
            expires_at: Instant::now() + lifetime,
        })
    }

    pub fn accepts(&self, proof: &[u8; 32], exporter: &[u8; 32]) -> bool {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.proof_key);
        Instant::now() < self.expires_at && hmac::verify(&key, exporter, proof).is_ok()
    }
}

/// What the laptop shows its owner before accepting a device.
#[derive(Clone, Debug)]
pub struct PairingRequest {
    pub label: String,
    /// Must match the code on the phone.
    pub code: String,
    pub pin: Pin,
}
