use queryn_core::{QuerynError, Result, SecretPassword};
use uuid::Uuid;

#[cfg(debug_assertions)]
const SERVICE_NAME: &str = "dev.queryn.postgres.dev";
#[cfg(not(debug_assertions))]
const SERVICE_NAME: &str = "dev.queryn.postgres";

/// OS keychain wrapper for storing connection passwords securely.
pub struct Keychain;

impl Keychain {
    fn account_key(connection_id: Uuid) -> String {
        format!("conn:{connection_id}")
    }

    pub fn set_password(connection_id: Uuid, password: &SecretPassword) -> Result<()> {
        let entry = keyring::Entry::new(SERVICE_NAME, &Self::account_key(connection_id))
            .map_err(|e| QuerynError::Storage(format_keychain_error("open keychain", &e)))?;

        if password.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => return Ok(()),
                Err(e) => {
                    return Err(QuerynError::Storage(format_keychain_error(
                        "clear keychain password",
                        &e,
                    )));
                }
            }
        }

        entry
            .set_password(password.expose())
            .map_err(|e| QuerynError::Storage(format_keychain_error("store password", &e)))
    }

    pub fn get_password(connection_id: Uuid) -> Result<Option<SecretPassword>> {
        let entry = keyring::Entry::new(SERVICE_NAME, &Self::account_key(connection_id))
            .map_err(|e| QuerynError::Storage(format_keychain_error("open keychain", &e)))?;

        match entry.get_password() {
            Ok(pw) => Ok(Some(SecretPassword::new(pw))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(QuerynError::Storage(format_keychain_error(
                "read password",
                &e,
            ))),
        }
    }

    pub fn delete_password(connection_id: Uuid) -> Result<()> {
        let entry = keyring::Entry::new(SERVICE_NAME, &Self::account_key(connection_id))
            .map_err(|e| QuerynError::Storage(format_keychain_error("open keychain", &e)))?;

        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(QuerynError::Storage(format_keychain_error(
                "delete password",
                &e,
            ))),
        }
    }
}

fn format_keychain_error(action: &str, err: &keyring::Error) -> String {
    format_keychain_error_str(action, &err.to_string(), cfg!(target_os = "linux"))
}

fn format_keychain_error_str(action: &str, err_msg: &str, is_linux: bool) -> String {
    let base = format!("failed to {action} in OS keychain: {err_msg}");
    if is_linux {
        let lower = err_msg.to_ascii_lowercase();
        if lower.contains("secret")
            || lower.contains("dbus")
            || lower.contains("d-bus")
            || lower.contains("no storage")
            || lower.contains("platform")
            || lower.contains("collection")
        {
            return format!(
                "{base}. On Linux, Queryn requires a running Secret Service daemon (such as GNOME Keyring or KWallet)."
            );
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_secret_service_error_includes_actionable_hint() {
        let msg =
            format_keychain_error_str("store password", "D-Bus secret service unavailable", true);
        assert!(msg.contains("Secret Service daemon"));
        assert!(msg.contains("GNOME Keyring"));

        let win_msg = format_keychain_error_str("store password", "access denied", false);
        assert!(!win_msg.contains("GNOME Keyring"));
    }
}
