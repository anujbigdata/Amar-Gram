use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::path_safety;

/// Telegram developer credentials. Users can obtain them from
/// <https://my.telegram.org>.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ApiConfig {
    #[serde(default)]
    pub api_id: i32,
    #[serde(default)]
    pub api_hash: String,
}

impl fmt::Debug for ApiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiConfig")
            .field("api_id", &self.api_id)
            .field(
                "api_hash",
                &if self.api_hash.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .finish()
    }
}

impl Drop for ApiConfig {
    fn drop(&mut self) {
        crate::crypto::scrub_string(&mut self.api_hash);
    }
}

impl ApiConfig {
    pub fn is_complete(&self) -> bool {
        let hash = self.api_hash.trim();
        self.api_id > 0
            && (16..=128).contains(&hash.len())
            && hash.chars().all(|ch| ch.is_ascii_hexdigit())
    }
}

/// Advisory single-instance lock file held for the lifetime of the GUI process.
#[derive(Debug)]
pub struct InstanceLock {
    _file: fs::File,
}

/// Persisted Windows DWM glass backdrop preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PersistedBackdrop {
    #[default]
    AppGlass,
    /// Legacy values (`"Acrylic"`, `"Mica"`, `"TabbedMica"`, `"None"`) normalize to `AppGlass`.
    #[serde(other)]
    Legacy,
}

/// Persisted non-sensitive UI preferences restored on startup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    pub dark: bool,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub inspector_open: bool,
    pub show_joined: bool,
    #[serde(default)]
    pub backdrop: PersistedBackdrop,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            dark: true,
            sidebar_open: true,
            sidebar_width: 322.0,
            inspector_open: true,
            show_joined: true,
            backdrop: PersistedBackdrop::default(),
        }
    }
}

/// All on-disk locations owned by the app.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub dir: PathBuf,
    pub config: PathBuf,
    pub session: PathBuf,
    pub queue: PathBuf,
    pub downloads: PathBuf,
    pub ui_prefs: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        // Tests and packaging smoke runs can redirect all persisted state to an
        // isolated local directory without touching the live profile.
        let override_dir = std::env::var_os("AMARGRAM_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| {
                path_safety::is_safe_local_path(path)
                    && path_safety::ensure_no_reparse_ancestors(path).is_ok()
            });

        // Never fall back to the current working directory. If the known-folder
        // lookup fails, writing config/session data into a repository or download
        // folder could leak API credentials and the Telegram auth key to Git.
        let dir = override_dir.unwrap_or_else(|| {
            let base = directories::BaseDirs::new()
                .map(|dirs| dirs.config_dir().to_path_buf())
                .or_else(|| {
                    std::env::var_os("APPDATA")
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                        .filter(|path| path_safety::is_safe_local_path(path))
                })
                .or_else(|| {
                    std::env::var_os("LOCALAPPDATA")
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                        .filter(|path| path_safety::is_safe_local_path(path))
                })
                .unwrap_or_else(std::env::temp_dir);
            base.join("AmarGram")
        });

        if path_safety::ensure_no_reparse_ancestors(&dir).is_ok() {
            if let Err(err) = fs::create_dir_all(&dir) {
                tracing::error!(path = %dir.display(), %err, "could not create profile directory");
            }
        } else {
            tracing::error!(path = %dir.display(), "profile directory path contains an unsafe reparse point");
        }

        // BUG-FIX: Restrict data directory permissions so other users on a
        // shared machine cannot read session keys or API credentials.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }

        Self {
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: dir.join("queue.json"),
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
            dir,
        }
    }

    /// Acquires an exclusive process lock inside the state directory so two
    /// instances cannot concurrently overwrite `session.json` or collide on
    /// MTProto update state. Returns `Ok(None)` when another instance holds it.
    pub fn try_lock_instance(&self) -> std::io::Result<Option<InstanceLock>> {
        path_safety::ensure_no_reparse_ancestors(&self.dir)?;
        fs::create_dir_all(&self.dir)?;
        let lock_path = self.dir.join("amar-gram.lock");
        if let Ok(meta) = fs::symlink_metadata(&lock_path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "lock file cannot be a symbolic link",
            ));
        }
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(InstanceLock { _file: file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(err)) => Err(err),
        }
    }

    /// True if any persisted state file already uses DPAPI encryption.
    pub(crate) fn has_encrypted_state(&self) -> bool {
        is_encrypted_file(&self.config)
            || is_encrypted_file(&self.session)
            || is_encrypted_file(&self.queue)
            || is_encrypted_file(&self.downloads)
    }

    /// True if `config.json`, `queue.json`, or `downloads.json` already uses DPAPI encryption.
    pub(crate) fn has_encrypted_state_excluding_session(&self) -> bool {
        is_encrypted_file(&self.config)
            || is_encrypted_file(&self.queue)
            || is_encrypted_file(&self.downloads)
    }

    pub fn load_config(&self) -> ApiConfig {
        self.load_config_checked().0
    }

    pub(crate) fn load_config_checked(&self) -> (ApiConfig, bool) {
        let allow_plaintext = !(is_encrypted_file(&self.session) || is_encrypted_file(&self.queue));
        match read_json_checked::<ApiConfig>(&self.config, allow_plaintext) {
            JsonReadOutcome::Ok(mut config) => {
                config.api_hash = config.api_hash.trim().to_string();
                if !config.is_complete() {
                    crate::crypto::scrub_string(&mut config.api_hash);
                    if config.api_id < 0 {
                        config.api_id = 0;
                    }
                }
                (config, false)
            }
            JsonReadOutcome::Missing => (ApiConfig::default(), false),
            JsonReadOutcome::Corrupt => (ApiConfig::default(), true),
        }
    }

    pub fn save_config(&self, config: &ApiConfig) -> std::io::Result<()> {
        // BUG-FIX: Validate config before saving. Reject empty/whitespace-only,
        // non-hex api_hash and non-positive api_id to prevent persisting corrupt credentials.
        let normalized = ApiConfig {
            api_id: config.api_id,
            api_hash: config.api_hash.trim().to_string(),
        };
        if !normalized.is_complete() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid API credentials",
            ));
        }
        write_json_atomic(&self.config, &normalized)
    }
}

// BUG-FIX: Reduced from 64 MiB to 8 MiB. A config/queue/session file should
// never approach 64 MiB; accepting that much lets a crafted file waste memory
// (DoS via decompression-bomb-style attack on JSON parsing).
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) enum JsonReadOutcome<T> {
    Ok(T),
    Missing,
    Corrupt,
}

pub(crate) fn is_encrypted_file(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; crate::crypto::ENCRYPTED_MAGIC.len()];
    file.read_exact(&mut magic).is_ok() && &magic == crate::crypto::ENCRYPTED_MAGIC
}

pub(crate) fn read_json_checked<T: for<'de> Deserialize<'de>>(
    path: &Path,
    allow_plaintext: bool,
) -> JsonReadOutcome<T> {
    if let Some(parent) = path.parent()
        && path_safety::ensure_no_reparse_ancestors(parent).is_err()
    {
        return JsonReadOutcome::Corrupt;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => return JsonReadOutcome::Corrupt,
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return JsonReadOutcome::Missing;
        }
        Err(_) => return JsonReadOutcome::Corrupt,
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return JsonReadOutcome::Missing;
        }
        Err(_) => return JsonReadOutcome::Corrupt,
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return JsonReadOutcome::Corrupt;
    }
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return JsonReadOutcome::Corrupt;
    }
    let Ok((mut plain, was_encrypted)) = crate::crypto::unprotect_bytes(&bytes) else {
        return JsonReadOutcome::Corrupt;
    };
    if !was_encrypted && !allow_plaintext {
        crate::crypto::scrub_bytes(&mut plain);
        return JsonReadOutcome::Corrupt;
    }
    let parsed = match serde_json::from_slice::<T>(&plain) {
        Ok(parsed) => parsed,
        Err(_) => {
            crate::crypto::scrub_bytes(&mut plain);
            return JsonReadOutcome::Corrupt;
        }
    };
    if !was_encrypted {
        // Migrate legacy plaintext JSON files to encrypted storage in place.
        let _ = write_bytes_atomic(path, &plain);
    }
    crate::crypto::scrub_bytes(&mut plain);
    JsonReadOutcome::Ok(parsed)
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    match read_json_checked(path, true) {
        JsonReadOutcome::Ok(value) => Some(value),
        JsonReadOutcome::Missing | JsonReadOutcome::Corrupt => None,
    }
}

/// Writes JSON through a temporary file so a crash cannot truncate the original.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        crate::crypto::scrub_bytes(&mut bytes);
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state file is too large",
        ));
    }
    let res = write_bytes_atomic(path, &bytes);
    crate::crypto::scrub_bytes(&mut bytes);
    res
}

/// Atomic encrypted write used for config, queue and session data. Uses a unique
/// per-write temporary filename opened with `create_new(true)` so concurrent
/// writers cannot clobber each other or follow a planted symlink/hard link.
/// If the rename fails the original file is left untouched.
pub(crate) fn write_bytes_atomic(path: &Path, plaintext: &[u8]) -> std::io::Result<()> {
    let bytes = crate::crypto::protect_bytes(plaintext)?;
    if let Some(parent) = path.parent() {
        path_safety::ensure_no_reparse_ancestors(parent)?;
        fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state.json");
    let temporary = path.with_file_name(format!("{stem}.{pid}.{seq}.tmp"));

    let result: std::io::Result<()> = (|| {
        {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }

        // Briefly retry transient PermissionDenied during rename (for example,
        // antivirus or search indexer inspecting a newly created file on Windows).
        let mut attempts = 0u8;
        loop {
            match fs::rename(&temporary, path) {
                Ok(()) => break,
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempts < 4 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Removes a state file plus any `.tmp`, `.corrupt`, or per-process `.tmp`
/// siblings in the same directory.
pub(crate) fn cleanup_state_files(path: &Path) -> Option<String> {
    let mut cleanup_error = None;
    let mut targets = vec![
        path.to_path_buf(),
        path.with_extension("json.tmp"),
        path.with_extension("json.corrupt"),
    ];
    if let (Some(parent), Some(file_name)) =
        (path.parent(), path.file_name().and_then(|n| n.to_str()))
        && let Ok(entries) = fs::read_dir(parent)
    {
        let prefix = format!("{file_name}.");
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with(&prefix) && name_str.ends_with(".tmp") {
                targets.push(entry.path());
            }
        }
    }
    for target in targets {
        if let Err(error) = fs::remove_file(&target)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            cleanup_error = Some(format!("Could not remove {}: {error}", target.display()));
        }
    }
    cleanup_error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_read_json_encrypts_at_rest_and_migrates_legacy() {
        let path = std::env::temp_dir().join(format!(
            "amar-gram-config-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg = ApiConfig {
            api_id: 987654,
            api_hash: "0123456789abcdef0123456789abcdef".into(),
        };
        write_json_atomic(&path, &cfg).unwrap();
        #[cfg(windows)]
        {
            let raw = fs::read(&path).unwrap();
            assert!(raw.starts_with(crate::crypto::ENCRYPTED_MAGIC));
            assert!(!raw.windows(16).any(|w| w == b"0123456789abcdef"));
        }
        let loaded: ApiConfig = read_json(&path).unwrap();
        assert_eq!(loaded.api_id, cfg.api_id);
        assert_eq!(loaded.api_hash, cfg.api_hash);

        // Simulate legacy plaintext JSON and verify automatic migration on read.
        let legacy_json = serde_json::to_vec(&cfg).unwrap();
        fs::write(&path, &legacy_json).unwrap();
        let migrated: ApiConfig = read_json(&path).unwrap();
        assert_eq!(migrated.api_hash, cfg.api_hash);
        #[cfg(windows)]
        {
            let after = fs::read(&path).unwrap();
            assert!(after.starts_with(crate::crypto::ENCRYPTED_MAGIC));
        }

        let _ = fs::remove_file(path);
    }

    #[test]
    fn plaintext_downgrade_is_rejected_when_disallowed() {
        let path = std::env::temp_dir().join(format!(
            "amar-gram-downgrade-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg = ApiConfig {
            api_id: 987654,
            api_hash: "0123456789abcdef0123456789abcdef".into(),
        };
        fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert!(matches!(
            read_json_checked::<ApiConfig>(&path, false),
            JsonReadOutcome::Corrupt
        ));
        assert!(matches!(
            read_json_checked::<ApiConfig>(&path, true),
            JsonReadOutcome::Ok(_)
        ));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn api_config_debug_redacts_secret_and_validates_hex() {
        let bad = ApiConfig {
            api_id: 123,
            api_hash: "not-hex-zzzzzzzzzzzzzzzzzzzzzzzz".into(),
        };
        assert!(!bad.is_complete());
        let formatted = format!("{bad:?}");
        assert!(!formatted.contains("not-hex"));
        assert!(formatted.contains("<redacted>"));
    }

    #[test]
    fn ui_prefs_legacy_json_deserializes_with_default_backdrop() {
        let legacy = r#"{"dark":false,"sidebar_open":true,"sidebar_width":340.0,"inspector_open":false,"show_joined":true}"#;
        let parsed: UiPrefs = serde_json::from_str(legacy).unwrap();
        assert!(!parsed.dark);
        assert!(parsed.sidebar_open);
        assert_eq!(parsed.sidebar_width, 340.0);
        assert!(!parsed.inspector_open);
        assert!(parsed.show_joined);
        assert_eq!(parsed.backdrop, PersistedBackdrop::AppGlass);

        let old_acrylic = r#"{"dark":true,"sidebar_open":true,"sidebar_width":322.0,"inspector_open":true,"show_joined":true,"backdrop":"Acrylic"}"#;
        let parsed_old: UiPrefs = serde_json::from_str(old_acrylic).unwrap();
        assert_eq!(parsed_old.backdrop, PersistedBackdrop::Legacy);
    }

    #[test]
    fn instance_lock_prevents_concurrent_owners() {
        let dir = std::env::temp_dir().join(format!(
            "amar-gram-lock-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = AppPaths {
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: dir.join("queue.json"),
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
            dir: dir.clone(),
        };
        let first = paths.try_lock_instance().unwrap();
        assert!(first.is_some());
        let second = paths.try_lock_instance().unwrap();
        assert!(second.is_none());
        drop(first);
        let third = paths.try_lock_instance().unwrap();
        assert!(third.is_some());
        drop(third);
        let _ = fs::remove_dir_all(&dir);
    }
}
