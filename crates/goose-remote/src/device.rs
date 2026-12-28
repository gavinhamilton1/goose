use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio_rustls::client::TlsStream;

use crate::identity::{Identity, Pin};
use crate::pairing::PairingOffer;
use crate::session;
use crate::transport::{dial, into_stream, RelayStream, Role};

/// What a phone remembers about a laptop. Contains no secrets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedHost {
    pub relay: String,
    pub host_id: String,
    pub host_pin: String,
}

pub struct Device {
    identity: Identity,
    label: String,
}

impl Device {
    pub fn new(identity: Identity, label: impl Into<String>) -> Self {
        Self {
            identity,
            label: label.into(),
        }
    }

    pub fn pin(&self) -> Pin {
        self.identity.pin()
    }

    pub async fn pair(
        &self,
        offer: &PairingOffer,
        show_code: impl FnOnce(String),
    ) -> Result<(PairedHost, TlsStream<RelayStream>)> {
        let role = Role::Device(Some(offer.relay_ticket()?));
        let socket = dial(&offer.relay, &offer.host_id, &self.identity, role).await?;
        let io = into_stream(socket);
        let stream = session::pair(io, &self.identity, offer, &self.label, show_code).await?;
        let host = PairedHost {
            relay: offer.relay.clone(),
            host_id: offer.host_id.clone(),
            host_pin: offer.host_pin.clone(),
        };
        Ok((host, stream))
    }

    pub async fn connect(&self, host: &PairedHost) -> Result<TlsStream<RelayStream>> {
        crate::identity::validate_host_id(&host.host_id)?;
        let pin = Pin::parse(&host.host_pin)?;
        let role = Role::Device(None);
        let socket = dial(&host.relay, &host.host_id, &self.identity, role).await?;
        session::connect(into_stream(socket), &self.identity, pin, &self.label).await
    }
}
