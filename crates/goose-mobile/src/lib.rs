//! The part of Gosling shared by the iPhone and Android apps: pairing with a
//! laptop, the encrypted connection, and talking ACP to goose.

mod connection;
mod phone;

pub use connection::{AgentInfo, Chat, ChatPage, Connection, Event};
pub use phone::{PairedLaptop, PairingScreen, Phone, PhoneKey};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum GoslingError {
    #[error("Your laptop is offline, or goose isn't sharing on it.")]
    LaptopOffline,
    #[error("Your laptop doesn't accept this phone. Pair it again.")]
    NotAccepted,
    #[error("{0}")]
    Failed(String),
}

impl From<anyhow::Error> for GoslingError {
    fn from(error: anyhow::Error) -> Self {
        use goose_remote::{DeviceRefused, RelayClosed};
        if error.is::<DeviceRefused>() {
            return Self::NotAccepted;
        }
        match error
            .downcast_ref::<RelayClosed>()
            .map(|closed| closed.code)
        {
            Some(RelayClosed::HOST_OFFLINE) => Self::LaptopOffline,
            Some(RelayClosed::UNAUTHORIZED | RelayClosed::REVOKED) => Self::NotAccepted,
            Some(RelayClosed::BUSY) => {
                Self::Failed("The relay is limiting traffic. Try again in a minute.".into())
            }
            _ => Self::Failed(format!("{error:#}")),
        }
    }
}
