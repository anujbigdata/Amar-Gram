//! Telegram file download queue controller and safe filesystem destination handling.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use grammers_client::media::{Document, Media, Photo};
use grammers_client::tl;
use grammers_client::{Client, InvocationError};
use grammers_session::types::{PeerKind, PeerRef};
use parking_lot::{Mutex, RwLock};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::Notifier;
use crate::types::{DownloadItem, DownloadStatus, EngineSnapshot};

pub struct DownloadController {
    pub state: Arc<RwLock<EngineSnapshot>>,
    pub notifier: Arc<Notifier>,
    pub client: Arc<Mutex<Option<Client>>>,
    pub peer_refs: Arc<Mutex<HashMap<i64, PeerRef>>>,
    pub media_cache: Arc<Mutex<HashMap<(i64, i32), Media>>>,
    pub cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    pub progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    pub wake: Arc<Notify>,
}

struct DownloadDispatch {
    item: DownloadItem,
    client: Client,
    peer: PeerRef,
    media: Option<Media>,
    token: CancellationToken,
    counter: Arc<AtomicU64>,
}

impl DownloadController {
    pub async fn run(self) {
        let mut tasks: JoinSet<()> = JoinSet::new();
        let mut last_tick = std::time::Instant::now();

        loop {
            let (online, authenticated) = {
                let state = self.state.read();
                (state.network_online, state.auth.is_authenticated())
            };

            if online && authenticated {
                while tasks.len() < 2 {
                    let Some(dispatch) = self.dispatch_next() else {
                        break;
                    };
                    let state = Arc::clone(&self.state);
                    let notifier = Arc::clone(&self.notifier);
                    let media_cache = Arc::clone(&self.media_cache);
                    let cancel_tokens = Arc::clone(&self.cancel_tokens);
                    let progress = Arc::clone(&self.progress);
                    tasks.spawn(async move {
                        run_download(
                            state,
                            notifier,
                            media_cache,
                            cancel_tokens,
                            progress,
                            dispatch,
                        )
                        .await;
                    });
                }
            }

            let now = std::time::Instant::now();
            let elapsed = now.duration_since(last_tick).as_secs_f64().max(0.05);
            last_tick = now;
            self.update_progress(elapsed);

            tokio::select! {
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    let _ = joined;
                }
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    fn dispatch_next(&self) -> Option<DownloadDispatch> {
        let client = self.client.lock().clone()?;
        // Snapshot active download IDs BEFORE taking the state write lock to match
        // update_progress's lock order and prevent dispatching a second concurrent
        // task for an item whose previous task is still unwinding.
        let active_ids: HashSet<u64> = self.progress.lock().keys().copied().collect();
        let (item, peer) = {
            let mut state = self.state.write();
            let index = state.downloads.iter().position(|item| {
                item.status == DownloadStatus::Queued && !active_ids.contains(&item.id)
            })?;
            let chat_id = state.downloads[index].chat_id;
            let peer = match self.peer_refs.lock().get(&chat_id).copied() {
                Some(peer) => peer,
                None => {
                    state.downloads[index].status = DownloadStatus::Failed;
                    state.downloads[index].error = Some("Chat is no longer available".into());
                    self.notifier.notify();
                    return None;
                }
            };
            let item = &mut state.downloads[index];
            item.status = DownloadStatus::Downloading;
            item.downloaded = 0;
            item.speed_bps = 0.0;
            item.error = None;
            (item.clone(), peer)
        };

        let media = self
            .media_cache
            .lock()
            .get(&(item.chat_id, item.message_id))
            .cloned();
        let token = CancellationToken::new();
        let counter = Arc::new(AtomicU64::new(0));
        self.cancel_tokens.lock().insert(item.id, token.clone());
        self.progress.lock().insert(item.id, Arc::clone(&counter));

        Some(DownloadDispatch {
            item,
            client,
            peer,
            media,
            token,
            counter,
        })
    }

    fn update_progress(&self, elapsed: f64) {
        let mut repaint = false;
        let counters = self.progress.lock();
        if counters.is_empty() {
            return;
        }
        {
            let mut state = self.state.write();
            for item in state.downloads.iter_mut() {
                if item.status == DownloadStatus::Downloading
                    && let Some(counter) = counters.get(&item.id)
                {
                    let downloaded = counter.load(Ordering::Relaxed);
                    let delta = downloaded.saturating_sub(item.downloaded) as f64;
                    item.downloaded = downloaded;
                    let instant = delta / elapsed;
                    item.speed_bps = if item.speed_bps <= 0.0 {
                        instant
                    } else {
                        item.speed_bps * 0.7 + instant * 0.3
                    };
                    repaint = true;
                }
            }
        }
        if repaint {
            self.notifier.notify();
        }
    }
}

async fn run_download(
    state: Arc<RwLock<EngineSnapshot>>,
    notifier: Arc<Notifier>,
    media_cache: Arc<Mutex<HashMap<(i64, i32), Media>>>,
    cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    dispatch: DownloadDispatch,
) {
    let id = dispatch.item.id;
    download_one(&state, &notifier, &media_cache, &dispatch).await;
    let mut progress_map = progress.lock();
    if progress_map
        .get(&id)
        .is_some_and(|c| Arc::ptr_eq(c, &dispatch.counter))
    {
        progress_map.remove(&id);
        cancel_tokens.lock().remove(&id);
    }
    drop(progress_map);
    notifier.notify();
}

async fn download_one(
    state: &Arc<RwLock<EngineSnapshot>>,
    notifier: &Notifier,
    media_cache: &Arc<Mutex<HashMap<(i64, i32), Media>>>,
    dispatch: &DownloadDispatch,
) {
    let id = dispatch.item.id;
    let mut media = match dispatch.media.clone() {
        Some(m) => m,
        None => {
            match fetch_message_media(&dispatch.client, dispatch.peer, dispatch.item.message_id)
                .await
            {
                Ok(Some(m)) => {
                    media_cache
                        .lock()
                        .insert((dispatch.item.chat_id, dispatch.item.message_id), m.clone());
                    m
                }
                Ok(None) => {
                    mark_failed(
                        state,
                        id,
                        "Message no longer contains a downloadable file".into(),
                    );
                    return;
                }
                Err(err) => {
                    mark_failed(state, id, format!("Could not locate file: {err}"));
                    return;
                }
            }
        }
    };

    let Some(parent_dir) = dispatch.item.dest_path.parent().map(Path::to_path_buf) else {
        mark_failed(state, id, "Invalid destination folder".into());
        return;
    };
    if let Err(err) = crate::path_safety::ensure_no_reparse_ancestors(&parent_dir) {
        mark_failed(state, id, format!("Destination folder is not safe: {err}"));
        return;
    }
    if let Err(err) = tokio::fs::create_dir_all(&parent_dir).await {
        mark_failed(state, id, format!("Could not create folder: {err}"));
        return;
    }

    // Verify destination directory is a real directory and not a symlink/reparse point.
    match tokio::fs::symlink_metadata(&parent_dir).await {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            mark_failed(
                state,
                id,
                "Destination folder must be a real directory".into(),
            );
            return;
        }
        Err(err) => {
            mark_failed(
                state,
                id,
                format!("Cannot access destination folder: {err}"),
            );
            return;
        }
        Ok(_) => {}
    }

    static PART_SEQ: AtomicU64 = AtomicU64::new(0);
    let part_seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let part_path = parent_dir.join(format!(".gram-dl-{pid}-{id}-{part_seq}.part"));

    let mut attempt = 0;
    loop {
        if dispatch.token.is_cancelled() {
            let _ = tokio::fs::remove_file(&part_path).await;
            return;
        }
        dispatch.counter.store(0, Ordering::Relaxed);
        match stream_to_part(
            &dispatch.client,
            &media,
            &part_path,
            &dispatch.counter,
            &dispatch.token,
        )
        .await
        {
            Ok(bytes_written) => {
                // If the user paused or removed the download right as the stream
                // finished, discard the temp part instead of finalizing onto disk.
                let still_downloading = !dispatch.token.is_cancelled()
                    && state
                        .read()
                        .downloads
                        .iter()
                        .find(|i| i.id == id)
                        .is_some_and(|i| i.status == DownloadStatus::Downloading);
                if !still_downloading {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return;
                }
                // Reserve the final name only after the transfer completes. Doing
                // this here (rather than when the item was queued) means two files
                // with the same remote name cannot both see a free path and then
                // overwrite each other, and a file created by the user while the
                // download was running is never replaced.
                let final_path = match persist_download(&part_path, &dispatch.item.dest_path).await
                {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        mark_failed(state, id, format!("Could not save file: {err}"));
                        return;
                    }
                };
                let mut guard = state.write();
                if let Some(item) = guard.downloads.iter_mut().find(|i| i.id == id)
                    && item.status == DownloadStatus::Downloading
                {
                    item.status = DownloadStatus::Completed;
                    item.file_name = final_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| item.file_name.clone());
                    item.dest_path = final_path;
                    item.downloaded = bytes_written;
                    item.size = item.size.max(bytes_written);
                    item.speed_bps = 0.0;
                    item.error = None;
                }
                notifier.notify();
                return;
            }
            Err(DownloadStreamError::Cancelled) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return;
            }
            Err(DownloadStreamError::FileRefExpired) if attempt == 0 => {
                attempt += 1;
                let _ = tokio::fs::remove_file(&part_path).await;
                if let Ok(Some(fresh)) =
                    fetch_message_media(&dispatch.client, dispatch.peer, dispatch.item.message_id)
                        .await
                {
                    media_cache.lock().insert(
                        (dispatch.item.chat_id, dispatch.item.message_id),
                        fresh.clone(),
                    );
                    media = fresh;
                    continue;
                }
                mark_failed(
                    state,
                    id,
                    "Telegram file reference expired; try refreshing".into(),
                );
                return;
            }
            Err(DownloadStreamError::FileRefExpired) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                mark_failed(
                    state,
                    id,
                    "Telegram file reference expired; try refreshing".into(),
                );
                return;
            }
            Err(DownloadStreamError::Network(msg)) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                let mut guard = state.write();
                if !guard.network_online {
                    if let Some(item) = guard.downloads.iter_mut().find(|i| i.id == id)
                        && item.status == DownloadStatus::Downloading
                    {
                        item.status = DownloadStatus::Queued;
                        item.downloaded = 0;
                        item.speed_bps = 0.0;
                        item.error = Some("Waiting for internet connection".into());
                    }
                    return;
                }
                drop(guard);
                mark_failed(state, id, msg);
                return;
            }
            Err(DownloadStreamError::Other(msg)) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                mark_failed(state, id, msg);
                return;
            }
        }
    }
}

enum DownloadStreamError {
    Cancelled,
    FileRefExpired,
    Network(String),
    Other(String),
}

async fn stream_to_part(
    client: &Client,
    media: &Media,
    part_path: &Path,
    counter: &Arc<AtomicU64>,
    token: &CancellationToken,
) -> Result<u64, DownloadStreamError> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path)
        .await
        .map_err(|e| DownloadStreamError::Other(format!("Could not create temp file: {e}")))?;

    let mut download = client.iter_download(media);
    let mut total = 0u64;

    loop {
        if token.is_cancelled() {
            return Err(DownloadStreamError::Cancelled);
        }
        let next = tokio::select! {
            _ = token.cancelled() => return Err(DownloadStreamError::Cancelled),
            res = download.next() => res,
        };
        match next {
            Ok(Some(chunk)) => {
                file.write_all(&chunk)
                    .await
                    .map_err(|e| DownloadStreamError::Other(format!("Disk write failed: {e}")))?;
                total = total.saturating_add(chunk.len() as u64);
                counter.store(total, Ordering::Relaxed);
            }
            Ok(None) => break,
            Err(InvocationError::Rpc(rpc)) if rpc.name.contains("FILE_REFERENCE") => {
                return Err(DownloadStreamError::FileRefExpired);
            }
            Err(InvocationError::Io(err)) => {
                return Err(DownloadStreamError::Network(format!(
                    "Download interrupted: {err}"
                )));
            }
            Err(err) => {
                return Err(DownloadStreamError::Other(format!(
                    "Download failed: {err}"
                )));
            }
        }
    }

    file.flush()
        .await
        .map_err(|e| DownloadStreamError::Other(format!("Flush failed: {e}")))?;
    Ok(total)
}

async fn fetch_message_media(
    client: &Client,
    peer: PeerRef,
    message_id: i32,
) -> Result<Option<Media>, InvocationError> {
    let input_msg = tl::enums::InputMessage::Id(tl::types::InputMessageId { id: message_id });
    let res = if peer.id.kind() == PeerKind::Channel {
        client
            .invoke(&tl::functions::channels::GetMessages {
                channel: peer.into(),
                id: vec![input_msg],
            })
            .await?
    } else {
        client
            .invoke(&tl::functions::messages::GetMessages {
                id: vec![input_msg],
            })
            .await?
    };
    let messages = match res {
        tl::enums::messages::Messages::Messages(m) => m.messages,
        tl::enums::messages::Messages::Slice(m) => m.messages,
        tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
        tl::enums::messages::Messages::NotModified(_) => return Ok(None),
    };
    let raw_media = messages.into_iter().find_map(|m| match m {
        tl::enums::Message::Message(msg) if msg.id == message_id => msg.media,
        _ => None,
    });
    let media = match raw_media {
        Some(tl::enums::MessageMedia::Document(doc)) => {
            Some(Media::Document(Document::from_raw_media(doc)))
        }
        Some(tl::enums::MessageMedia::Photo(photo)) => {
            Some(Media::Photo(Photo::from_raw_media(photo)))
        }
        _ => None,
    };
    Ok(media)
}

fn mark_failed(state: &Arc<RwLock<EngineSnapshot>>, id: u64, error: String) {
    let mut state = state.write();
    if let Some(item) = state.downloads.iter_mut().find(|i| i.id == id)
        && item.status == DownloadStatus::Downloading
    {
        item.status = DownloadStatus::Failed;
        item.speed_bps = 0.0;
        item.error = Some(error);
    }
}

/// Sanitizes an untrusted remote Telegram filename so it can never cause path
/// traversal (`../`, drive letters, UNC paths) or Windows reserved-device issues.
pub fn sanitize_download_filename(raw: &str, message_id: i32, fallback_ext: &str) -> String {
    // Take only the trailing path segment if a remote sender embedded slashes.
    let tail = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut cleaned = String::with_capacity(tail.len().min(180));
    for ch in tail.chars() {
        if ch.is_control()
            || crate::path_safety::is_unsafe_invisible_or_bidi(ch)
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let mut safe = finalize_safe_component(&cleaned, message_id, fallback_ext);

    if safe.chars().count() > 180 {
        let ext = Path::new(&safe)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.len() <= 16)
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let take_chars = 180usize.saturating_sub(ext.chars().count());
        let mut truncated: String = safe.chars().take(take_chars).collect();
        truncated.push_str(&ext);
        // Re-run trimming and reserved-name checks after truncation so shortening
        // can never expose a trailing space/dot or reserved stem.
        safe = finalize_safe_component(&truncated, message_id, fallback_ext);
    }

    safe
}

fn finalize_safe_component(cleaned: &str, message_id: i32, fallback_ext: &str) -> String {
    // Windows strips trailing spaces and dots from a path component, so a
    // name such as "NUL ." would otherwise collapse to the reserved device
    // name "NUL" after this guard. Trim both characters from both ends.
    let trimmed = cleaned.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    let mut safe = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("telegram_file_{message_id}.{fallback_ext}")
    } else {
        trimmed.to_string()
    };

    // Guard Windows reserved device names (CON, PRN, AUX, NUL, CONIN$, CONOUT$, COM0..9, LPT0..9).
    // Windows also ignores trailing spaces/dots inside the stem, so "NUL .txt"
    // is checked as "NUL" rather than "NUL ".
    let stem = safe
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(|ch: char| ch == '.' || ch.is_whitespace())
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        safe.insert(0, '_');
    }
    safe
}

fn destination_candidate(desired: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let raw_stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = desired
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let suffix = format!(" ({index})");
    let ext_len = ext.map_or(0, |e| e.chars().count() + 1);
    let max_stem = 180usize.saturating_sub(suffix.chars().count() + ext_len);
    let stem: String = raw_stem.chars().take(max_stem.max(1)).collect();
    let candidate_name = match ext {
        Some(ext) => format!("{stem}{suffix}.{ext}"),
        None => format!("{stem}{suffix}"),
    };
    parent.join(candidate_name)
}

/// Moves a completed part file to a free final path without replacing any
/// existing file. create_new atomically claims the name, so concurrent
/// downloads (or a file the user created mid-transfer) cannot be clobbered by
/// rename's replace-existing behavior on Windows.
async fn persist_download(part_path: &Path, desired: &Path) -> std::io::Result<PathBuf> {
    crate::path_safety::ensure_no_reparse_ancestors(desired)?;
    for index in 0..=999 {
        let candidate = destination_candidate(desired, index);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await
        {
            Ok(placeholder) => {
                drop(placeholder);
                if let Ok(meta) = tokio::fs::symlink_metadata(&candidate).await
                    && meta.file_type().is_symlink()
                {
                    let _ = tokio::fs::remove_file(&candidate).await;
                    continue;
                }
                let mut attempts = 0u8;
                loop {
                    match tokio::fs::rename(part_path, &candidate).await {
                        Ok(()) => return Ok(candidate),
                        Err(error)
                            if error.kind() == std::io::ErrorKind::PermissionDenied
                                && attempts < 5 =>
                        {
                            attempts += 1;
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        Err(error) => {
                            let _ = tokio::fs::remove_file(&candidate).await;
                            return Err(error);
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                // A directory (or a file held without delete sharing) can make
                // CREATE_NEW fail with AccessDenied instead of AlreadyExists.
                // If the name is occupied, move on to the next suffix; a real
                // permission problem on a free name still fails the download.
                if tokio::fs::symlink_metadata(&candidate).await.is_ok() {
                    continue;
                }
                return Err(error);
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no available destination filename",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitizes_traversal_and_reserved_names() {
        assert_eq!(
            sanitize_download_filename("../../Windows/System32/evil.exe", 42, "bin"),
            "evil.exe"
        );
        assert_eq!(
            sanitize_download_filename("..\\..\\secret.txt", 7, "txt"),
            "secret.txt"
        );
        assert_eq!(sanitize_download_filename("CON.txt", 9, "txt"), "_CON.txt");
        assert_eq!(
            sanitize_download_filename("..", 12, "pdf"),
            "telegram_file_12.pdf"
        );
        assert_eq!(
            sanitize_download_filename("a:b*c?d<e>f|g.zip", 1, "zip"),
            "a_b_c_d_e_f_g.zip"
        );
        // Windows treats trailing spaces/dots as if they were not present. A
        // name like "NUL ." must not slip past the reserved-device guard.
        for raw in ["NUL .", "NUL . ", "NUL ..", "NUL..."] {
            assert_eq!(sanitize_download_filename(raw, 13, "bin"), "_NUL");
        }
        assert_eq!(
            sanitize_download_filename("NUL .txt", 15, "txt"),
            "_NUL .txt"
        );
        assert_eq!(
            sanitize_download_filename("COM1 .txt", 16, "txt"),
            "_COM1 .txt"
        );
        assert_eq!(
            sanitize_download_filename("report.pdf .", 14, "pdf"),
            "report.pdf"
        );
        assert_eq!(
            sanitize_download_filename("CONIN$.txt", 17, "txt"),
            "_CONIN$.txt"
        );
        assert_eq!(sanitize_download_filename("CONOUT$", 18, "bin"), "_CONOUT$");
        assert_eq!(
            sanitize_download_filename("doc\u{061C}\u{00AD}\u{E0041}.pdf", 19, "pdf"),
            "doc___.pdf"
        );
        // Truncating over 180 chars must not expose trailing spaces/dots.
        let long_trailing = format!("{} .toolongextensionname", "a".repeat(178));
        let cleaned_long = sanitize_download_filename(&long_trailing, 20, "bin");
        assert!(cleaned_long.chars().count() <= 180);
        assert!(!cleaned_long.ends_with([' ', '.']));
    }

    #[test]
    fn completed_downloads_never_replace_existing_files() {
        let dir = temp_dir("download-finalize");
        let desired = dir.join("report.txt");
        let first_part = dir.join("first.part");
        let second_part = dir.join("second.part");
        std::fs::write(&first_part, b"first").unwrap();
        std::fs::write(&second_part, b"second").unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (first, second) = runtime.block_on(async {
            tokio::join!(
                persist_download(&first_part, &desired),
                persist_download(&second_part, &desired)
            )
        });
        let first = first.unwrap();
        let second = second.unwrap();
        assert_ne!(first, second, "two downloads claimed the same path");
        let mut bodies = vec![
            std::fs::read(&first).unwrap(),
            std::fs::read(&second).unwrap(),
        ];
        bodies.sort();
        assert_eq!(bodies, vec![b"first".to_vec(), b"second".to_vec()]);
        assert!(!first_part.exists());
        assert!(!second_part.exists());

        // A file that appears while the transfer is running must be preserved.
        let existing = dir.join("existing.txt");
        std::fs::write(&existing, b"original").unwrap();
        let third_part = dir.join("third.part");
        std::fs::write(&third_part, b"new").unwrap();
        let saved = runtime
            .block_on(persist_download(&third_part, &existing))
            .unwrap();
        assert_ne!(saved, existing);
        assert_eq!(std::fs::read(&existing).unwrap(), b"original");
        assert_eq!(std::fs::read(&saved).unwrap(), b"new");

        // A directory with the desired name must also be treated as occupied,
        // not as a fatal permission error.
        let folder = dir.join("folder.txt");
        std::fs::create_dir(&folder).unwrap();
        let fourth_part = dir.join("fourth.part");
        std::fs::write(&fourth_part, b"folder").unwrap();
        let saved = runtime
            .block_on(persist_download(&fourth_part, &folder))
            .unwrap();
        assert_ne!(saved, folder);
        assert!(folder.is_dir());
        assert_eq!(std::fs::read(&saved).unwrap(), b"folder");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
