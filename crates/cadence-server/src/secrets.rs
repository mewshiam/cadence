//! Passwords are stored encrypted and never leave the server unmasked.
//!
//! The settings rows in the database keep the secret fields empty; the values live in the
//! `secrets` table, sealed by DPAPI (machine scope) on Windows and by XChaCha20-Poly1305
//! with a key file in the data directory elsewhere. The dashboard receives
//! [`MASK`] in their place: a patch that sends the mask back keeps the stored value.

use std::path::Path;
use std::sync::Arc;

use cadence_core::{Error, Result, Settings};
use cadence_storage::Storage;
use serde_json::Value;

/// What the dashboard sees instead of a stored secret.
pub const MASK: &str = "••••••••";

/// Settings fields that hold secrets, by the key they are stored under.
pub const SECRET_KEYS: [&str; 3] = [
    "teamspeak.password",
    "teamspeak.channel_password",
    "proxy.password",
];

fn secret_mut<'a>(settings: &'a mut Settings, key: &str) -> Option<&'a mut String> {
    match key {
        "teamspeak.password" => Some(&mut settings.teamspeak.password),
        "teamspeak.channel_password" => Some(&mut settings.teamspeak.channel_password),
        "proxy.password" => Some(&mut settings.proxy.password),
        _ => None,
    }
}

fn secret_ref<'a>(settings: &'a Settings, key: &str) -> Option<&'a str> {
    match key {
        "teamspeak.password" => Some(settings.teamspeak.password.as_str()),
        "teamspeak.channel_password" => Some(settings.teamspeak.channel_password.as_str()),
        "proxy.password" => Some(settings.proxy.password.as_str()),
        _ => None,
    }
}

fn at_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    let (section, field) = key.split_once('.')?;
    value.get_mut(section)?.get_mut(field)
}

/// Replace the secret fields of `settings` with [`MASK`] when they are set.
pub fn masked(settings: &Settings) -> Result<Value> {
    let mut value = serde_json::to_value(settings).map_err(|e| Error::Internal(e.to_string()))?;
    for key in SECRET_KEYS {
        if let Some(field) = at_mut(&mut value, key) {
            let set = field.as_str().is_some_and(|text| !text.is_empty());
            if set {
                *field = Value::String(MASK.to_string());
            }
        }
    }
    Ok(value)
}

/// Seals secrets so that only this machine (Windows) or this data directory (elsewhere)
/// can open them.
enum Protector {
    #[cfg(windows)]
    Dpapi,
    #[cfg(not(windows))]
    Key([u8; 32]),
}

#[cfg(not(windows))]
mod sealed {
    use super::Protector;
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{XChaCha20Poly1305, XNonce};
    use cadence_core::{Error, Result};
    use rand::RngCore;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    const VERSION: u8 = 2;

    /// The key file is created once with owner-only permissions.
    pub fn key_file(data_dir: &Path) -> Result<Protector> {
        let path = data_dir.join("secret.key");
        let existing = std::fs::read(&path).ok().filter(|bytes| bytes.len() == 32);
        if let Some(bytes) = existing {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(Protector::Key(key));
        }
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(&key)
                    .map_err(|e| Error::Io(e))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Written by a start that raced us: use that key.
                let bytes = std::fs::read(&path).map_err(Error::Io)?;
                if bytes.len() != 32 {
                    return Err(Error::Storage(format!(
                        "{} is not a secret key file",
                        path.display()
                    )));
                }
                key.copy_from_slice(&bytes);
            }
            Err(error) => return Err(Error::Io(error)),
        }
        Ok(Protector::Key(key))
    }

    pub fn seal(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new_from_slice(key)
            .map_err(|_| Error::Internal("secret key has the wrong length".into()))?;
        let mut nonce = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let sealed = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad: &[VERSION],
                },
            )
            .map_err(|_| Error::Storage("cannot seal a secret".into()))?;
        let mut out = Vec::with_capacity(1 + nonce.len() + sealed.len());
        out.push(VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    pub fn open(key: &[u8; 32], sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 1 + 24 || sealed[0] != VERSION {
            return Err(Error::Storage(
                "a stored secret was sealed by another installation".into(),
            ));
        }
        let cipher = XChaCha20Poly1305::new_from_slice(key)
            .map_err(|_| Error::Internal("secret key has the wrong length".into()))?;
        cipher
            .decrypt(
                XNonce::from_slice(&sealed[1..25]),
                Payload {
                    msg: &sealed[25..],
                    aad: &[VERSION],
                },
            )
            .map_err(|_| Error::Storage("a stored secret cannot be opened".into()))
    }
}

#[cfg(windows)]
mod dpapi {
    use super::Protector;
    use cadence_core::{Error, Result};
    use std::path::Path;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE,
        CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    /// Everything the Windows DPAPI code needs is in `windows::Win32`; the raw
    /// pointers are the API's blob type.
    pub fn machine() -> Result<Protector> {
        Ok(Protector::Dpapi)
    }

    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr() as *mut u8,
        }
    }

    pub fn seal(plain: &[u8]) -> Result<Vec<u8>> {
        let input = blob(plain);
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points at `plain` for the duration of the call; `output` is
        // filled by the API and freed below.
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE,
                Some(&mut output),
            )
        }
        .map_err(|e| Error::Storage(format!("DPAPI: {e}")))?;
        // SAFETY: the blob was allocated by DPAPI and has `cbData` readable bytes.
        let sealed = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        // SAFETY: DPAPI memory is released with LocalFree.
        unsafe {
            let _ = LocalFree(Some(output.pbData as _));
        }
        Ok(sealed)
    }

    pub fn open(sealed: &[u8]) -> Result<Vec<u8>> {
        let input = blob(sealed);
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `seal`.
        unsafe {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, Some(&mut output))
        }
        .map_err(|e| Error::Storage(format!("DPAPI: {e}")))?;
        // SAFETY: as in `seal`.
        let plain = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        // SAFETY: as in `seal`.
        unsafe {
            let _ = LocalFree(Some(output.pbData as _));
        }
        Ok(plain)
    }
}

/// Reads and writes the secrets table with sealed values.
pub struct SecretStore {
    storage: Arc<Storage>,
    protector: Protector,
}

impl SecretStore {
    pub fn new(storage: Arc<Storage>, data_dir: &Path) -> Result<Self> {
        #[cfg(windows)]
        let protector = dpapi::machine()?;
        #[cfg(not(windows))]
        let protector = sealed::key_file(data_dir)?;
        Ok(Self { storage, protector })
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        match &self.protector {
            #[cfg(windows)]
            Protector::Dpapi => dpapi::seal(plain),
            #[cfg(not(windows))]
            Protector::Key(key) => sealed::seal(key, plain),
        }
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        match &self.protector {
            #[cfg(windows)]
            Protector::Dpapi => dpapi::open(sealed),
            #[cfg(not(windows))]
            Protector::Key(key) => sealed::open(key, sealed),
        }
    }

    /// `settings` with the secret fields filled in from the secrets table.
    pub async fn resolve(&self, settings: &Settings) -> Result<Settings> {
        let mut settings = settings.clone();
        for key in SECRET_KEYS {
            let Some(stored) = self.storage.secret_get(key).await? else {
                continue;
            };
            let plain = self.open(&stored)?;
            if let Some(field) = secret_mut(&mut settings, key) {
                *field = String::from_utf8_lossy(&plain).into_owned();
            }
        }
        Ok(settings)
    }

    /// Store the secret fields of `settings` and return a copy with them blanked, which
    /// is the copy that belongs in the plain settings rows.
    pub async fn store(&self, settings: &Settings) -> Result<Settings> {
        let mut plain = settings.clone();
        for key in SECRET_KEYS {
            let Some(field) = secret_mut(&mut plain, key) else {
                continue;
            };
            let secret = std::mem::take(field);
            if secret.is_empty() {
                self.storage.secret_delete(key).await?;
            } else {
                self.storage
                    .secret_set(key, &self.seal(secret.as_bytes())?)
                    .await?;
            }
        }
        Ok(plain)
    }

    /// Apply a dashboard patch: a masked secret keeps the stored value, any other string
    /// replaces it.
    pub async fn patch(&self, current: &Settings, mut patch: Value) -> Result<Settings> {
        for key in SECRET_KEYS {
            if let Some(value) = at_mut(&mut patch, key) {
                if value.as_str() == Some(MASK) {
                    *value = Value::String(secret_ref(current, key).unwrap_or_default().to_string());
                }
            }
        }
        let mut settings = current.clone();
        settings.merge_json(patch)?;
        settings.normalise();
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked_and_a_mask_keeps_the_value() {
        let mut settings = Settings::default();
        settings.teamspeak.password = "hunter2".into();
        settings.proxy.password = String::new();
        let value = masked(&settings).unwrap();
        assert_eq!(value["teamspeak"]["password"], MASK);
        assert_eq!(value["proxy"]["password"], "");
    }
}
