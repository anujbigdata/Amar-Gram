use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Telegram developer credentials. Users can obtain them from
/// <https://my.telegram.org>.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApiConfig {
    #[serde(default)]
    pub api_id: i32,
    #[serde(default)]
    pub api_hash: String,
}

impl ApiConfig {
    pub fn is_complete(&self) -> bool {
        let hash = self.api_hash.trim();
        self.api_id > 0 && (16..=128).contains(&hash.len())
    }
}

/// All on-disk locations owned by the app.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub dir: PathBuf,
    pub config: PathBuf,
    pub session: PathBuf,
    pub queue: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        // Tests and packaging smoke runs can redirect all persisted state to an
        // isolated absolute directory without touching the live profile.
        let override_dir = std::env::var_os("AMARGRAM_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());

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
                        .filter(|path| path.is_absolute())
                })
                .or_else(|| {
                    std::env::var_os("LOCALAPPDATA")
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                })
                .unwrap_or_else(std::env::temp_dir);
            base.join("AmarGram")
        });
        let _ = fs::create_dir_all(&dir);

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
            dir,
        }
    }

    pub fn load_config(&self) -> ApiConfig {
        let mut config: ApiConfig = read_json(&self.config).unwrap_or_default();
        // Telegram API hashes are short. Clearing an absurd stored value avoids
        // keeping attacker-sized input in memory for the life of the process.
        if config.api_hash.len() > 128 {
            config.api_hash.clear();
        }
        if config.api_id < 0 {
            config.api_id = 0;
        }
        config
    }

    pub fn save_config(&self, config: &ApiConfig) -> std::io::Result<()> {
        // BUG-FIX: Validate config before saving. Reject empty/whitespace-only
        // api_hash and negative api_id to prevent persisting corrupt credentials.
        if config.api_id <= 0 || config.api_hash.trim().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid API credentials",
            ));
        }
        write_json_atomic(&self.config, config)
    }
}

// BUG-FIX: Reduced from 64 MiB to 8 MiB. A config/queue/session file should
// never approach 64 MiB; accepting that much lets a crafted file waste memory
// (DoS via decompression-bomb-style attack on JSON parsing).
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return None;
    }
    let (plain, was_encrypted) = crate::crypto::unprotect_bytes(&bytes).ok()?;
    let parsed: T = serde_json::from_slice(&plain).ok()?;
    if !was_encrypted {
        // Migrate legacy plaintext JSON files to encrypted storage in place.
        let _ = write_bytes_atomic(path, &plain);
    }
    Some(parsed)
}

/// Writes JSON through a temporary file so a crash cannot truncate the original.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state file is too large",
        ));
    }
    write_bytes_atomic(path, &bytes)
}

/// Atomic encrypted write used for config, queue and session data. The fixed temp
/// name is shared with sign-out cleanup, but the file is created with CREATE_NEW
/// after removing any stale entry, so a planted symlink or hard link is not followed.
/// If the rename fails the original file is left untouched.
pub(crate) fn write_bytes_atomic(path: &Path, plaintext: &[u8]) -> std::io::Result<()> {
    let bytes = crate::crypto::protect_bytes(plaintext)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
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
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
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
}
