use std::sync::Arc;

use anyhow::anyhow;
use goose_remote::{Device, Identity, IdentitySigner, PairedHost, PairingOffer};

use crate::{Connection, GoslingError};

/// The phone's identity key. The app keeps it in secure hardware, so this side
/// can ask for signatures but never see the key.
#[uniffi::export(with_foreign)]
pub trait PhoneKey: Send + Sync {
    /// P-256, uncompressed SEC1 point (65 bytes).
    fn public_key(&self) -> Vec<u8>;
    /// ECDSA over SHA-256 of `message`, DER encoded.
    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, GoslingError>;
}

impl From<uniffi::UnexpectedUniFFICallbackError> for GoslingError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed(error.reason)
    }
}

struct Signer {
    key: Arc<dyn PhoneKey>,
    public_key: Vec<u8>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PhoneKey")
    }
}

impl IdentitySigner for Signer {
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    fn sign(&self, message: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(self.key.sign(message.to_vec())?)
    }
}

/// A laptop this phone has paired with. Contains no secrets.
#[derive(Clone, Debug, uniffi::Record)]
pub struct PairedLaptop {
    pub relay: String,
    pub host_id: String,
    pub host_pin: String,
}

#[uniffi::export(with_foreign)]
pub trait PairingScreen: Send + Sync {
    /// The owner checks that the laptop shows the same code before approving.
    fn show_code(&self, code: String);
}

#[derive(uniffi::Object)]
pub struct Phone {
    device: Device,
}

#[uniffi::export(async_runtime = "tokio")]
impl Phone {
    /// `relay_seed` is 32 random bytes the app stores alongside its key. It only
    /// gets this phone past the relay and grants nothing on the laptop.
    #[uniffi::constructor]
    pub fn new(
        key: Arc<dyn PhoneKey>,
        relay_seed: Vec<u8>,
        label: String,
    ) -> Result<Self, GoslingError> {
        let seed: [u8; 32] = relay_seed
            .try_into()
            .map_err(|_| anyhow!("the relay seed must be 32 bytes"))?;
        let public_key = key.public_key();
        let identity = Identity::with_signer(Arc::new(Signer { key, public_key }), &seed)?;
        Ok(Self {
            device: Device::new(identity, label),
        })
    }

    pub async fn pair(
        &self,
        code: String,
        screen: Arc<dyn PairingScreen>,
    ) -> Result<PairedLaptop, GoslingError> {
        let offer = PairingOffer::decode(&code)
            .map_err(|_| anyhow!("That isn't a complete Gosling pairing code."))?;
        let (host, _stream) = self
            .device
            .pair(&offer, |code| screen.show_code(code))
            .await?;
        Ok(PairedLaptop {
            relay: host.relay,
            host_id: host.host_id,
            host_pin: host.host_pin,
        })
    }

    pub async fn connect(&self, laptop: PairedLaptop) -> Result<Arc<Connection>, GoslingError> {
        let host = PairedHost {
            relay: laptop.relay,
            host_id: laptop.host_id,
            host_pin: laptop.host_pin,
        };
        let stream = self.device.connect(&host).await?;
        Ok(Arc::new(Connection::over(stream).await?))
    }
}
