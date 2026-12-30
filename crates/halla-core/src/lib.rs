//! Halla's Google Keep core: sign-in, the Android sync protocol and an offline-first store.
//!
//! The protocol is undocumented. It was worked out from gkeepapi, gpsoauth and
//! robert-crandall/gkeep (all MIT). See `docs/internals.md` for how the pieces fit together.
pub mod auth;
pub mod client;
#[cfg(feature = "fake")]
pub mod fake;
pub mod format;
pub mod keyring;
pub mod model;
pub mod store;
pub mod sync;
pub mod wire;

pub use auth::Credentials;
pub use client::KeepClient;
pub use model::{Item, Label, Media, Note, NoteKind};
pub use store::Store;
pub use sync::{Report, sync};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Google refused the sign-in; the string is its error code (`BadAuthentication`, …).
    #[error("Google refused the sign-in ({0})")]
    Login(String),
    #[error("Keep returned HTTP {code}: {message}")]
    Api { code: u16, message: String },
    #[error("could not reach Google: {0}")]
    Http(reqwest::Error),
    #[error("unexpected answer from Keep: {0}")]
    Protocol(&'static str),
    #[error("Keep reported a merge conflict on note part {0}; nothing local was discarded")]
    MergeConflict(String),
    #[error("local database: {0}")]
    Store(#[from] rusqlite::Error),
    #[error("reading JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("system keyring: {0}")]
    Keyring(#[from] oo7::Error),
    #[error("there is already a label with that name")]
    LabelExists,
    #[error("no such note, item or label: {0}")]
    NotFound(String),
}

impl From<reqwest::Error> for Error {
    // URLs of media downloads are signed, so they must not end up in logs.
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
