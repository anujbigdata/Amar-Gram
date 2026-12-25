//! Upload queue scheduling and the per-file Telegram upload task.

use std::collections::HashMap;
use std::io::{self, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::stream::{FuturesUnordered, StreamExt};
use grammers_client::media::{Attribute, Uploaded};
use grammers_client::message::InputMessage;
use grammers_client::tl;
use grammers_client::{Client, InvocationError};
use grammers_session::types::PeerRef;
use parking_lot::{Mutex, RwLock};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uploader_media::{MediaKind, VideoMetadata};

use crate::Notifier;
use crate::persist::{PersistHandles, save_queue};
use crate::types::{
    AudioFormat, EngineSnapshot, ImageFormat, ItemStatus, ParseMode, UploadMode, UploadResumeState,
    VideoFormat, now_unix,
};

const UPLOAD_PART_SIZE: usize = 512 * 1024;
const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
const UPLOAD_WORKERS: usize = 4;

/// The destination captured when a file starts uploading.
#[derive(Debug, Clone)]
pub struct Target {
    pub peer: PeerRef,
    pub topic: Option<i32>,
}

struct UploadJob {
    id: u64,
    path: PathBuf,
    canonical_path: Option<PathBuf>,
    file_name: String,
    size: u64,
    mime: String,
    kind: MediaKind,
    mode: UploadMode,
    image_format: ImageFormat,
    video_format: VideoFormat,
    audio_format: AudioFormat,
    silent: bool,
    caption: String,
    parse_mode: ParseMode,
    resume: Option<UploadResumeState>,
}

struct Dispatch {
    job: UploadJob,
    client: Client,
    target: Target,
    token: CancellationToken,
    counter: Arc<AtomicU64>,
}

/// Drives the queue. It lives for the whole engine lifetime and wakes on
/// commands, so pause/resume never races task startup.
pub struct QueueController {
    pub state: Arc<RwLock<EngineSnapshot>>,
    pub notifier: Arc<Notifier>,
    pub client: Arc<Mutex<Option<Client>>>,
    pub target: Arc<Mutex<Option<Target>>>,
    pub cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    pub progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    pub wake: Arc<Notify>,
    pub(crate) persist: PersistHandles,
}

impl QueueController {
    pub async fn run(self) {
        let mut tasks: JoinSet<()> = JoinSet::new();

        loop {
            let (queue_running, network_online, target_ready) = {
                // Read the target before taking the state lock: dialog installation
                // takes them in the opposite order, and guards must never be held
                // across both locks.
                let target_ready = self.target.lock().is_some();
                let state = self.state.read();
                (state.queue_running, state.network_online, target_ready)
            };
            if !target_ready {
                // A dialog refresh can remove the destination while an upload is
                // queued or already in flight. Stop instead of spinning as
                // "running" with nothing to send, and cancel the active transfer
                // so it cannot keep sending to a destination the UI no longer
                // lists. The file is left paused for an explicit resume.
                let cancelled = {
                    let mut state = self.state.write();
                    let was_running = state.queue_running;
                    state.queue_running = false;
                    state.aggregate_speed = 0.0;
                    let mut cancelled = Vec::new();
                    for item in &mut state.queue {
                        if item.status.is_active() {
                            item.status = ItemStatus::Paused;
                            item.speed_bps = 0.0;
                            item.error = Some(
                                "Destination was removed. Choose a destination and resume.".into(),
                            );
                            cancelled.push(item.id);
                        }
                    }
                    if was_running || !cancelled.is_empty() {
                        self.notifier.notify();
                    }
                    cancelled
                };
                for id in cancelled {
                    if let Some(token) = self.cancel_tokens.lock().get(&id) {
                        token.cancel();
                    }
                }
            }
            // Strict serial delivery: never run more than one transfer, even if an
            // old settings file still carries a parallel value.
            let running = queue_running && network_online && target_ready;
            let max_concurrent = 1usize;

            if running {
                while tasks.len() < max_concurrent {
                    let Some(dispatch) = self.dispatch_next() else {
                        break;
                    };
                    let context = WorkerContext {
                        state: Arc::clone(&self.state),
                        notifier: Arc::clone(&self.notifier),
                        cancel_tokens: Arc::clone(&self.cancel_tokens),
                        progress: Arc::clone(&self.progress),
                        token: dispatch.token.clone(),
                        counter: Arc::clone(&dispatch.counter),
                        client: dispatch.client,
                        target: dispatch.target,
                        persist: self.persist.clone(),
                    };
                    tasks.spawn(run_upload(context, dispatch.job));
                }

                let waiting = {
                    let state = self.state.read();
                    state.queue.iter().any(|item| {
                        matches!(item.status, ItemStatus::Pending | ItemStatus::RateLimited)
                    })
                };

                if tasks.is_empty() && !waiting {
                    let mut state = self.state.write();
                    state.queue_running = false;
                    state.aggregate_speed = 0.0;
                    drop(state);
                    self.notifier.notify();
                }
            }

            tokio::select! {
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    let _ = joined;
                }
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
        }
    }

    fn dispatch_next(&self) -> Option<Dispatch> {
        let client = self.client.lock().clone()?;
        let target = self.target.lock().clone()?;

        let (job, initial_uploaded) = {
            let mut state = self.state.write();
            let now = now_unix();
            let index = state.queue.iter().position(|item| {
                item.status == ItemStatus::Pending && item.retry_at.is_none_or(|retry| retry <= now)
            })?;
            let settings = state.settings.clone();
            let item = &mut state.queue[index];

            let valid_resume = item
                .resume
                .take()
                .filter(|r| r.is_valid_for(item.size, UPLOAD_PART_SIZE as u32, now));
            let initial_uploaded = valid_resume
                .as_ref()
                .map_or(0, |r| r.uploaded_bytes(item.size));

            item.status = ItemStatus::Uploading;
            item.uploaded = initial_uploaded;
            item.resume = valid_resume.clone();
            item.speed_bps = 0.0;
            item.error = None;
            item.retry_at = None;
            item.message_id = None;

            (
                UploadJob {
                    id: item.id,
                    path: item.path.clone(),
                    canonical_path: item.canonical_path.clone(),
                    file_name: item.file_name.clone(),
                    size: item.size,
                    mime: item.mime.clone(),
                    kind: item.kind,
                    mode: item.mode,
                    image_format: settings.image_format,
                    video_format: settings.video_format,
                    audio_format: settings.audio_format,
                    silent: settings.silent,
                    caption: if item.caption.is_empty() {
                        settings.caption.clone()
                    } else {
                        item.caption.clone()
                    },
                    parse_mode: settings.parse_mode,
                    resume: valid_resume,
                },
                initial_uploaded,
            )
        };

        let token = CancellationToken::new();
        let counter = Arc::new(AtomicU64::new(initial_uploaded));
        self.cancel_tokens.lock().insert(job.id, token.clone());
        self.progress.lock().insert(job.id, Arc::clone(&counter));

        Some(Dispatch {
            job,
            client,
            target,
            token,
            counter,
        })
    }
}

struct WorkerContext {
    state: Arc<RwLock<EngineSnapshot>>,
    notifier: Arc<Notifier>,
    cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    token: CancellationToken,
    counter: Arc<AtomicU64>,
    client: Client,
    target: Target,
    persist: PersistHandles,
}

async fn run_upload(context: WorkerContext, job: UploadJob) {
    let id = job.id;
    upload_one(&context, &job).await;
    // Auto-resume can mark a Waiting item Pending and start a fresh attempt
    // before this task finishes unwinding. Only remove bookkeeping that still
    // belongs to this attempt, otherwise the old task would delete the new
    // attempt's cancellation token and progress counter.
    let mut progress = context.progress.lock();
    let owns_progress = progress
        .get(&id)
        .is_some_and(|counter| Arc::ptr_eq(counter, &context.counter));
    if owns_progress {
        progress.remove(&id);
        context.cancel_tokens.lock().remove(&id);
    }
    drop(progress);
    save_queue(&context.persist, &context.state);
    context.notifier.notify();
}

async fn upload_one(context: &WorkerContext, job: &UploadJob) {
    let Some(mut file) = open_file(
        &context.state,
        job.id,
        &job.path,
        job.canonical_path.as_deref(),
        job.size,
    )
    .await
    else {
        return;
    };
    if usize::try_from(job.size).is_err() {
        mark_failed(
            &context.state,
            job.id,
            "File is too large for this build".into(),
        );
        return;
    }

    // Inspect video metadata from the already-verified file handle before streaming,
    // then rewind the shared OS handle offset back to 0. This avoids reopening
    // `job.path` after the upload completes (TOCTOU).
    let video_meta = if job.mode == UploadMode::Auto
        && job.kind == MediaKind::Video
        && matches!(
            job.video_format,
            VideoFormat::Video | VideoFormat::RoundNote
        ) {
        let meta = match file.try_clone().await {
            Ok(clone) => {
                let std_file = clone.into_std().await;
                let path_hint = job.path.clone();
                tokio::task::spawn_blocking(move || {
                    let mut std_file = std_file;
                    uploader_media::inspect_video_file(&mut std_file, &path_hint).ok()
                })
                .await
                .ok()
                .flatten()
            }
            Err(_) => None,
        };
        if let Err(error) = file.seek(SeekFrom::Start(0)).await {
            mark_failed(&context.state, job.id, format!("Cannot read file: {error}"));
            return;
        }
        meta
    } else {
        None
    };

    let file_lock = Arc::new(AsyncMutex::new(file));
    let mut allow_stale_retry = true;
    let mut override_resume = job.resume.clone();

    loop {
        let now = now_unix();
        let (resume, had_prior_progress) = match override_resume
            .take()
            .filter(|r| r.is_valid_for(job.size, UPLOAD_PART_SIZE as u32, now))
        {
            Some(existing) => {
                let prior = existing.uploaded_bytes(job.size) > 0;
                (existing, prior)
            }
            None => {
                let is_big = job.size > BIG_FILE_THRESHOLD;
                let md5_hex = if is_big {
                    None
                } else {
                    match compute_file_md5(&file_lock, job.size).await {
                        Ok(hex) => Some(hex),
                        Err(error) => {
                            mark_failed(
                                &context.state,
                                job.id,
                                format!("Cannot read file: {error}"),
                            );
                            return;
                        }
                    }
                };
                let total_parts = job.size.div_ceil(UPLOAD_PART_SIZE as u64) as i32;
                let fresh = UploadResumeState::new(
                    next_upload_file_id(),
                    UPLOAD_PART_SIZE as u32,
                    total_parts,
                    is_big,
                    md5_hex,
                    now,
                );
                set_item_if_active(&context.state, job.id, |item| {
                    item.resume = Some(fresh.clone());
                    item.uploaded = 0;
                });
                save_queue(&context.persist, &context.state);
                (fresh, false)
            }
        };

        let uploaded = match upload_resumable(context, job, &file_lock, resume).await {
            Ok((uploaded, final_resume)) => {
                set_item_if_active(&context.state, job.id, |item| {
                    item.resume = Some(final_resume);
                    item.uploaded = job.size;
                });
                uploaded
            }
            Err(UploadChunkError::Cancelled) => return,
            Err(UploadChunkError::FloodWait(seconds)) => {
                mark_rate_limited(&context.state, job.id, seconds);
                save_queue(&context.persist, &context.state);
                context.notifier.notify();
                return;
            }
            Err(UploadChunkError::Network) => {
                mark_network_wait(
                    &context.state,
                    &context.notifier,
                    &context.cancel_tokens,
                    &context.persist,
                    job.id,
                );
                return;
            }
            Err(UploadChunkError::Fatal(msg)) => {
                mark_failed(&context.state, job.id, msg);
                save_queue(&context.persist, &context.state);
                context.notifier.notify();
                return;
            }
        };

        if context.token.is_cancelled() {
            return;
        }

        // A manual pause can land between the upload finishing and this status
        // change. Do not revive a paused item or leave it stuck in Sending.
        if !set_item_if_active(&context.state, job.id, |item| {
            item.status = ItemStatus::Sending;
            item.uploaded = job.size;
            item.speed_bps = 0.0;
        }) {
            return;
        }
        context.notifier.notify();

        let message = compose_message(job, uploaded, video_meta, context.target.topic);
        if context.token.is_cancelled() || !context.state.read().auth.is_authenticated() {
            return;
        }

        match tokio::time::timeout(
            Duration::from_secs(60),
            context.client.send_message(context.target.peer, message),
        )
        .await
        {
            Ok(Ok(message)) => {
                let message_id = message.id();
                set_item(&context.state, job.id, |item| {
                    item.status = ItemStatus::Completed;
                    item.uploaded = item.size;
                    item.speed_bps = 0.0;
                    item.message_id = Some(message_id);
                    item.error = None;
                    item.retry_at = None;
                    item.resume = None;
                });
                save_queue(&context.persist, &context.state);
                break;
            }
            Ok(Err(error)) => {
                if context.token.is_cancelled()
                    || matches!(
                        status(&context.state, job.id),
                        Some(ItemStatus::Paused | ItemStatus::Waiting) | None
                    )
                {
                    return;
                }
                if allow_stale_retry && had_prior_progress && is_missing_parts_rpc(&error) {
                    allow_stale_retry = false;
                    set_item_if_active(&context.state, job.id, |item| {
                        item.resume = None;
                        item.uploaded = 0;
                    });
                    context.counter.store(0, Ordering::Relaxed);
                    save_queue(&context.persist, &context.state);
                    continue;
                }
                if let Some(seconds) = flood_wait(&error) {
                    mark_rate_limited(&context.state, job.id, seconds);
                } else if is_network_error(&error) {
                    mark_network_wait(
                        &context.state,
                        &context.notifier,
                        &context.cancel_tokens,
                        &context.persist,
                        job.id,
                    );
                    return;
                } else {
                    mark_failed(
                        &context.state,
                        job.id,
                        format!("Telegram rejected the message: {error}"),
                    );
                }
                save_queue(&context.persist, &context.state);
                break;
            }
            Err(_) => {
                if context.token.is_cancelled()
                    || matches!(
                        status(&context.state, job.id),
                        Some(ItemStatus::Paused | ItemStatus::Waiting) | None
                    )
                {
                    return;
                }
                mark_network_wait(
                    &context.state,
                    &context.notifier,
                    &context.cancel_tokens,
                    &context.persist,
                    job.id,
                );
                return;
            }
        }
    }
    context.notifier.notify();
}

enum UploadChunkError {
    Cancelled,
    FloodWait(u64),
    Network,
    Fatal(String),
}

fn is_missing_parts_rpc(error: &InvocationError) -> bool {
    matches!(
        error,
        InvocationError::Rpc(rpc)
            if rpc.name.contains("FILE_PART") || rpc.name == "FILE_PARTS_INVALID"
    )
}

fn next_upload_file_id() -> i64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    loop {
        let cur = NEXT.load(Ordering::Relaxed);
        let next = if cur == 0 {
            seed ^ 0x517C_C1B7_2722_0A95
        } else {
            cur.wrapping_add(1)
        };
        if NEXT
            .compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            let id = (next & (i64::MAX as u64)) as i64;
            if id != 0 {
                return id;
            }
        }
    }
}

async fn compute_file_md5(
    file_lock: &AsyncMutex<tokio::fs::File>,
    expected_size: u64,
) -> io::Result<String> {
    let mut file = file_lock.lock().await;
    let meta = file.metadata().await?;
    if meta.len() != expected_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file changed since it was queued",
        ));
    }
    file.seek(SeekFrom::Start(0)).await?;
    let mut ctx = md5::Context::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut read_total = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        read_total = read_total.saturating_add(n as u64);
        if read_total > expected_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file grew after it was queued",
            ));
        }
        ctx.consume(&buf[..n]);
    }
    if read_total != expected_size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file ended before its queued size",
        ));
    }
    file.seek(SeekFrom::Start(0)).await?;
    Ok(format!("{:x}", ctx.finalize()))
}

async fn read_part_at_offset(
    file_lock: &AsyncMutex<tokio::fs::File>,
    expected_file_size: u64,
    offset: u64,
    part_len: usize,
) -> io::Result<Vec<u8>> {
    let mut file = file_lock.lock().await;
    let actual_size = file.metadata().await?.len();
    if actual_size < expected_file_size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file ended before its queued size",
        ));
    }
    if actual_size > expected_file_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file grew after it was queued",
        ));
    }
    file.seek(SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; part_len];
    let mut read = 0usize;
    while read < part_len {
        let n = file.read(&mut buf[read..]).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "file ended before its queued size",
            ));
        }
        read += n;
    }
    Ok(buf)
}

async fn upload_resumable(
    context: &WorkerContext,
    job: &UploadJob,
    file_lock: &Arc<AsyncMutex<tokio::fs::File>>,
    initial_resume: UploadResumeState,
) -> Result<(Uploaded, UploadResumeState), UploadChunkError> {
    let initial_bytes = initial_resume.uploaded_bytes(job.size);
    context.counter.store(initial_bytes, Ordering::Relaxed);
    set_item_if_active(&context.state, job.id, |item| {
        item.uploaded = initial_bytes;
        item.resume = Some(initial_resume.clone());
    });

    let pending_parts: Arc<Vec<i32>> = Arc::new(
        (0..initial_resume.total_parts)
            .filter(|&p| !initial_resume.is_part_done(p))
            .collect(),
    );
    let resume_state = Arc::new(Mutex::new(initial_resume));
    let next_idx = Arc::new(AtomicUsize::new(0));
    let completed_since_flush = Arc::new(AtomicUsize::new(0));

    let worker_count = {
        let is_big = resume_state.lock().is_big;
        if is_big {
            UPLOAD_WORKERS.min(pending_parts.len().max(1))
        } else {
            1
        }
    };

    let mut tasks = FuturesUnordered::new();
    for _ in 0..worker_count {
        let client = context.client.clone();
        let token = context.token.clone();
        let counter = Arc::clone(&context.counter);
        let state = Arc::clone(&context.state);
        let persist = context.persist.clone();
        let file_lock = Arc::clone(file_lock);
        let pending_parts = Arc::clone(&pending_parts);
        let resume_state = Arc::clone(&resume_state);
        let next_idx = Arc::clone(&next_idx);
        let completed_since_flush = Arc::clone(&completed_since_flush);
        let job_id = job.id;
        let file_size = job.size;

        tasks.push(async move {
            loop {
                if token.is_cancelled() {
                    return Err(UploadChunkError::Cancelled);
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                let Some(&part) = pending_parts.get(idx) else {
                    return Ok(());
                };
                let (file_id, total_parts, is_big, offset, part_len) = {
                    let guard = resume_state.lock();
                    let offset = (part as u64).saturating_mul(u64::from(guard.part_size));
                    let part_len = guard.part_byte_len(part, file_size) as usize;
                    (
                        guard.file_id,
                        guard.total_parts,
                        guard.is_big,
                        offset,
                        part_len,
                    )
                };
                let bytes = read_part_at_offset(&file_lock, file_size, offset, part_len)
                    .await
                    .map_err(|e| UploadChunkError::Fatal(format!("Upload failed: {e}")))?;

                let rpc_res = tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(UploadChunkError::Cancelled),
                    res = async {
                        if is_big {
                            client
                                .invoke(&tl::functions::upload::SaveBigFilePart {
                                    file_id,
                                    file_part: part,
                                    file_total_parts: total_parts,
                                    bytes,
                                })
                                .await
                        } else {
                            client
                                .invoke(&tl::functions::upload::SaveFilePart {
                                    file_id,
                                    file_part: part,
                                    bytes,
                                })
                                .await
                        }
                    } => res,
                };

                match rpc_res {
                    Ok(true) => {
                        let (snapshot_resume, uploaded_now) = {
                            let mut guard = resume_state.lock();
                            guard.mark_part_done(part);
                            let uploaded_now = guard.uploaded_bytes(file_size);
                            (guard.clone(), uploaded_now)
                        };
                        counter.store(uploaded_now, Ordering::Relaxed);
                        if completed_since_flush.fetch_add(1, Ordering::Relaxed) % 8 == 7 {
                            set_item_if_active(&state, job_id, |item| {
                                item.resume = Some(snapshot_resume.clone());
                            });
                            save_queue(&persist, &state);
                        }
                    }
                    Ok(false) => {
                        return Err(UploadChunkError::Fatal(
                            "Telegram server failed to store uploaded data".into(),
                        ));
                    }
                    Err(err) => {
                        if token.is_cancelled() {
                            return Err(UploadChunkError::Cancelled);
                        }
                        if let Some(seconds) = flood_wait(&err) {
                            return Err(UploadChunkError::FloodWait(seconds));
                        }
                        if is_network_error(&err) {
                            return Err(UploadChunkError::Network);
                        }
                        return Err(UploadChunkError::Fatal(format!("Upload failed: {err}")));
                    }
                }
            }
        });
    }

    let mut first_err: Option<UploadChunkError> = None;
    while let Some(res) = tasks.next().await {
        if let Err(err) = res
            && first_err.is_none()
        {
            first_err = Some(err);
            // Cancel sibling part workers immediately if one worker hits an outage or fatal error.
            if !matches!(first_err, Some(UploadChunkError::Cancelled)) {
                context.token.cancel();
            }
        }
    }

    let final_resume = resume_state.lock().clone();
    let final_uploaded = final_resume.uploaded_bytes(job.size);
    context.counter.store(final_uploaded, Ordering::Relaxed);
    {
        let mut guard = context.state.write();
        if let Some(item) = guard.queue.iter_mut().find(|i| i.id == job.id) {
            item.resume = Some(final_resume.clone());
            item.uploaded = final_uploaded;
        }
    }
    save_queue(&context.persist, &context.state);

    if let Some(err) = first_err {
        return Err(err);
    }

    let name = if job.file_name.is_empty() {
        "a".to_string()
    } else {
        job.file_name.clone()
    };
    let raw = if final_resume.is_big {
        tl::types::InputFileBig {
            id: final_resume.file_id,
            parts: final_resume.total_parts,
            name,
        }
        .into()
    } else {
        tl::types::InputFile {
            id: final_resume.file_id,
            parts: final_resume.total_parts,
            name,
            md5_checksum: final_resume.md5_hex.clone().unwrap_or_default(),
        }
        .into()
    };
    Ok((Uploaded::from_raw(raw), final_resume))
}

async fn open_file(
    state: &Arc<RwLock<EngineSnapshot>>,
    id: u64,
    path: &std::path::Path,
    expected_canonical: Option<&std::path::Path>,
    expected_size: u64,
) -> Option<tokio::fs::File> {
    if !crate::path_safety::is_safe_local_path(path) {
        mark_failed(state, id, "File path is invalid or unsupported".into());
        return None;
    }
    if expected_canonical.is_none()
        && let Err(error) = crate::path_safety::ensure_existing_no_reparse_path(path)
    {
        mark_failed(state, id, format!("File is not accessible safely: {error}"));
        return None;
    }
    if let Some(parent) = path.parent()
        && let Ok(parent_meta) = tokio::fs::symlink_metadata(parent).await
        && parent_meta.file_type().is_symlink()
    {
        mark_failed(state, id, "Parent folder cannot be a symbolic link".into());
        return None;
    }
    // Probe the final component without following a reparse point. This rejects
    // a symlink/junction swapped in after the queue was built, while the actual
    // read still uses a normal handle so OneDrive placeholders can hydrate.
    // Keep the probe's file identity so the normal handle can be proven to refer
    // to the same file: otherwise a local process could swap the path between
    // the probe and the open, upload a different file, and swap it back before
    // the final symlink check.
    #[cfg(windows)]
    let probe_identity = {
        let mut probe_options = tokio::fs::OpenOptions::new();
        probe_options.read(true).custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        let probe = match probe_options.open(path).await {
            Ok(probe) => probe,
            Err(error) => {
                mark_failed(state, id, format!("Cannot open file: {error}"));
                return None;
            }
        };
        let probe_metadata = match probe.metadata().await {
            Ok(metadata) => metadata,
            Err(error) => {
                mark_failed(state, id, format!("Cannot inspect file: {error}"));
                return None;
            }
        };
        if !probe_metadata.is_file() || probe_metadata.file_type().is_symlink() {
            mark_failed(state, id, "File is no longer a regular file".into());
            return None;
        }
        let probe_std = probe.into_std().await;
        match same_file::Handle::from_file(probe_std) {
            Ok(identity) => identity,
            Err(error) => {
                mark_failed(state, id, format!("Cannot inspect file: {error}"));
                return None;
            }
        }
    };
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => {
            mark_failed(state, id, format!("Cannot open file: {error}"));
            return None;
        }
    };
    let metadata = match file.metadata().await {
        Ok(metadata) => metadata,
        Err(error) => {
            mark_failed(state, id, format!("Cannot inspect file: {error}"));
            return None;
        }
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        mark_failed(state, id, "File is no longer a regular file".into());
        return None;
    }
    if metadata.len() != expected_size {
        mark_failed(
            state,
            id,
            "File changed since it was added to the queue".into(),
        );
        return None;
    }
    // The normal handle must resolve to the exact file the reparse-point probe
    // inspected. This closes the window where a path is swapped for a different
    // regular file (or a link that is swapped back) between probe and open.
    #[cfg(windows)]
    {
        let identity = match file.try_clone().await {
            Ok(clone) => match same_file::Handle::from_file(clone.into_std().await) {
                Ok(identity) => identity,
                Err(error) => {
                    mark_failed(state, id, format!("Cannot inspect file: {error}"));
                    return None;
                }
            },
            Err(error) => {
                mark_failed(state, id, format!("Cannot inspect file: {error}"));
                return None;
            }
        };
        if identity != probe_identity {
            mark_failed(
                state,
                id,
                "File changed since it was added to the queue".into(),
            );
            return None;
        }
    }
    // Catch an intermediate directory junction or final link swapped in after queueing.
    if let Some(expected) = expected_canonical {
        match tokio::fs::canonicalize(path).await {
            Ok(actual) if actual == expected => {}
            _ => {
                mark_failed(
                    state,
                    id,
                    "File path changed since it was added to the queue".into(),
                );
                return None;
            }
        }
    }
    if let Ok(path_metadata) = tokio::fs::symlink_metadata(path).await
        && (path_metadata.file_type().is_symlink() || !path_metadata.is_file())
    {
        mark_failed(state, id, "File is no longer a regular file".into());
        return None;
    }
    Some(file)
}

fn compose_message(
    job: &UploadJob,
    uploaded: Uploaded,
    video_meta: Option<VideoMetadata>,
    target_topic: Option<i32>,
) -> InputMessage {
    let mut message = InputMessage::new();
    if !job.caption.is_empty() {
        message = match job.parse_mode {
            ParseMode::Plain => message.text(job.caption.clone()),
            ParseMode::Html => message.html(job.caption.clone()),
            ParseMode::Markdown => message.markdown(job.caption.clone()),
        };
    }

    message = match job.mode {
        UploadMode::Document => message.file(uploaded),
        UploadMode::Auto => match job.kind {
            MediaKind::Image => match job.image_format {
                ImageFormat::Photo
                    if job.size <= 10 * 1024 * 1024
                        && uploader_media::is_telegram_photo_mime(&job.mime) =>
                {
                    message.photo(uploaded)
                }
                ImageFormat::Photo | ImageFormat::Document => message.file(uploaded),
            },
            MediaKind::Video => match job.video_format {
                VideoFormat::Document => message.file(uploaded),
                VideoFormat::Video | VideoFormat::RoundNote => {
                    let round_message = job.video_format == VideoFormat::RoundNote;
                    match video_meta {
                        Some(video) => message.document(uploaded).attribute(Attribute::Video {
                            round_message,
                            supports_streaming: true,
                            duration: video.duration,
                            w: video.width as i32,
                            h: video.height as i32,
                        }),
                        // A malformed container must still upload as a plain
                        // document instead of being sent with fake 0x0 metadata.
                        None => message.file(uploaded),
                    }
                }
            },
            MediaKind::Audio => match job.audio_format {
                AudioFormat::Document => message.file(uploaded),
                AudioFormat::Audio => message.document(uploaded).attribute(Attribute::Audio {
                    duration: Duration::ZERO,
                    title: None,
                    performer: None,
                }),
                AudioFormat::VoiceNote => message.document(uploaded).attribute(Attribute::Voice {
                    duration: Duration::ZERO,
                    waveform: None,
                }),
            },
            MediaKind::Document => message.file(uploaded),
        },
    };

    message = message.silent(job.silent);
    message.reply_to(target_topic.filter(|topic| *topic > 1))
}

fn status(state: &Arc<RwLock<EngineSnapshot>>, id: u64) -> Option<ItemStatus> {
    state
        .read()
        .queue
        .iter()
        .find(|item| item.id == id)
        .map(|item| item.status)
}

fn set_item(
    state: &Arc<RwLock<EngineSnapshot>>,
    id: u64,
    update: impl FnOnce(&mut crate::types::UploadItem),
) {
    let mut state = state.write();
    if let Some(item) = state.queue.iter_mut().find(|item| item.id == id) {
        update(item);
    }
}

/// Applies a transient upload update only while this item is still the active
/// transfer. A pause may have moved it to Paused/Waiting and cancellation may
/// not have reached the worker yet.
fn set_item_if_active(
    state: &Arc<RwLock<EngineSnapshot>>,
    id: u64,
    update: impl FnOnce(&mut crate::types::UploadItem),
) -> bool {
    let mut state = state.write();
    if let Some(item) = state.queue.iter_mut().find(|item| item.id == id)
        && item.status.is_active()
    {
        update(item);
        return true;
    }
    false
}

fn mark_failed(state: &Arc<RwLock<EngineSnapshot>>, id: u64, message: String) {
    // A pause or removal may have won the race while the file was opening.
    // Never overwrite a paused item with a stale attempt's error.
    set_item_if_active(state, id, |item| {
        item.status = ItemStatus::Failed;
        item.speed_bps = 0.0;
        item.error = Some(message);
    });
}

fn mark_rate_limited(state: &Arc<RwLock<EngineSnapshot>>, id: u64, seconds: u64) {
    let until = now_unix() + seconds.clamp(1, 24 * 60 * 60);
    set_item_if_active(state, id, |item| {
        item.status = ItemStatus::RateLimited;
        item.speed_bps = 0.0;
        item.retry_at = Some(until);
        item.error = Some(format!(
            "Telegram flood limit: retrying automatically in {seconds}s"
        ));
    });
}

/// True when an invocation failed because the connection dropped rather than
/// because Telegram rejected the request.
fn is_network_error(error: &InvocationError) -> bool {
    // Treat only real connection I/O as an outage. Transport/protocol errors
    // (bad status, malformed packet, invalid DC, dropped sender) must not
    // trigger the auto-resume loop, which would otherwise retry them forever
    // because the network probe still succeeds.
    matches!(error, InvocationError::Io(_))
}

/// Marks the current file as waiting and pauses the whole queue. The network
/// monitor performs the matching automatic resume once connectivity returns.
fn mark_network_wait(
    state: &Arc<RwLock<EngineSnapshot>>,
    notifier: &Notifier,
    cancel_tokens: &Mutex<HashMap<u64, CancellationToken>>,
    persist: &PersistHandles,
    id: u64,
) {
    let ids = {
        let mut state = state.write();
        // The user may have paused or removed this file after the network
        // error was produced. Pausing is authoritative; do not switch the
        // queue into automatic-resume mode for a stale attempt.
        let still_active = state
            .queue
            .iter()
            .find(|item| item.id == id)
            .is_some_and(|item| item.status.is_active());
        if !still_active {
            return;
        }
        state.network_online = false;
        state.queue_running = false;
        state.aggregate_speed = 0.0;
        state.auto_paused = true;
        state.auto_pause_reason =
            Some("Internet connection lost. Uploads pause and resume automatically.".into());
        let mut ids = Vec::new();
        for item in &mut state.queue {
            if item.status.is_active() {
                item.status = ItemStatus::Waiting;
                item.speed_bps = 0.0;
                item.error = Some("Waiting for the internet connection to return".into());
                ids.push(item.id);
            }
        }
        ids
    };
    for item_id in ids {
        if let Some(token) = cancel_tokens.lock().get(&item_id) {
            token.cancel();
        }
    }
    save_queue(persist, state);
    notifier.notify();
}

fn flood_wait(error: &InvocationError) -> Option<u64> {
    if let InvocationError::Rpc(rpc) = error
        && rpc.name == "FLOOD_WAIT"
    {
        let seconds = rpc.value.unwrap_or(30).max(1);
        return Some(seconds as u64);
    }
    None
}

/// Updates live speed/ETA numbers, totals and flood-wait countdowns.
pub async fn progress_ticker(
    state: Arc<RwLock<EngineSnapshot>>,
    progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    notifier: Arc<Notifier>,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(250));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_tick = std::time::Instant::now();

    loop {
        interval.tick().await;
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(last_tick).as_secs_f64().max(0.05);
        last_tick = now;
        let now_epoch = now_unix();

        let mut repaint = false;
        {
            let mut state = state.write();
            let counters = progress.lock();
            let mut aggregate_speed = 0.0;
            let mut uploaded_total = 0u64;
            let mut total = 0u64;
            let mut any_active = false;
            let queue_running = state.queue_running;

            for item in state.queue.iter_mut() {
                total = total.saturating_add(item.size);

                if item.status == ItemStatus::RateLimited
                    && item.retry_at.is_some_and(|until| until <= now_epoch)
                {
                    item.status = ItemStatus::Pending;
                    item.retry_at = None;
                    item.error = None;
                    repaint = true;
                }

                if item.status.is_active() {
                    any_active = true;
                    if let Some(counter) = counters.get(&item.id) {
                        let uploaded = counter.load(Ordering::Relaxed);
                        let delta = uploaded.saturating_sub(item.uploaded) as f64;
                        item.uploaded = uploaded;
                        let instant = delta / elapsed;
                        item.speed_bps = if item.speed_bps <= 0.0 {
                            instant
                        } else {
                            item.speed_bps * 0.72 + instant * 0.28
                        };
                    }
                    aggregate_speed += item.speed_bps;
                } else {
                    item.speed_bps = 0.0;
                }

                uploaded_total = uploaded_total.saturating_add(item.uploaded.min(item.size));
            }

            state.aggregate_speed = aggregate_speed;
            state.uploaded_bytes = uploaded_total;
            state.total_bytes = total;

            if any_active || queue_running {
                repaint = true;
            }
        }

        if repaint {
            notifier.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_failures_are_network_errors() {
        for kind in [
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::TimedOut,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::NotConnected,
            io::ErrorKind::NetworkUnreachable,
            io::ErrorKind::HostUnreachable,
        ] {
            let err = InvocationError::Io(io::Error::from(kind));
            assert!(is_network_error(&err), "{kind:?}");
        }
    }

    #[test]
    fn protocol_and_file_errors_are_not_network_errors() {
        assert!(!is_network_error(&InvocationError::Dropped("test drop")));
        assert!(is_network_error(&InvocationError::Io(io::Error::from(
            io::ErrorKind::InvalidData
        ))));
        let rpc_err = InvocationError::Rpc(grammers_client::sender::RpcError::from(
            tl::types::RpcError {
                error_code: 400,
                error_message: "FILE_PARTS_INVALID".into(),
            },
        ));
        assert!(!is_network_error(&rpc_err));
        assert!(is_missing_parts_rpc(&rpc_err));
    }

    #[cfg(windows)]
    #[test]
    fn file_identity_detects_a_path_swap_between_probe_and_open() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-upload-swap-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("payload.bin");
        std::fs::write(&path, b"AAAA").unwrap();

        let probe = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
            .open(&path)
            .unwrap();
        let probe_identity = same_file::Handle::from_file(probe).unwrap();

        // A local process swaps in a different file of the same size between
        // the probe and the normal open. Their identities must differ so the
        // upload is rejected instead of sending the replacement file.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"BBBB").unwrap();
        let opened = std::fs::File::open(&path).unwrap();
        let opened_identity = same_file::Handle::from_file(opened).unwrap();
        assert_ne!(probe_identity, opened_identity);

        // Reopening the same path still matches, so ordinary uploads pass.
        let reopened = std::fs::File::open(&path).unwrap();
        let reopened_identity = same_file::Handle::from_file(reopened).unwrap();
        assert_eq!(opened_identity, reopened_identity);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_state_tracks_parts_bytes_and_read_part_at_offset_guards_size() {
        let total_size = UPLOAD_PART_SIZE as u64 * 2 + 123;
        let mut resume = UploadResumeState::new(
            42,
            UPLOAD_PART_SIZE as u32,
            3,
            false,
            Some("0123456789abcdef0123456789abcdef".into()),
            1000,
        );
        assert!(resume.is_valid_for(total_size, UPLOAD_PART_SIZE as u32, 2000));
        assert!(!resume.is_valid_for(
            total_size,
            UPLOAD_PART_SIZE as u32,
            1000 + UploadResumeState::MAX_AGE_SECS + 1
        ));
        assert_eq!(resume.uploaded_bytes(total_size), 0);

        resume.mark_part_done(0);
        resume.mark_part_done(2);
        assert!(resume.is_part_done(0));
        assert!(!resume.is_part_done(1));
        assert!(resume.is_part_done(2));
        assert_eq!(
            resume.uploaded_bytes(total_size),
            UPLOAD_PART_SIZE as u64 + 123
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-upload-parts-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("chunked.bin");
        std::fs::write(&file_path, b"hello_world").unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let file = tokio::fs::File::open(&file_path).await.unwrap();
            let lock = AsyncMutex::new(file);
            let slice = read_part_at_offset(&lock, 11, 6, 5).await.unwrap();
            assert_eq!(&slice, b"world");

            let md5 = compute_file_md5(&lock, 11).await.unwrap();
            assert_eq!(md5.len(), 32);

            let err_short = read_part_at_offset(&lock, 20, 0, 5).await.unwrap_err();
            assert_eq!(err_short.kind(), io::ErrorKind::UnexpectedEof);

            let err_grown = read_part_at_offset(&lock, 5, 0, 5).await.unwrap_err();
            assert_eq!(err_grown.kind(), io::ErrorKind::InvalidData);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
