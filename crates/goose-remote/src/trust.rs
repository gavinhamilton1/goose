use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::identity::Pin;
use crate::storage;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub pin: String,
    pub relay_key: String,
    pub label: String,
}

/// The laptop's list of paired devices. Read from disk on every decision, and
/// any read failure is an error so callers refuse the connection.
#[derive(Clone, Debug)]
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn devices(&self) -> Result<Vec<TrustedDevice>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("trust file is malformed"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn find(&self, pin: Pin) -> Result<Option<TrustedDevice>> {
        let pin = pin.to_string();
        Ok(self.devices()?.into_iter().find(|device| device.pin == pin))
    }

    pub fn add(&self, device: TrustedDevice) -> Result<()> {
        self.update(|devices| {
            devices.retain(|existing| existing.pin != device.pin);
            devices.push(device);
        })
    }

    pub fn remove(&self, pin: Pin) -> Result<()> {
        let pin = pin.to_string();
        self.update(|devices| devices.retain(|device| device.pin != pin))
    }

    fn update(&self, change: impl FnOnce(&mut Vec<TrustedDevice>)) -> Result<()> {
        use fs2::FileExt as _;

        let parent = self.path.parent().context("trust path has no parent")?;
        storage::ensure_private_dir(parent)?;
        let lock = std::fs::File::create(self.path.with_extension("lock"))?;
        lock.lock_exclusive()?;
        let mut devices = self.devices()?;
        change(&mut devices);
        storage::write_private(&self.path, &serde_json::to_vec_pretty(&devices)?)
    }
}
