//! A pure-Rust, file-backed Telegram session.
//!
//! `grammers-session` ships a SQLite storage, but libSQL compiles a C SQLite
//! amalgamation. To keep the "single `cargo build` with no native toolchain"
//! promise, this module stores the same `SessionData` as JSON instead. Writes are
//! throttled and atomic, so dialog pagination does not hammer the disk.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session, SessionData};
use serde::{Deserialize, Serialize};

const SAVE_INTERVAL: Duration = Duration::from_millis(750);
// BUG-FIX: Reduced from 64 MiB to 8 MiB. A session file containing auth keys
// and peer cache should never approach 64 MiB. Accepting oversized files wastes
// memory and could be used as a local DoS vector.
const MAX_SESSION_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum FileSessionError {
    Io(std::io::Error),
    Json(serde_json::Error),
    Poisoned,
}

impl fmt::Display for FileSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "session I/O error: {error}"),
            Self::Json(error) => write!(f, "session encoding error: {error}"),
            Self::Poisoned => write!(f, "session lock poisoned"),
        }
    }
}

impl std::error::Error for FileSessionError {}

impl From<std::io::Error> for FileSessionError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for FileSessionError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Serializable mirror of `SessionData` (which itself does not implement serde).
#[derive(Serialize, Deserialize)]
struct PersistedSession {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peer_infos: Vec<PeerInfo>,
    updates_state: UpdatesState,
}

pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
    last_save: Mutex<Instant>,
    /// Serializes writes so concurrent callers cannot clobber the shared temp file.
    save_lock: Mutex<()>,
    dirty: AtomicBool,
    enabled: AtomicBool,
}

impl FileSession {
    /// Opens the session at `path`, or starts a fresh one when it is missing or unreadable.
    ///
    /// A corrupt session is renamed to `session.json.corrupt` rather than silently
    /// overwritten, so the user can inspect it.
    #[cfg(test)]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, FileSessionError> {
        Self::open_with_policy(path, true)
    }

    pub fn open_with_policy(
        path: impl AsRef<Path>,
        allow_plaintext: bool,
    ) -> Result<Self, FileSessionError> {
        let path = path.as_ref().to_path_buf();
        let mut data = SessionData::default();

        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(FileSessionError::Io(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "session file cannot be a symbolic link",
                    )));
                }
                let file = std::fs::File::open(&path)?;
                let mut bytes = Vec::new();
                file.take(MAX_SESSION_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_SESSION_BYTES {
                    quarantine_corrupt_session(&path, &bytes);
                } else {
                    match crate::crypto::unprotect_bytes(&bytes)
                        .map_err(FileSessionError::from)
                        .and_then(|(mut plain, was_encrypted)| {
                            if !was_encrypted && !allow_plaintext {
                                crate::crypto::scrub_bytes(&mut plain);
                                return Err(FileSessionError::Io(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "refusing unencrypted session file while encrypted state exists",
                                )));
                            }
                            let saved = match serde_json::from_slice::<PersistedSession>(&plain) {
                                Ok(saved) => saved,
                                Err(err) => {
                                    crate::crypto::scrub_bytes(&mut plain);
                                    return Err(FileSessionError::from(err));
                                }
                            };
                            Ok((saved, plain, was_encrypted))
                        }) {
                        Ok((saved, mut plain, was_encrypted)) => {
                            data.home_dc = saved.home_dc;
                            for option in saved.dc_options {
                                data.dc_options.insert(option.id, option);
                            }
                            for peer in saved.peer_infos {
                                data.peer_infos.insert(peer.id(), peer);
                            }
                            data.updates_state = saved.updates_state;
                            if !was_encrypted {
                                // Transparently migrate legacy plaintext session to DPAPI-encrypted storage.
                                let _ = crate::config::write_bytes_atomic(&path, &plain);
                            }
                            crate::crypto::scrub_bytes(&mut plain);
                        }
                        Err(err) if is_corruption_error(&err) => {
                            quarantine_corrupt_session(&path, &bytes);
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(FileSessionError::Io(err)),
        }

        Ok(Self {
            path,
            data: Mutex::new(data),
            last_save: Mutex::new(
                Instant::now()
                    .checked_sub(SAVE_INTERVAL)
                    .unwrap_or_else(Instant::now),
            ),
            save_lock: Mutex::new(()),
            dirty: AtomicBool::new(false),
            enabled: AtomicBool::new(true),
        })
    }

    /// Permanently stops this session from writing to disk. Sign-out calls
    /// this before deleting the file so a background save cannot recreate it.
    pub fn disable(&self) -> Result<(), FileSessionError> {
        let _save = self
            .save_lock
            .lock()
            .map_err(|_| FileSessionError::Poisoned)?;
        self.enabled.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Flushes the current state to disk, regardless of throttling.
    pub fn force_save(&self) -> Result<(), FileSessionError> {
        let _save = self
            .save_lock
            .lock()
            .map_err(|_| FileSessionError::Poisoned)?;
        if !self.enabled.load(Ordering::SeqCst) {
            return Ok(());
        }
        let persisted = {
            let data = self.data.lock().map_err(|_| FileSessionError::Poisoned)?;
            PersistedSession {
                home_dc: data.home_dc,
                dc_options: data.dc_options.values().cloned().collect(),
                peer_infos: data.peer_infos.values().cloned().collect(),
                updates_state: data.updates_state.clone(),
            }
        };
        let bytes = serde_json::to_vec(&persisted)?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            return Err(FileSessionError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "session file is too large",
            )));
        }
        crate::config::write_bytes_atomic(&self.path, &bytes)?;
        *self
            .last_save
            .lock()
            .map_err(|_| FileSessionError::Poisoned)? = Instant::now();
        self.dirty.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Persists at most once per `SAVE_INTERVAL`; misses are picked up by the
    /// engine's next explicit `force_save`.
    fn save_throttled(&self) -> Result<(), FileSessionError> {
        let now = Instant::now();
        let due = {
            let last = self
                .last_save
                .lock()
                .map_err(|_| FileSessionError::Poisoned)?;
            now.duration_since(*last) >= SAVE_INTERVAL
        };
        if due {
            self.force_save()
        } else {
            self.dirty.store(true, Ordering::Relaxed);
            Ok(())
        }
    }

    fn with_data<T>(&self, f: impl FnOnce(&mut SessionData) -> T) -> Result<T, FileSessionError> {
        let mut data = self.data.lock().map_err(|_| FileSessionError::Poisoned)?;
        Ok(f(&mut data))
    }
}

fn is_corruption_error(err: &FileSessionError) -> bool {
    match err {
        FileSessionError::Json(_) => true,
        FileSessionError::Io(io_err) => matches!(
            io_err.kind(),
            std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof
        ),
        FileSessionError::Poisoned => false,
    }
}

/// Quarantines corrupt encrypted sessions as `session.json.corrupt`. If a
/// corrupt file was unencrypted legacy bytes, protect it via DPAPI first (or
/// remove it) so partial auth keys are never stranded in plaintext on disk.
fn quarantine_corrupt_session(path: &Path, raw: &[u8]) {
    let corrupt_path = path.with_extension("json.corrupt");
    if let Ok(meta) = std::fs::symlink_metadata(&corrupt_path)
        && meta.file_type().is_symlink()
    {
        let _ = std::fs::remove_file(path);
        return;
    }
    if raw.starts_with(crate::crypto::ENCRYPTED_MAGIC) {
        let _ = std::fs::rename(path, &corrupt_path);
    } else {
        if !raw.is_empty() {
            let _ = crate::config::write_bytes_atomic(&corrupt_path, raw);
        }
        let _ = std::fs::remove_file(path);
    }
}

impl Session for FileSession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        self.with_data(|data| data.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.with_data(|data| data.home_dc = dc_id)?;
            self.force_save()
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        self.with_data(|data| data.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let option = dc_option.clone();
        Box::pin(async move {
            self.with_data(|data| {
                data.dc_options.insert(option.id, option);
            })?;
            // Datacenter changes include freshly generated auth keys: persist eagerly.
            self.force_save()
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move { self.with_data(|data| data.peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.with_data(|data| {
                data.peer_infos
                    .entry(peer.id())
                    .or_insert_with(|| peer.clone())
                    .extend_info(&peer);
            })?;
            self.save_throttled()
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move { self.with_data(|data| data.updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.with_data(|data| match update {
                UpdateState::All(updates_state) => data.updates_state = updates_state,
                UpdateState::Primary { pts, date, seq } => {
                    data.updates_state.pts = pts;
                    data.updates_state.date = date;
                    data.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => data.updates_state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    data.updates_state
                        .channels
                        .retain(|channel| channel.id != id);
                    data.updates_state
                        .channels
                        .push(grammers_session::types::ChannelState { id, pts });
                }
            })?;
            self.save_throttled()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_home_dc_and_peers() {
        let path = std::env::temp_dir().join(format!(
            "amar-gram-session-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            {
                let session = FileSession::open(&path).unwrap();
                session.set_home_dc_id(4).await.unwrap();
                session.force_save().unwrap();
            }
            let reopened = FileSession::open(&path).unwrap();
            assert_eq!(reopened.home_dc_id().unwrap(), 4);
        });
        #[cfg(windows)]
        {
            let on_disk = std::fs::read(&path).unwrap();
            assert!(on_disk.starts_with(crate::crypto::ENCRYPTED_MAGIC));
            assert!(!on_disk.windows(7).any(|w| w == b"home_dc"));
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn disabled_session_does_not_recreate_the_file() {
        let path = std::env::temp_dir().join(format!(
            "amar-gram-session-disabled-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let session = FileSession::open(&path).unwrap();
        session.disable().unwrap();
        session.force_save().unwrap();
        assert!(!path.exists(), "a retired session wrote a new auth file");
        let _ = std::fs::remove_file(path);
    }
}
