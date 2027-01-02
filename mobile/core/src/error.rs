//! The errors the app sees from a call into the core. Each carries a
//! sentence to show as it is.

/// Why a call into the core didn't work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum CoreError {
    /// The text isn't a pairing code this app reads, or the details typed
    /// don't make a machine.
    #[error("{message}")]
    BadCode { message: String },
    /// The code has stopped working: show a new one on the machine.
    #[error("{message}")]
    Expired { message: String },
    /// Pairing didn't go through, and why.
    #[error("{message}")]
    Pairing { message: String },
    /// The machine couldn't be reached, or didn't present the host key the
    /// code named.
    #[error("{message}")]
    Connection { message: String },
    /// The phone's keystore refused (no Secure Enclave, or a key is gone).
    #[error("{message}")]
    Key { message: String },
    /// The phone's own storage failed.
    #[error("{message}")]
    Storage { message: String },
    /// There is no machine by that id.
    #[error("There's no machine by that name on this phone.")]
    NoSuchMachine,
}

impl CoreError {
    pub fn message(&self) -> String {
        self.to_string()
    }

    pub(crate) fn storage(e: impl std::fmt::Display) -> Self {
        CoreError::Storage {
            message: format!("This phone couldn't save its machines: {e}."),
        }
    }
}
