//! Telegram file download queue controller and safe filesystem destination handling.

use std::collections::HashMap;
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
        let (item, peer) = {
            let mut state = self.state.write();
            let index = state
                .downloads
                .iter()
                .position(|item| item.status == DownloadStatus::Queued)?;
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
    if let Err(err) = tokio::fs::create_dir_all(&parent_dir).await {
        mark_failed(state, id, format!("Could not create folder: {err}"));
        return;
    }

    // Verify destination directory is not a symlink/reparse point.
    if let Ok(meta) = tokio::fs::symlink_metadata(&parent_dir).await
        && meta.file_type().is_symlink()
    {
        mark_failed(
            state,
            id,
            "Destination folder cannot be a symbolic link".into(),
        );
        return;
    }

    let final_path = unique_destination_path(&dispatch.item.dest_path);
    let part_path = parent_dir.join(format!(".gram-dl-{id}.part"));
    let _ = tokio::fs::remove_file(&part_path).await;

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
                if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    mark_failed(state, id, format!("Could not save file: {err}"));
                    return;
                }
                let mut guard = state.write();
                if let Some(item) = guard.downloads.iter_mut().find(|i| i.id == id) {
                    item.status = DownloadStatus::Completed;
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
            || matches!(
                ch,
                '<' | '>'
                    | ':'
                    | '"'
                    | '/'
                    | '\\'
                    | '|'
                    | '?'
                    | '*'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
            )
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_matches('.');
    let mut safe = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("telegram_file_{message_id}.{fallback_ext}")
    } else {
        trimmed.to_string()
    };

    // Guard Windows reserved device names (CON, PRN, AUX, NUL, COM1..9, LPT1..9).
    let stem = safe.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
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
        safe = truncated;
    }

    safe
}

fn unique_destination_path(desired: &Path) -> PathBuf {
    if !desired.exists() {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = desired.extension().and_then(|e| e.to_str());
    for idx in 1..=999 {
        let candidate_name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({idx}).{ext}"),
            _ => format!("{stem} ({idx})"),
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    desired.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
