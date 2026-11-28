//! Local storage (connections, query history, settings) and OS keychain integration.

pub mod db;
pub mod keychain;

pub use db::LocalStorage;
pub use keychain::Keychain;
pub use queryn_core::{QuerynError, Result};
