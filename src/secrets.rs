//! Password storage in the OS keyring: the freedesktop Secret Service
//! (gnome-keyring / KWallet) on Linux, the login Keychain on macOS.
//! One entry per profile, keyed by the profile's id.

use keyring::v1::{Entry, Error};

use crate::config::LEGACY_PROFILE_ID;

const SERVICE: &str = "rust-openconnect-gui";
const USER: &str = "vpn-password";

/// The migrated profile keeps the original entry, so upgrading doesn't lose
/// the saved password.
fn account(profile_id: &str) -> String {
    if profile_id == LEGACY_PROFILE_ID {
        USER.into()
    } else {
        format!("{USER}-{profile_id}")
    }
}

fn entry(profile_id: &str) -> Result<Entry, String> {
    Entry::new(SERVICE, &account(profile_id)).map_err(|e| format!("keyring unavailable: {e}"))
}

/// Load the profile's saved VPN password, if any.
pub fn load(profile_id: &str) -> Result<Option<String>, String> {
    let entry = entry(profile_id)?;
    match entry.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("could not read keyring: {e}")),
    }
}

pub fn store(profile_id: &str, password: &str) -> Result<(), String> {
    entry(profile_id)?.set_password(password).map_err(|e| format!("could not save password to keyring: {e}"))
}

pub fn forget(profile_id: &str) -> Result<(), String> {
    match entry(profile_id)?.delete_credential() {
        Ok(()) => Ok(()),
        // Nothing saved yet — that's the same end state the user wants.
        Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("could not delete password from keyring: {e}")),
    }
}

/// Used by preflight: proves the keyring is reachable without changing anything.
pub fn probe(profile_id: &str) -> Result<String, String> {
    let entry = entry(profile_id)?;
    match entry.get_password() {
        Ok(_) => Ok("reachable — saved password present".into()),
        Err(Error::NoEntry) => Ok("reachable — no password saved yet".into()),
        Err(e) => Err(format!("not reachable: {e}")),
    }
}
