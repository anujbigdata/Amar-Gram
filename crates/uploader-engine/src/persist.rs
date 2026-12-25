//! Encrypted persistence for upload queues, download queues/history, and on-disk saved files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use uploader_media::MediaKind;

use crate::config::{AppPaths, JsonReadOutcome, read_json_checked, write_json_atomic};
use crate::download::{aligned_resume_position, sanitize_download_filename};
use crate::path_safety::{
    clean_display_text, ensure_existing_no_reparse_path, ensure_no_reparse_ancestors,
    is_safe_local_path,
};
use crate::types::{
    DownloadItem, DownloadStatus, EngineSnapshot, ItemStatus, RemoteFileSummary, UploadItem,
    UploadMode, UploadResumeState, default_download_dir, now_unix,
};

pub(crate) const MAX_FILE_SIZE: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const MAX_QUEUE_ITEMS: usize = 5000;
pub(crate) const MAX_DOWNLOAD_ITEMS: usize = 5000;
const MAX_SAVED_CATALOG_ITEMS: usize = 20_000;
const UPLOAD_PART_SIZE: u32 = 512 * 1024;

#[derive(Clone)]
pub(crate) struct PersistHandles {
    pub paths: AppPaths,
    pub queue_lock: Arc<Mutex<()>>,
    pub downloads_lock: Arc<Mutex<()>>,
    pub account_owner: Arc<Mutex<Option<i64>>>,
    pub saved_catalog: Arc<Mutex<HashMap<(i64, i32), PathBuf>>>,
}

impl PersistHandles {
    pub fn new(paths: AppPaths) -> Self {
        Self {
            paths,
            queue_lock: Arc::new(Mutex::new(())),
            downloads_lock: Arc::new(Mutex::new(())),
            account_owner: Arc::new(Mutex::new(None)),
            saved_catalog: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct PersistedQueue {
    #[serde(default)]
    pub items: Vec<PersistedItem>,
    /// Telegram account that created the queue. Missing in older files; it is
    /// filled in after the first successful sign-in.
    #[serde(default)]
    pub account_id: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PersistedItem {
    pub path: PathBuf,
    #[serde(default)]
    pub canonical_path: Option<PathBuf>,
    #[serde(default)]
    pub mode: UploadMode,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub resume: Option<UploadResumeState>,
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct PersistedDownloads {
    #[serde(default)]
    pub account_id: Option<i64>,
    #[serde(default)]
    pub download_dir: Option<PathBuf>,
    #[serde(default)]
    pub items: Vec<PersistedDownloadItem>,
    #[serde(default)]
    pub saved_catalog: Vec<PersistedSavedEntry>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PersistedDownloadItem {
    pub chat_id: i64,
    pub message_id: i32,
    pub file_name: String,
    pub dest_path: PathBuf,
    #[serde(default)]
    pub part_path: Option<PathBuf>,
    pub size: u64,
    #[serde(with = "media_kind_serde")]
    pub kind: MediaKind,
    pub status: DownloadStatus,
    #[serde(default)]
    pub downloaded: u64,
    #[serde(default)]
    pub error: Option<String>,
}

mod media_kind_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use uploader_media::MediaKind;

    pub fn serialize<S>(kind: &MediaKind, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let label = match kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
            MediaKind::Audio => "audio",
            MediaKind::Document => "document",
        };
        serializer.serialize_str(label)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<MediaKind, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "image" => MediaKind::Image,
            "video" => MediaKind::Video,
            "audio" => MediaKind::Audio,
            _ => MediaKind::Document,
        })
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct PersistedSavedEntry {
    pub chat_id: i64,
    pub message_id: i32,
    pub path: PathBuf,
}

pub(crate) struct LoadedDownloads {
    pub items: Vec<DownloadItem>,
    pub next_id: u64,
    pub account_id: Option<i64>,
    pub download_dir: PathBuf,
    pub catalog: HashMap<(i64, i32), PathBuf>,
    pub corrupt: bool,
}

pub(crate) fn is_link(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub(crate) fn load_queue(
    paths: &AppPaths,
    clamp_caption: fn(String) -> String,
    file_name_of: fn(&Path) -> String,
) -> (Vec<UploadItem>, u64, Option<i64>, bool) {
    let allow_plaintext = !paths.has_encrypted_state();
    let mut persisted = match read_json_checked::<PersistedQueue>(&paths.queue, allow_plaintext) {
        JsonReadOutcome::Ok(persisted) => persisted,
        JsonReadOutcome::Missing => return (Vec::new(), 1, None, false),
        JsonReadOutcome::Corrupt => return (Vec::new(), 1, None, true),
    };
    let account_id = persisted.account_id;
    persisted.items.truncate(MAX_QUEUE_ITEMS);

    let now = now_unix();
    let mut queue = Vec::new();
    let mut id = 1u64;
    for item in persisted.items.into_iter().take(MAX_QUEUE_ITEMS) {
        if !is_safe_local_path(&item.path) {
            continue;
        }
        if item
            .path
            .parent()
            .and_then(|parent| std::fs::symlink_metadata(parent).ok())
            .is_some_and(|meta| is_link(&meta))
        {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&item.path) else {
            continue;
        };
        if is_link(&metadata)
            || !metadata.is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_FILE_SIZE
        {
            continue;
        }
        let Ok(actual_canonical) = std::fs::canonicalize(&item.path) else {
            continue;
        };
        if let Some(expected_canonical) = item.canonical_path.as_ref() {
            if &actual_canonical != expected_canonical {
                continue;
            }
        } else if ensure_existing_no_reparse_path(&item.path).is_err() {
            continue;
        }
        let probe = uploader_media::probe(&item.path).ok();
        let display_name = clean_display_text(&file_name_of(&item.path));
        let size = metadata.len();
        let resume = item
            .resume
            .filter(|r| r.is_valid_for(size, UPLOAD_PART_SIZE, now));
        let uploaded = resume.as_ref().map_or(0, |r| r.uploaded_bytes(size));
        queue.push(UploadItem {
            id,
            file_name: if display_name.is_empty() {
                format!("file_{id}")
            } else {
                display_name
            },
            path: item.path,
            canonical_path: Some(actual_canonical),
            size,
            mime: probe
                .as_ref()
                .map(|probe| probe.mime.clone())
                .unwrap_or_else(|| "application/octet-stream".into()),
            kind: probe.map(|probe| probe.kind).unwrap_or(MediaKind::Document),
            mode: item.mode,
            caption: clamp_caption(item.caption),
            status: if item.paused {
                ItemStatus::Paused
            } else {
                ItemStatus::Pending
            },
            uploaded,
            speed_bps: 0.0,
            error: None,
            retry_at: None,
            message_id: None,
            resume,
        });
        id += 1;
    }
    (queue, id, account_id, false)
}

pub(crate) fn save_queue(handles: &PersistHandles, state: &Arc<RwLock<EngineSnapshot>>) {
    let _guard = handles.queue_lock.lock();
    let (queue, account_id) = {
        let state = state.read();
        let queue: Vec<PersistedItem> = state
            .queue
            .iter()
            .filter(|item| !item.status.is_finished())
            .map(|item| PersistedItem {
                path: item.path.clone(),
                canonical_path: item.canonical_path.clone(),
                mode: item.mode,
                caption: item.caption.clone(),
                paused: item.status == ItemStatus::Paused,
                resume: item.resume.clone(),
            })
            .collect();
        let account_id = state
            .account
            .as_ref()
            .map(|account| account.id)
            .or_else(|| *handles.account_owner.lock());
        (queue, account_id)
    };
    let _ = write_json_atomic(
        &handles.paths.queue,
        &PersistedQueue {
            items: queue,
            account_id,
        },
    );
}

pub(crate) fn is_valid_regular_file(path: &Path) -> Option<u64> {
    if !is_safe_local_path(path) || ensure_no_reparse_ancestors(path).is_err() {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    Some(meta.len())
}

pub(crate) fn load_downloads(paths: &AppPaths) -> LoadedDownloads {
    let default_dir = default_download_dir();
    let allow_plaintext = !paths.has_encrypted_state();
    let mut persisted =
        match read_json_checked::<PersistedDownloads>(&paths.downloads, allow_plaintext) {
            JsonReadOutcome::Ok(persisted) => persisted,
            JsonReadOutcome::Missing => {
                return LoadedDownloads {
                    items: Vec::new(),
                    next_id: 1,
                    account_id: None,
                    download_dir: default_dir,
                    catalog: HashMap::new(),
                    corrupt: false,
                };
            }
            JsonReadOutcome::Corrupt => {
                return LoadedDownloads {
                    items: Vec::new(),
                    next_id: 1,
                    account_id: None,
                    download_dir: default_dir,
                    catalog: HashMap::new(),
                    corrupt: true,
                };
            }
        };

    let download_dir = persisted
        .download_dir
        .filter(|dir| {
            is_safe_local_path(dir)
                && ensure_no_reparse_ancestors(dir).is_ok()
                && !std::fs::symlink_metadata(dir).is_ok_and(|m| !m.is_dir())
        })
        .unwrap_or(default_dir);

    let mut catalog = HashMap::new();
    for entry in persisted
        .saved_catalog
        .into_iter()
        .take(MAX_SAVED_CATALOG_ITEMS)
    {
        if is_valid_regular_file(&entry.path).is_some_and(|len| len > 0) {
            catalog.insert((entry.chat_id, entry.message_id), entry.path);
        }
    }

    persisted.items.truncate(MAX_DOWNLOAD_ITEMS);
    let mut items = Vec::new();
    let mut id = 1u64;
    for entry in persisted.items {
        if entry.message_id <= 0 || !is_safe_local_path(&entry.dest_path) {
            continue;
        }
        match entry.status {
            DownloadStatus::Completed => {
                let Some(actual_len) = is_valid_regular_file(&entry.dest_path) else {
                    continue;
                };
                if actual_len == 0 {
                    continue;
                }
                catalog
                    .entry((entry.chat_id, entry.message_id))
                    .or_insert_with(|| entry.dest_path.clone());
                items.push(DownloadItem {
                    id,
                    chat_id: entry.chat_id,
                    message_id: entry.message_id,
                    file_name: entry.file_name,
                    dest_path: entry.dest_path,
                    part_path: None,
                    size: entry.size.max(actual_len),
                    kind: entry.kind,
                    status: DownloadStatus::Completed,
                    downloaded: actual_len,
                    speed_bps: 0.0,
                    error: None,
                });
            }
            DownloadStatus::Queued
            | DownloadStatus::Downloading
            | DownloadStatus::Waiting
            | DownloadStatus::Paused
            | DownloadStatus::Failed => {
                let valid_part = entry
                    .part_path
                    .as_ref()
                    .filter(|p| is_valid_regular_file(p).is_some());
                let downloaded = valid_part
                    .and_then(|p| is_valid_regular_file(p))
                    .map(|len| aligned_resume_position(len, entry.size).0)
                    .unwrap_or(0);
                let restored_status = match entry.status {
                    DownloadStatus::Paused => DownloadStatus::Paused,
                    DownloadStatus::Failed => DownloadStatus::Failed,
                    DownloadStatus::Queued
                    | DownloadStatus::Downloading
                    | DownloadStatus::Waiting => DownloadStatus::Queued,
                    DownloadStatus::Completed => DownloadStatus::Completed,
                };
                let restored_error = match restored_status {
                    DownloadStatus::Failed => entry.error,
                    _ => None,
                };
                items.push(DownloadItem {
                    id,
                    chat_id: entry.chat_id,
                    message_id: entry.message_id,
                    file_name: entry.file_name,
                    dest_path: entry.dest_path,
                    part_path: entry.part_path,
                    size: entry.size,
                    kind: entry.kind,
                    status: restored_status,
                    downloaded,
                    speed_bps: 0.0,
                    error: restored_error,
                });
            }
        }
        id += 1;
    }

    LoadedDownloads {
        items,
        next_id: id,
        account_id: persisted.account_id,
        download_dir,
        catalog,
        corrupt: false,
    }
}

pub(crate) fn save_downloads(handles: &PersistHandles, state: &Arc<RwLock<EngineSnapshot>>) {
    let _guard = handles.downloads_lock.lock();
    let (account_id, download_dir, items) = {
        let state = state.read();
        let account_id = state
            .account
            .as_ref()
            .map(|account| account.id)
            .or_else(|| *handles.account_owner.lock());
        let download_dir = state.download_dir.clone();
        let items: Vec<PersistedDownloadItem> = state
            .downloads
            .iter()
            .take(MAX_DOWNLOAD_ITEMS)
            .map(|item| PersistedDownloadItem {
                chat_id: item.chat_id,
                message_id: item.message_id,
                file_name: item.file_name.clone(),
                dest_path: item.dest_path.clone(),
                part_path: item.part_path.clone(),
                size: item.size,
                kind: item.kind,
                status: item.status,
                downloaded: item.downloaded,
                error: item.error.clone(),
            })
            .collect();
        (account_id, download_dir, items)
    };

    let saved_catalog: Vec<PersistedSavedEntry> = handles
        .saved_catalog
        .lock()
        .iter()
        .take(MAX_SAVED_CATALOG_ITEMS)
        .map(|(&(chat_id, message_id), path)| PersistedSavedEntry {
            chat_id,
            message_id,
            path: path.clone(),
        })
        .collect();

    let _ = write_json_atomic(
        &handles.paths.downloads,
        &PersistedDownloads {
            account_id,
            download_dir: Some(download_dir),
            items,
            saved_catalog,
        },
    );
}

pub(crate) struct ReconcileOutcome {
    pub saved_files: HashMap<(i64, i32), PathBuf>,
    pub stale_keys: HashSet<(i64, i32)>,
}

/// Inspects `saved_catalog`, completed `downloads`, and `download_dir` off the UI
/// thread so `Chat Files` and `Download all` accurately recognize files on disk
/// (including files downloaded before `downloads.json` existed) while forgetting
/// entries whose files the user manually deleted from Explorer.
pub(crate) fn reconcile_saved_files_blocking(
    download_dir: &Path,
    visible_files: &[RemoteFileSummary],
    completed_downloads: &[(i64, i32, PathBuf)],
    catalog: &HashMap<(i64, i32), PathBuf>,
    ext_for_mime: fn(&str) -> &'static str,
) -> ReconcileOutcome {
    let mut verified = HashMap::new();
    let mut stale_keys = HashSet::new();

    for (&key, path) in catalog {
        if is_valid_regular_file(path).is_some_and(|len| len > 0) {
            verified.insert(key, path.clone());
        } else {
            stale_keys.insert(key);
        }
    }

    for (chat_id, message_id, path) in completed_downloads {
        let key = (*chat_id, *message_id);
        if is_valid_regular_file(path).is_some_and(|len| len > 0) {
            verified.entry(key).or_insert_with(|| path.clone());
        } else {
            verified.remove(&key);
            stale_keys.insert(key);
        }
    }

    if is_safe_local_path(download_dir)
        && ensure_no_reparse_ancestors(download_dir).is_ok()
        && std::fs::symlink_metadata(download_dir).is_ok_and(|m| !is_link(&m) && m.is_dir())
    {
        for file in visible_files {
            let key = (file.chat_id, file.message_id);
            if verified.contains_key(&key) {
                continue;
            }
            let safe_name = sanitize_download_filename(
                &file.file_name,
                file.message_id,
                ext_for_mime(&file.mime),
            );
            let candidate = download_dir.join(&safe_name);
            if let Some(len) = is_valid_regular_file(&candidate) {
                let size_matches =
                    (file.size > 0 && len == file.size) || (file.size == 0 && len > 0);
                if size_matches {
                    verified.insert(key, candidate);
                }
            }
        }
    }

    ReconcileOutcome {
        saved_files: verified,
        stale_keys,
    }
}
