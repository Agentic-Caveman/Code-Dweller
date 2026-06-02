#[cfg(not(windows))]
use keyring::Entry;
#[cfg(windows)]
use keyring_core::Entry;
#[cfg(windows)]
use std::collections::HashMap;
use std::{
    sync::{mpsc, OnceLock},
    thread,
    time::Duration,
};
#[cfg(windows)]
use windows_native_keyring_store::Store as WindowsKeyringStore;

const KEYRING_SERVICE: &str = "CodeDweller";
const MAX_ATTEMPTS: usize = 10;
const NO_ENTRY_READ_ATTEMPTS: usize = 6;

pub(crate) fn validate_target(target: &str) -> Result<(), String> {
    if !target.starts_with("CodeDweller_") {
        return Err("keyring target must use CodeDweller_* namespace".to_string());
    }
    if target
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        Ok(())
    } else {
        Err("keyring target contains unsupported characters".to_string())
    }
}

pub(crate) fn get(target: &str) -> Result<Option<String>, String> {
    validate_target(target)?;
    let target = target.to_string();
    run_worker(move || {
        let entry = explicit_entry(&target)?;
        read_entry(&entry)
    })
}

pub(crate) fn set(target: &str, value: &str) -> Result<(), String> {
    validate_target(target)?;
    let target = target.to_string();
    let value = value.to_string();
    run_worker(move || {
        let entry = explicit_entry(&target)?;
        write_entry(&entry, &value)
    })
}

pub(crate) fn delete(target: &str) -> Result<(), String> {
    validate_target(target)?;
    let target = target.to_string();
    run_worker(move || {
        let entry = explicit_entry(&target)?;
        delete_entry(&entry)
    })
}

pub(crate) fn round_trip(target: &str, value: &str) -> Result<bool, String> {
    validate_target(target)?;
    let target = target.to_string();
    let value = value.to_string();
    run_worker(move || {
        let entry = explicit_entry(&target)?;
        write_entry(&entry, &value)?;
        let stored = read_entry(&entry)?;
        delete_entry(&entry)?;
        Ok(stored.as_deref() == Some(value.as_str()))
    })
}

#[cfg(windows)]
fn explicit_entry(target: &str) -> Result<Entry, String> {
    install_windows_store_once()?;
    let modifiers = HashMap::from([("target", target), ("persistence", "local")]);
    Entry::new_with_modifiers(KEYRING_SERVICE, target, &modifiers)
        .map_err(|error| error.to_string())
}

#[cfg(windows)]
fn install_windows_store_once() -> Result<(), String> {
    static WINDOWS_STORE_READY: OnceLock<Result<(), String>> = OnceLock::new();
    match WINDOWS_STORE_READY.get_or_init(|| {
        let store = WindowsKeyringStore::new().map_err(|error| error.to_string())?;
        keyring_core::set_default_store(store);
        Ok(())
    }) {
        Ok(()) => Ok(()),
        Err(error) => Err(error.clone()),
    }
}

#[cfg(not(windows))]
fn explicit_entry(target: &str) -> Result<Entry, String> {
    Entry::new_with_target(target, KEYRING_SERVICE, target).map_err(|error| error.to_string())
}

#[cfg(windows)]
fn read_entry(entry: &Entry) -> Result<Option<String>, String> {
    for attempt in 0..MAX_ATTEMPTS {
        match entry.get_secret() {
            Ok(bytes) => return decode_windows_password(&bytes).map(Some),
            Err(error)
                if keyring_error_is_no_entry(&error) && attempt + 1 < NO_ENTRY_READ_ATTEMPTS =>
            {
                sleep_before_retry(attempt)
            }
            Err(error) if keyring_error_is_no_entry(&error) => return Ok(None),
            Err(error) if keyring_error_is_transient(&error) && attempt + 1 < MAX_ATTEMPTS => {
                sleep_before_retry(attempt)
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
fn read_entry(entry: &Entry) -> Result<Option<String>, String> {
    for attempt in 0..MAX_ATTEMPTS {
        match entry.get_password() {
            Ok(value) => return Ok(Some(value)),
            Err(error)
                if keyring_error_is_no_entry(&error) && attempt + 1 < NO_ENTRY_READ_ATTEMPTS =>
            {
                sleep_before_retry(attempt)
            }
            Err(error) if keyring_error_is_no_entry(&error) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn write_entry(entry: &Entry, value: &str) -> Result<(), String> {
    let secret = encode_windows_password(value);
    for attempt in 0..MAX_ATTEMPTS {
        match entry.set_secret(&secret) {
            Ok(()) => {
                settle_after_write();
                return Ok(());
            }
            Err(error) if keyring_error_is_transient(&error) && attempt + 1 < MAX_ATTEMPTS => {
                sleep_before_retry(attempt)
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_entry(entry: &Entry, value: &str) -> Result<(), String> {
    entry.set_password(value).map_err(|error| error.to_string())
}

#[cfg(windows)]
fn delete_entry(entry: &Entry) -> Result<(), String> {
    for attempt in 0..MAX_ATTEMPTS {
        match entry.delete_credential() {
            Ok(()) => {
                settle_after_write();
                return Ok(());
            }
            Err(error) if keyring_error_is_no_entry(&error) => return Ok(()),
            Err(error) if keyring_error_is_transient(&error) && attempt + 1 < MAX_ATTEMPTS => {
                sleep_before_retry(attempt)
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn delete_entry(entry: &Entry) -> Result<(), String> {
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(error) if keyring_error_is_no_entry(&error) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(windows)]
fn keyring_error_is_no_entry(error: &keyring_core::Error) -> bool {
    matches!(error, keyring_core::Error::NoEntry)
}

#[cfg(not(windows))]
fn keyring_error_is_no_entry(error: &keyring::Error) -> bool {
    matches!(error, keyring::Error::NoEntry)
}

#[cfg(windows)]
fn keyring_error_is_transient(error: &keyring_core::Error) -> bool {
    let message = error.to_string();
    message.contains("Windows error code 8") || message.contains("ERROR_NOT_ENOUGH_MEMORY")
}

fn sleep_before_retry(attempt: usize) {
    let delay = (75 * (attempt as u64 + 1)).min(750);
    thread::sleep(Duration::from_millis(delay));
}

#[cfg(windows)]
fn settle_after_write() {
    thread::sleep(Duration::from_millis(100));
}

#[cfg(windows)]
fn encode_windows_password(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(value.encode_utf16().count() * 2);
    for unit in value.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(windows)]
fn decode_windows_password(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() % 2 != 0 {
        return Err("decode keyring secret: odd UTF-16 byte length".to_string());
    }
    let units = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect::<Vec<_>>();
    String::from_utf16(&units).map_err(|error| format!("decode keyring secret: {error}"))
}

fn run_worker<T, F>(action: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (reply_tx, reply_rx) = mpsc::channel();
    let job = Box::new(move || {
        let _ = reply_tx.send(action());
    });
    worker_sender()
        .send(job)
        .map_err(|_| "keyring worker unavailable".to_string())?;
    reply_rx
        .recv()
        .map_err(|_| "keyring worker dropped result".to_string())?
}

type KeyringJob = Box<dyn FnOnce() + Send + 'static>;

fn worker_sender() -> &'static mpsc::Sender<KeyringJob> {
    static KEYRING_WORKER: OnceLock<mpsc::Sender<KeyringJob>> = OnceLock::new();
    KEYRING_WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<KeyringJob>();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                job();
            }
        });
        tx
    })
}
