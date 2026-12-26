//! The headless upload engine: authentication, destination discovery and the
//! serial upload queue. It has no UI dependencies and is driven by typed commands.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::media::{Document, Downloadable, Media, Photo};
use grammers_client::peer::{Peer, User};
use grammers_client::session::Session;
use grammers_client::session::types::{PeerId, PeerRef};
use grammers_client::tl;
use grammers_client::{Client, InvocationError, SenderPool, SignInError};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use uploader_media::MediaKind;

use crate::Notifier;
use crate::config::{ApiConfig, AppPaths};
use crate::download::{
    DownloadController, aligned_resume_position, deterministic_part_path,
    sanitize_download_filename,
};
use crate::natural;
use crate::path_safety::{
    clean_display_text, ensure_existing_no_reparse_path, is_safe_local_path,
    is_unsafe_invisible_or_bidi,
};
use crate::persist::{
    MAX_DOWNLOAD_ITEMS, PersistHandles, is_valid_regular_file, load_downloads,
    load_queue as load_persisted_queue, reconcile_saved_files_blocking, save_downloads, save_queue,
};
use crate::session::FileSession;
use crate::types::{
    AccountAvatar, AccountInfo, AuthState, CallDirection, CallSummary, ChatFileFilter, ChatFolder,
    ChatKind, ChatSummary, ContactSummary, DownloadItem, DownloadStatus, EngineCommand,
    EngineSnapshot, FolderIconKind, ItemStatus, NewChatKind, RemoteFileSummary, TopicSummary,
    UploadItem, UploadMode, normalize_and_validate_username, now_unix,
};
use crate::upload::{QueueController, Target, progress_ticker};

const MAX_FILE_SIZE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_CAPTION_CHARS: usize = 1024;
const MAX_QUEUE_ITEMS: usize = 5000;
const MAX_CHAT_FILES: usize = 10_000;
const MAX_CACHED_REMOTE_MEDIA: usize = 512;
const MAX_DIALOGS: usize = 5000;
const MAX_SCANNED_DIALOGS: usize = 20_000;
const MAX_WALK_ENTRIES: usize = 50_000;

/// Cheap cloneable surface handed to the UI thread.
#[derive(Clone)]
pub struct EngineHandle {
    state: Arc<RwLock<EngineSnapshot>>,
    notifier: Arc<Notifier>,
    commands: mpsc::UnboundedSender<EngineCommand>,
}

impl EngineHandle {
    pub fn revision(&self) -> u64 {
        self.notifier.revision()
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        self.state.read().clone()
    }

    /// Sends a command. Returns false once the engine task has stopped.
    pub fn send(&self, command: EngineCommand) -> bool {
        self.commands.send(command).is_ok()
    }

    /// Lets the engine ask egui to repaint when a background task changes state.
    pub fn set_repaint_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.notifier.set(callback);
    }
}

enum InternalEvent {
    RunnerEnded(u64),
    NetworkRestored,
    ChatCreated {
        request_id: u64,
        account_id: Option<i64>,
        kind: NewChatKind,
        display_title: String,
        created_id: Option<i64>,
        found_id: Option<i64>,
        chats: Option<Vec<(ChatSummary, PeerRef)>>,
        folders: Vec<ChatFolder>,
    },
    ChatCreateError {
        request_id: u64,
        message: String,
    },
}

#[derive(Clone, Default)]
struct ChatFilesCursor {
    key: Option<(i64, Option<i32>, ChatFileFilter, String)>,
    offsets: [i32; 3],
    exhausted: [bool; 3],
}

struct Engine {
    state: Arc<RwLock<EngineSnapshot>>,
    notifier: Arc<Notifier>,
    paths: AppPaths,
    config: ApiConfig,
    client: Option<Client>,
    client_slot: Arc<Mutex<Option<Client>>>,
    target_slot: Arc<Mutex<Option<Target>>>,
    session: Option<Arc<FileSession>>,
    session_slot: Arc<Mutex<Option<Arc<FileSession>>>>,
    runner_task: Option<tokio::task::JoinHandle<()>>,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
    connection_gen: u64,
    needs_reconnect: bool,
    last_reconnect_at: Option<Instant>,
    self_peer: Option<PeerRef>,
    last_account_id: Option<i64>,
    /// Account that owns the persisted upload queue. It can differ from
    /// `last_account_id` after a restart with a different session.
    queue_account: Option<i64>,
    downloads_account: Option<i64>,
    persist: PersistHandles,
    account_switched: bool,
    peer_refs: Arc<Mutex<HashMap<i64, PeerRef>>>,
    contact_peer_refs: Arc<Mutex<HashMap<i64, PeerRef>>>,
    call_peer_refs: Arc<Mutex<HashMap<i64, PeerRef>>>,
    login_token: Option<LoginToken>,
    password_token: Option<PasswordToken>,
    next_id: u64,
    next_download_id: u64,
    chat_files_cursor: Arc<Mutex<ChatFilesCursor>>,
    chat_files_request_id: Arc<AtomicU64>,
    global_search_request_id: Arc<AtomicU64>,
    cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    wake: Arc<Notify>,
    remote_media: Arc<Mutex<HashMap<(i64, i32), Media>>>,
    download_cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    download_progress: Arc<Mutex<HashMap<u64, Arc<AtomicU64>>>>,
    download_wake: Arc<Notify>,
}

impl Engine {
    fn start(paths: AppPaths) -> EngineHandle {
        let persist = PersistHandles::new(paths.clone());
        let (config, config_corrupt) = paths.load_config_checked();
        let (queue, next_id, queue_account, queue_corrupt) = load_queue(&paths);
        let loaded_downloads = load_downloads(&paths);
        *persist.account_owner.lock() = queue_account.or(loaded_downloads.account_id);
        *persist.saved_catalog.lock() = loaded_downloads.catalog.clone();
        let total_bytes = queue.iter().map(|item| item.size).sum();
        let uploaded_bytes = queue.iter().map(|item| item.uploaded.min(item.size)).sum();

        let mut snapshot = EngineSnapshot {
            api_id: config.api_id,
            api_hash_set: config.is_complete(),
            downloads: loaded_downloads.items,
            download_dir: loaded_downloads.download_dir,
            saved_files: Arc::new(loaded_downloads.catalog),
            queue,
            total_bytes,
            uploaded_bytes,
            ..EngineSnapshot::default()
        };
        if config_corrupt {
            snapshot.last_error = Some(
                "Saved API credentials could not be read or decrypted. Please enter them again."
                    .into(),
            );
        } else if queue_corrupt {
            snapshot.last_error =
                Some("Saved upload queue could not be verified and was cleared for safety.".into());
        } else if loaded_downloads.corrupt {
            snapshot.last_error = Some(
                "Saved download history could not be verified and was cleared for safety.".into(),
            );
        }
        if !config.is_complete() {
            snapshot.auth = AuthState::NeedsCredentials;
            snapshot.connection = "Setup required".into();
        }

        let state = Arc::new(RwLock::new(snapshot));
        let notifier = Arc::new(Notifier::default());
        let client_slot = Arc::new(Mutex::new(None));
        let target_slot = Arc::new(Mutex::new(None));
        let session_slot = Arc::new(Mutex::new(None));
        let peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let contact_peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let call_peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let cancel_tokens = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(Mutex::new(HashMap::new()));
        let wake = Arc::new(Notify::new());
        let remote_media = Arc::new(Mutex::new(HashMap::new()));
        let download_cancel_tokens = Arc::new(Mutex::new(HashMap::new()));
        let download_progress = Arc::new(Mutex::new(HashMap::new()));
        let download_wake = Arc::new(Notify::new());
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();

        tokio::spawn(progress_ticker(
            Arc::clone(&state),
            Arc::clone(&progress),
            Arc::clone(&notifier),
        ));

        tokio::spawn(network_monitor(
            Arc::clone(&state),
            Arc::clone(&notifier),
            Arc::clone(&wake),
            Arc::clone(&download_wake),
            Arc::clone(&cancel_tokens),
            Arc::clone(&download_cancel_tokens),
            Arc::clone(&target_slot),
            Arc::clone(&session_slot),
            persist.clone(),
            internal_tx.clone(),
        ));

        tokio::spawn(
            QueueController {
                state: Arc::clone(&state),
                notifier: Arc::clone(&notifier),
                client: Arc::clone(&client_slot),
                target: Arc::clone(&target_slot),
                cancel_tokens: Arc::clone(&cancel_tokens),
                progress: Arc::clone(&progress),
                wake: Arc::clone(&wake),
                persist: persist.clone(),
            }
            .run(),
        );

        tokio::spawn(
            DownloadController {
                state: Arc::clone(&state),
                notifier: Arc::clone(&notifier),
                client: Arc::clone(&client_slot),
                peer_refs: Arc::clone(&peer_refs),
                media_cache: Arc::clone(&remote_media),
                cancel_tokens: Arc::clone(&download_cancel_tokens),
                progress: Arc::clone(&download_progress),
                wake: Arc::clone(&download_wake),
                persist: persist.clone(),
            }
            .run(),
        );

        let engine = Engine {
            state: Arc::clone(&state),
            notifier: Arc::clone(&notifier),
            paths,
            config,
            client: None,
            client_slot,
            target_slot,
            session: None,
            session_slot,
            runner_task: None,
            internal_tx,
            connection_gen: 0,
            needs_reconnect: false,
            last_reconnect_at: None,
            self_peer: None,
            last_account_id: None,
            queue_account,
            downloads_account: loaded_downloads.account_id,
            persist,
            account_switched: false,
            peer_refs,
            contact_peer_refs,
            call_peer_refs,
            login_token: None,
            password_token: None,
            next_id,
            next_download_id: loaded_downloads.next_id,
            chat_files_cursor: Arc::new(Mutex::new(ChatFilesCursor::default())),
            chat_files_request_id: Arc::new(AtomicU64::new(0)),
            global_search_request_id: Arc::new(AtomicU64::new(0)),
            cancel_tokens,
            progress,
            wake,
            remote_media,
            download_cancel_tokens,
            download_progress,
            download_wake,
        };

        tokio::spawn(async move { engine.run(command_rx, internal_rx).await });

        EngineHandle {
            state,
            notifier,
            commands: command_tx,
        }
    }

    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<EngineCommand>,
        mut internal_rx: mpsc::UnboundedReceiver<InternalEvent>,
    ) {
        self.bootstrap().await;
        loop {
            tokio::select! {
                cmd = commands.recv() => {
                    let Some(command) = cmd else {
                        break;
                    };
                    self.handle(command).await;
                }
                evt = internal_rx.recv() => {
                    if let Some(evt) = evt {
                        self.handle_internal(evt).await;
                    }
                }
            }
        }
        self.persist();
        if let Some(session) = &self.session {
            let _ = session.force_save();
        }
    }

    async fn handle_internal(&mut self, event: InternalEvent) {
        match event {
            InternalEvent::RunnerEnded(conn_gen) => {
                if conn_gen != self.connection_gen {
                    return;
                }
                self.disconnect();
                self.needs_reconnect = true;
                let can_retry_now = self.state.read().network_online
                    && self.config.is_complete()
                    && self
                        .last_reconnect_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                if can_retry_now {
                    self.last_reconnect_at = Some(Instant::now());
                    self.bootstrap().await;
                } else {
                    let mut cancel_ids = Vec::new();
                    let mut dl_cancel_ids = Vec::new();
                    let is_online = {
                        let mut state = self.state.write();
                        state.connection = if state.network_online {
                            "Reconnecting".into()
                        } else {
                            "Offline".into()
                        };
                        if state.auth.is_authenticated() {
                            state.queue_running = false;
                            state.auto_paused = true;
                            state.auto_pause_reason = Some(
                                "Telegram connection closed. Reconnecting automatically.".into(),
                            );
                            state.aggregate_speed = 0.0;
                            for item in &mut state.queue {
                                if item.status.is_active() {
                                    item.status = ItemStatus::Waiting;
                                    item.speed_bps = 0.0;
                                    item.error =
                                        Some("Waiting for Telegram connection to recover".into());
                                    cancel_ids.push(item.id);
                                }
                            }
                            for item in &mut state.downloads {
                                if item.status == DownloadStatus::Downloading {
                                    item.status = DownloadStatus::Waiting;
                                    item.speed_bps = 0.0;
                                    item.error =
                                        Some("Waiting for Telegram connection to recover".into());
                                    dl_cancel_ids.push(item.id);
                                }
                            }
                        }
                        state.network_online
                    };
                    for id in cancel_ids {
                        if let Some(token) = self.cancel_tokens.lock().get(&id) {
                            token.cancel();
                        }
                    }
                    for id in dl_cancel_ids {
                        if let Some(token) = self.download_cancel_tokens.lock().get(&id) {
                            token.cancel();
                        }
                    }
                    self.persist();
                    self.notify();
                    // If we are already online but rate-limited by the 5s cooldown,
                    // schedule a delayed reconnect so we never stall waiting for a network flap.
                    if is_online && self.config.is_complete() {
                        let internal_tx = self.internal_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            let _ = internal_tx.send(InternalEvent::NetworkRestored);
                        });
                    }
                }
            }
            InternalEvent::NetworkRestored => {
                if !self.needs_reconnect || !self.config.is_complete() {
                    return;
                }
                let auth = self.state.read().auth.clone();
                if self.client.is_some()
                    && (auth.is_authenticated()
                        || matches!(
                            auth,
                            AuthState::AwaitingCode | AuthState::AwaitingPassword { .. }
                        ))
                {
                    return;
                }
                if self
                    .last_reconnect_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                {
                    let internal_tx = self.internal_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        let _ = internal_tx.send(InternalEvent::NetworkRestored);
                    });
                    return;
                }
                self.last_reconnect_at = Some(Instant::now());
                self.bootstrap().await;
            }
            InternalEvent::ChatCreated {
                request_id,
                account_id,
                kind,
                display_title,
                created_id,
                found_id,
                chats,
                folders,
            } => {
                let still_active = {
                    let state = self.state.read();
                    state.create_chat_request == request_id
                        && state.auth.is_authenticated()
                        && state.account.as_ref().map(|account| account.id) == account_id
                };
                if !still_active {
                    return;
                }
                if let Some(chats) = chats {
                    install_dialogs(
                        &self.state,
                        &self.peer_refs,
                        &self.contact_peer_refs,
                        &self.call_peer_refs,
                        &self.target_slot,
                        chats,
                        folders,
                        account_id,
                    );
                }
                if let Some(id) = found_id {
                    {
                        let mut state = self.state.write();
                        state.creating_chat = false;
                        state.create_chat_done = true;
                        state.create_chat_error = None;
                        state.created_chat_id = Some(id);
                    }
                    self.select_target(id).await;
                    self.state
                        .write()
                        .set_notice(format!("{} created: {display_title}", kind.label()), false);
                    self.notify();
                } else {
                    {
                        let mut state = self.state.write();
                        state.creating_chat = false;
                        state.create_chat_done = true;
                        state.chats_loading = false;
                        state.created_chat_id = created_id;
                        state.create_chat_error = None;
                        state.set_notice(
                            format!(
                                "{} created: {display_title}. Refresh destinations if it is not listed yet.",
                                kind.label()
                            ),
                            false,
                        );
                    }
                    self.notify();
                }
            }
            InternalEvent::ChatCreateError {
                request_id,
                message,
            } => {
                if self.state.read().create_chat_request == request_id {
                    let mut state = self.state.write();
                    state.creating_chat = false;
                    state.create_chat_done = false;
                    state.chats_loading = false;
                    state.create_chat_error = Some(message);
                    drop(state);
                    self.notify();
                }
            }
        }
    }

    async fn bootstrap(&mut self) {
        if !self.config.is_complete() {
            self.state.write().auth = AuthState::NeedsCredentials;
            self.notify();
            return;
        }

        {
            let mut state = self.state.write();
            state.connection = "Connecting".into();
            state.auth = AuthState::Connecting;
        }
        self.notify();

        if let Err(error) = self.connect().await {
            let mut state = self.state.write();
            state.connection = "Offline".into();
            state.auth = AuthState::LoggedOut;
            state.last_error = Some(error);
            drop(state);
            self.notify();
            return;
        }

        self.check_authorization().await;
    }

    async fn connect(&mut self) -> Result<(), String> {
        self.disconnect();
        let allow_plaintext = !self.paths.has_encrypted_state_excluding_session();
        let session = Arc::new(
            FileSession::open_with_policy(&self.paths.session, allow_plaintext)
                .map_err(|error| error.to_string())?,
        );
        let pool = SenderPool::new(Arc::clone(&session), self.config.api_id);
        let SenderPool {
            runner,
            handle,
            updates,
        } = pool;
        drop(updates);
        let client = Client::new(handle);
        self.connection_gen = self.connection_gen.wrapping_add(1);
        let conn_gen = self.connection_gen;
        let internal_tx = self.internal_tx.clone();
        let task = tokio::spawn(async move {
            runner.run().await;
            let _ = internal_tx.send(InternalEvent::RunnerEnded(conn_gen));
        });

        self.session_slot.lock().replace(Arc::clone(&session));
        self.session = Some(session);
        self.client = Some(client.clone());
        self.client_slot.lock().replace(client);
        self.runner_task = Some(task);
        Ok(())
    }

    fn disconnect(&mut self) {
        self.connection_gen = self.connection_gen.wrapping_add(1);
        self.session_slot.lock().take();
        // Retire the old file session before opening or deleting session.json.
        // A late update from its runner must not overwrite the replacement file.
        if let Some(session) = self.session.take() {
            let _ = session.disable();
        }
        self.client = None;
        self.client_slot.lock().take();
        if let Some(task) = self.runner_task.take() {
            task.abort();
        }
    }

    async fn check_authorization(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        match client.is_authorized().await {
            Ok(true) => match client.get_me().await {
                Ok(user) => {
                    self.needs_reconnect = false;
                    self.adopt_user(&user).await;
                    self.signed_in();
                }
                Err(error) => {
                    self.needs_reconnect = true;
                    if self.paths.session.exists() {
                        let mut state = self.state.write();
                        state.connection = "Offline".into();
                        state.last_error = Some(format!("Could not load your account: {error}"));
                        drop(state);
                        self.notify();
                    } else {
                        self.fail(format!("Could not load your account: {error}"), true);
                    }
                }
            },
            Ok(false) => {
                self.needs_reconnect = false;
                {
                    let mut state = self.state.write();
                    state.auth = AuthState::LoggedOut;
                    state.connection = "Online".into();
                    state.account = None;
                    state.chats.clear();
                    state.folders.clear();
                    state.contacts.clear();
                    state.calls.clear();
                    state.chats_loading = false;
                    state.contacts_loading = false;
                    state.calls_loading = false;
                    state.selected_chat = None;
                    state.selected_topic = None;
                    state.topics.clear();
                    state.created_chat_id = None;
                }
                self.target_slot.lock().take();
                self.peer_refs.lock().clear();
                self.contact_peer_refs.lock().clear();
                self.call_peer_refs.lock().clear();
                self.notify();
            }
            Err(error) => {
                self.needs_reconnect = true;
                if self.paths.session.exists() {
                    let mut state = self.state.write();
                    state.connection = "Offline".into();
                    state.auth = AuthState::Connecting;
                    state.last_error = Some(format!("Telegram is unreachable: {error}"));
                    drop(state);
                    self.notify();
                } else {
                    self.fail(format!("Telegram is unreachable: {error}"), true);
                }
            }
        }
    }

    async fn adopt_user(&mut self, user: &User) {
        let account = account_from_user(user);
        let prev_account_id = self.last_account_id;
        // The queue and download history survive restarts. Their owner is persisted
        // separately from the session, so a session that now belongs to another
        // Telegram account must not inherit transfers queued by the previous account.
        let clear_previous =
            should_clear_previous_account(prev_account_id, self.queue_account, account.id)
                || should_clear_previous_account(
                    prev_account_id,
                    self.downloads_account,
                    account.id,
                );
        let same_account_reconnect = !clear_previous
            && prev_account_id == Some(account.id)
            && self
                .state
                .read()
                .account
                .as_ref()
                .is_some_and(|existing| existing.id == account.id);
        let owner_was_unrecorded = self.queue_account.is_none() || self.downloads_account.is_none();
        self.last_account_id = Some(account.id);
        self.queue_account = Some(account.id);
        self.downloads_account = Some(account.id);
        *self.persist.account_owner.lock() = Some(account.id);
        self.account_switched = clear_previous;

        let self_peer = match user.to_ref().await {
            Ok(Some(peer)) => Some(peer),
            _ => Some(PeerRef {
                id: user.id(),
                auth: grammers_session::types::PeerAuth::default(),
            }),
        };
        self.self_peer = self_peer;

        // Authentication may have changed hands (remote sign-out followed by a
        // different login). Never keep a destination, cached peer or queued
        // files from a previous or unknown account; keep them only when
        // reconnecting the same active in-process account.
        if !same_account_reconnect {
            self.target_slot.lock().take();
            self.peer_refs.lock().clear();
            self.contact_peer_refs.lock().clear();
            self.call_peer_refs.lock().clear();
            *self.chat_files_cursor.lock() = ChatFilesCursor::default();
            self.chat_files_request_id.fetch_add(1, Ordering::Relaxed);
            self.global_search_request_id
                .fetch_add(1, Ordering::Relaxed);
        }
        let mut persist_owner = false;
        {
            let mut state = self.state.write();
            state.account = Some(account.clone());
            state.profile_updating = false;
            state.profile_error = None;
            if !same_account_reconnect {
                state.chats.clear();
                state.folders.clear();
                state.contacts.clear();
                state.contacts_loading = false;
                state.contacts_error = None;
                state.calls.clear();
                state.calls_loading = false;
                state.calls_error = None;
                state.chats_loading = false;
                state.chats_error = None;
                state.selected_chat = None;
                state.selected_topic = None;
                state.topics.clear();
                state.chat_files.clear();
                state.chat_files_chat = None;
                state.chat_files_topic = None;
                state.chat_files_loading = false;
                state.chat_files_has_more = false;
                state.chat_files_error = None;
                state.created_chat_id = None;
                state.creating_chat = false;
                state.create_chat_done = false;
                state.create_chat_error = None;
            }
            if clear_previous {
                state.account_avatar = None;
                state.queue.clear();
                state.downloads.clear();
                state.saved_files = Arc::new(HashMap::new());
                state.total_bytes = 0;
                state.uploaded_bytes = 0;
                state.aggregate_speed = 0.0;
                state.queue_running = false;
                state.auto_paused = false;
                state.auto_pause_reason = None;
            } else if owner_was_unrecorded
                && (!state.queue.is_empty()
                    || !state.downloads.is_empty()
                    || !state.saved_files.is_empty())
            {
                // Upgrade an older persisted file by recording its owner on first
                // successful sign-in, before it can outlive this session.
                persist_owner = true;
            }
        }
        if let Some(photo) = user.photo() {
            let need_fetch = self
                .state
                .read()
                .account_avatar
                .as_ref()
                .is_none_or(|a| a.id != photo.photo_id);
            if need_fetch {
                self.spawn_fetch_self_avatar(account.id, photo.photo_id, photo.dc_id);
            }
        } else {
            self.state.write().account_avatar = None;
        }
        if clear_previous {
            self.persist.saved_catalog.lock().clear();
            self.remote_media.lock().clear();
            let mut tokens = self.cancel_tokens.lock();
            for token in tokens.values() {
                token.cancel();
            }
            tokens.clear();
            self.progress.lock().clear();
            let mut dl_tokens = self.download_cancel_tokens.lock();
            for token in dl_tokens.values() {
                token.cancel();
            }
            dl_tokens.clear();
            self.download_progress.lock().clear();
        } else if !same_account_reconnect {
            self.remote_media.lock().clear();
        }
        if clear_previous || persist_owner {
            self.persist();
        }
    }

    fn signed_in(&mut self) {
        let account_switched = self.account_switched;
        self.account_switched = false;
        let (resume_uploads, resume_downloads) = {
            let mut state = self.state.write();
            state.auth = AuthState::Authenticated;
            state.connection = "Online".into();
            state.last_error = None;
            state.chats_error = None;
            state.set_notice(
                if account_switched {
                    "Signed in to a different account. The previous queue and destination were cleared."
                } else {
                    "Signed in to Telegram"
                },
                false,
            );
            let mut wake_uploads = false;
            if !account_switched && state.auto_paused {
                for item in &mut state.queue {
                    if item.status == ItemStatus::Waiting {
                        item.status = ItemStatus::Pending;
                        item.speed_bps = 0.0;
                        item.error = None;
                        item.retry_at = None;
                    }
                }
                state.auto_paused = false;
                state.auto_pause_reason = None;
                let has_work = state.queue.iter().any(|item| {
                    matches!(item.status, ItemStatus::Pending | ItemStatus::RateLimited)
                });
                if has_work && self.target_slot.lock().is_some() {
                    state.queue_running = true;
                    wake_uploads = true;
                }
            }
            let mut wake_downloads = false;
            if !account_switched {
                for dl in &mut state.downloads {
                    if dl.status == DownloadStatus::Waiting {
                        dl.status = DownloadStatus::Queued;
                        dl.speed_bps = 0.0;
                        dl.error = None;
                        wake_downloads = true;
                    }
                }
                wake_downloads |= state
                    .downloads
                    .iter()
                    .any(|dl| dl.status == DownloadStatus::Queued);
            }
            (wake_uploads, wake_downloads)
        };
        self.notify();
        self.spawn_dialog_refresh();
        self.spawn_contacts_refresh();
        self.spawn_reconcile_saved_files();
        if resume_uploads {
            self.wake.notify_one();
        }
        if resume_downloads {
            self.download_wake.notify_one();
        }
        if let Some(session) = &self.session {
            let _ = session.force_save();
        }
    }

    fn spawn_dialog_refresh(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let account_id = {
            let state = self.state.read();
            if !state.auth.is_authenticated() {
                return;
            }
            let Some(account) = &state.account else {
                return;
            };
            account.id
        };
        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let peer_refs = Arc::clone(&self.peer_refs);
        let contact_peer_refs = Arc::clone(&self.contact_peer_refs);
        let call_peer_refs = Arc::clone(&self.call_peer_refs);
        let target_slot = Arc::clone(&self.target_slot);
        let download_wake = Arc::clone(&self.download_wake);
        let self_peer = self.self_peer;
        tokio::spawn(async move {
            {
                let mut state = state.write();
                if !state.auth.is_authenticated()
                    || state.account.as_ref().map(|account| account.id) != Some(account_id)
                {
                    return;
                }
                state.chats_loading = true;
            }
            notifier.notify();
            match gather_dialogs(&client, self_peer).await {
                Ok((chats, folders)) => {
                    install_dialogs(
                        &state,
                        &peer_refs,
                        &contact_peer_refs,
                        &call_peer_refs,
                        &target_slot,
                        chats,
                        folders,
                        Some(account_id),
                    );
                }
                Err(error) => {
                    let mut state = state.write();
                    if state.auth.is_authenticated()
                        && state.account.as_ref().map(|account| account.id) == Some(account_id)
                    {
                        state.chats_loading = false;
                        state.chats_error = Some(error);
                    }
                }
            }
            download_wake.notify_one();
            notifier.notify();
        });
    }

    fn spawn_contacts_refresh(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let account_id = {
            let state = self.state.read();
            if !state.auth.is_authenticated() {
                return;
            }
            let Some(account) = &state.account else {
                return;
            };
            account.id
        };
        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let peer_refs = Arc::clone(&self.peer_refs);
        let contact_peer_refs = Arc::clone(&self.contact_peer_refs);
        let download_wake = Arc::clone(&self.download_wake);
        tokio::spawn(async move {
            {
                let mut state = state.write();
                if !state.auth.is_authenticated()
                    || state.account.as_ref().map(|account| account.id) != Some(account_id)
                {
                    return;
                }
                state.contacts_loading = true;
                state.contacts_error = None;
            }
            notifier.notify();
            match gather_contacts(&client).await {
                Ok(entries) => {
                    install_contacts(
                        &state,
                        &peer_refs,
                        &contact_peer_refs,
                        entries,
                        Some(account_id),
                    );
                }
                Err(error) => {
                    let mut state = state.write();
                    if state.auth.is_authenticated()
                        && state.account.as_ref().map(|account| account.id) == Some(account_id)
                    {
                        state.contacts_loading = false;
                        state.contacts_error = Some(error);
                    }
                }
            }
            download_wake.notify_one();
            notifier.notify();
        });
    }

    fn spawn_calls_refresh(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let account_id = {
            let state = self.state.read();
            if !state.auth.is_authenticated() {
                return;
            }
            let Some(account) = &state.account else {
                return;
            };
            account.id
        };
        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let peer_refs = Arc::clone(&self.peer_refs);
        let call_peer_refs = Arc::clone(&self.call_peer_refs);
        let download_wake = Arc::clone(&self.download_wake);
        tokio::spawn(async move {
            {
                let mut state = state.write();
                if !state.auth.is_authenticated()
                    || state.account.as_ref().map(|account| account.id) != Some(account_id)
                {
                    return;
                }
                state.calls_loading = true;
                state.calls_error = None;
            }
            notifier.notify();
            match gather_calls(&client).await {
                Ok((calls, call_refs)) => {
                    install_calls(
                        &state,
                        &peer_refs,
                        &call_peer_refs,
                        calls,
                        call_refs,
                        Some(account_id),
                    );
                }
                Err(error) => {
                    let mut state = state.write();
                    if state.auth.is_authenticated()
                        && state.account.as_ref().map(|account| account.id) == Some(account_id)
                    {
                        state.calls_loading = false;
                        state.calls_error = Some(error);
                    }
                }
            }
            download_wake.notify_one();
            notifier.notify();
        });
    }

    /// Creates a supergroup or broadcast channel owned by the signed-in account,
    /// refreshes the destination list and selects the new chat without blocking
    /// the engine command loop.
    async fn create_chat(&mut self, kind: NewChatKind, title: String, about: String) {
        let request_id = {
            let mut state = self.state.write();
            state.create_chat_request = state.create_chat_request.wrapping_add(1);
            state.create_chat_done = false;
            state.create_chat_error = None;
            state.create_chat_request
        };
        let title = title.trim().to_string();
        let about = about.trim().to_string();
        if title.is_empty() {
            self.set_create_error("Enter a name for the new destination");
            return;
        }
        if title.chars().count() > 128 {
            self.set_create_error("Names can be at most 128 characters");
            return;
        }
        if about.chars().count() > 255 {
            self.set_create_error("Descriptions can be at most 255 characters");
            return;
        }
        if !self.state.read().auth.is_authenticated() {
            self.set_create_error("Sign in before creating a destination");
            return;
        }
        let Some(client) = self.client.clone() else {
            self.set_create_error("Connect to Telegram first");
            return;
        };
        let account_id = self.state.read().account.as_ref().map(|account| account.id);
        let existing_ids: HashSet<i64> =
            self.state.read().chats.iter().map(|chat| chat.id).collect();

        {
            let mut state = self.state.write();
            state.creating_chat = true;
            state.create_chat_done = false;
            state.create_chat_error = None;
            state.created_chat_id = None;
            state.chats_loading = true;
            state.last_error = None;
            state.clear_notice();
        }
        self.notify();

        let self_peer = self.self_peer;
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let request = tl::functions::channels::CreateChannel {
                broadcast: kind == NewChatKind::Channel,
                megagroup: kind == NewChatKind::Group,
                for_import: false,
                forum: false,
                title: title.clone(),
                about,
                geo_point: None,
                address: None,
                ttl_period: None,
            };
            let updates = match client.invoke(&request).await {
                Ok(updates) => updates,
                Err(error) => {
                    let _ = internal_tx.send(InternalEvent::ChatCreateError {
                        request_id,
                        message: format!("Telegram could not create it: {error}"),
                    });
                    return;
                }
            };
            let created_id = created_channel_id(&updates).filter(|id| !existing_ids.contains(id));
            let display_title = clean_display_text(&title);

            // Telegram sometimes returns the new channel in the update before it shows
            // up in the dialog list. Retry briefly so the sidebar can select it at once.
            let mut last_result = None;
            for attempt in 0..4 {
                match gather_dialogs(&client, self_peer).await {
                    Ok((chats, folders)) => {
                        let kind_matches = |chat: &ChatSummary| {
                            matches!(
                                (kind, chat.kind),
                                (NewChatKind::Group, ChatKind::Group)
                                    | (NewChatKind::Channel, ChatKind::Channel)
                            )
                        };
                        let found_id = created_id.and_then(|id| {
                            chats
                                .iter()
                                .find(|(chat, _)| chat.id == id && kind_matches(chat))
                                .map(|(chat, _)| chat.id)
                        });
                        if let Some(id) = found_id {
                            let _ = internal_tx.send(InternalEvent::ChatCreated {
                                request_id,
                                account_id,
                                kind,
                                display_title,
                                created_id,
                                found_id: Some(id),
                                chats: Some(chats),
                                folders,
                            });
                            return;
                        }
                        last_result = Some((chats, folders));
                        if attempt < 3 {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                        }
                    }
                    Err(_) => {
                        if attempt < 3 {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                        }
                    }
                }
            }

            let (chats, folders) = match last_result {
                Some((chats, folders)) => (Some(chats), folders),
                None => (None, Vec::new()),
            };
            let _ = internal_tx.send(InternalEvent::ChatCreated {
                request_id,
                account_id,
                kind,
                display_title,
                created_id,
                found_id: None,
                chats,
                folders,
            });
        });
    }

    fn set_create_error(&mut self, message: impl Into<String>) {
        {
            let mut state = self.state.write();
            state.creating_chat = false;
            state.create_chat_done = false;
            state.create_chat_error = Some(message.into());
        }
        self.notify();
    }
    async fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::ConfigureApi { api_id, api_hash } => {
                self.configure_api(api_id, api_hash).await;
            }
            EngineCommand::RequestLoginCode { phone } => self.request_code(phone).await,
            EngineCommand::SubmitLoginCode { code } => self.submit_code(code).await,
            EngineCommand::SubmitTwoFactorPassword { password } => {
                self.submit_password(password).await;
            }
            EngineCommand::Logout => self.logout().await,
            EngineCommand::UpdateUsername { username } => self.update_username(username),
            EngineCommand::UploadProfilePhoto { path } => self.upload_profile_photo(path),
            EngineCommand::RefreshDialogs => {
                if self.client.is_some() {
                    self.spawn_dialog_refresh();
                } else {
                    self.set_error("Connect to Telegram first");
                }
            }
            EngineCommand::RefreshContacts => {
                if self.client.is_some() {
                    self.spawn_contacts_refresh();
                } else {
                    self.set_error("Connect to Telegram first");
                }
            }
            EngineCommand::RefreshCalls => {
                if self.client.is_some() {
                    self.spawn_calls_refresh();
                } else {
                    self.set_error("Connect to Telegram first");
                }
            }
            EngineCommand::CreateChat { kind, title, about } => {
                self.create_chat(kind, title, about).await;
            }
            EngineCommand::SelectTarget { chat_id } => self.select_target(chat_id).await,
            EngineCommand::SelectTopic { topic_id } => self.select_topic(topic_id),
            EngineCommand::LoadChatFiles {
                chat_id,
                topic_id,
                filter,
                query,
                reset,
            } => {
                self.load_chat_files(chat_id, topic_id, filter, query, reset);
            }
            EngineCommand::SearchAllFiles { query, filter } => {
                self.search_all_files(query, filter);
            }
            EngineCommand::DownloadFile {
                chat_id,
                message_id,
            } => self.download_file(chat_id, message_id),
            EngineCommand::DownloadAllVisibleFiles => self.download_all_visible(),
            EngineCommand::PauseDownload { download_id } => self.pause_download(download_id),
            EngineCommand::ResumeDownload { download_id } => self.resume_download(download_id),
            EngineCommand::RemoveDownload { download_id } => self.remove_download(download_id),
            EngineCommand::ClearCompletedDownloads => self.clear_completed_downloads(),
            EngineCommand::SetDownloadDir { path } => self.set_download_dir(path),
            EngineCommand::EnqueuePaths { paths, mode } => self.enqueue(paths, mode).await,
            EngineCommand::SetCaption { item_id, caption } => {
                self.set_caption(item_id, caption);
            }
            EngineCommand::SetParseMode { parse_mode } => {
                self.state.write().settings.parse_mode = parse_mode;
                self.notify();
            }
            EngineCommand::SetMode { item_id, mode } => self.set_mode(item_id, mode),
            EngineCommand::SetImageFormat { format } => {
                self.state.write().settings.image_format = format;
                self.notify();
            }
            EngineCommand::SetVideoFormat { format } => {
                self.state.write().settings.video_format = format;
                self.notify();
            }
            EngineCommand::SetAudioFormat { format } => {
                self.state.write().settings.audio_format = format;
                self.notify();
            }
            EngineCommand::SetSilent { silent } => {
                self.state.write().settings.silent = silent;
                self.notify();
            }
            EngineCommand::SetConcurrency { max_concurrent: _ } => {
                // Serial delivery is always enforced; keep concurrency fixed at 1.
                self.state.write().settings.concurrency = 1;
                self.wake.notify_one();
                self.notify();
            }
            EngineCommand::StartQueue => self.start_queue(),
            EngineCommand::PauseAll => self.pause_all(),
            EngineCommand::PauseItem { item_id } => self.pause_item(item_id),
            EngineCommand::ResumeItem { item_id } => self.resume_item(item_id),
            EngineCommand::RetryItem { item_id } => self.resume_item(item_id),
            EngineCommand::RemoveItem { item_id } => self.remove_item(item_id),
            EngineCommand::ClearCompleted => self.clear_completed(),
            EngineCommand::ClearQueue => self.clear_queue(),
            EngineCommand::MoveItem { item_id, delta } => self.move_item(item_id, delta),
            EngineCommand::DismissError => {
                let mut state = self.state.write();
                state.last_error = None;
                state.chats_error = None;
                state.clear_notice();
                drop(state);
                self.notify();
            }
        }
    }

    async fn configure_api(&mut self, api_id: i32, api_hash: String) {
        let api_hash = api_hash.trim().to_string();
        if api_id <= 0 || !(16..=128).contains(&api_hash.len()) {
            self.set_error("Enter a valid API ID and API hash from my.telegram.org");
            return;
        }
        // BUG-FIX: Validate API hash contains only hexadecimal characters.
        // A malformed hash string could cause unexpected behavior downstream.
        if !api_hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
            self.set_error("API hash must contain only hexadecimal characters (0-9, a-f)");
            return;
        }
        self.config = ApiConfig { api_id, api_hash };
        if let Err(error) = self.paths.save_config(&self.config) {
            self.set_error(format!("Could not save credentials: {error}"));
            return;
        }
        self.pause_all();
        self.disconnect();
        self.login_token = None;
        self.password_token = None;
        {
            let mut state = self.state.write();
            state.api_id = api_id;
            state.api_hash_set = true;
            state.auth = AuthState::Connecting;
            state.connection = "Connecting".into();
            state.account = None;
            state.chats.clear();
            state.folders.clear();
            state.contacts.clear();
            state.calls.clear();
            state.selected_chat = None;
            state.topics.clear();
            state.selected_topic = None;
            state.last_error = None;
        }
        self.peer_refs.lock().clear();
        self.contact_peer_refs.lock().clear();
        self.call_peer_refs.lock().clear();
        self.target_slot.lock().take();
        self.notify();

        if let Err(error) = self.connect().await {
            self.fail(error, true);
            return;
        }
        self.check_authorization().await;
    }

    async fn request_code(&mut self, phone: String) {
        let phone: String = phone
            .trim()
            .chars()
            .filter(|ch| !matches!(ch, ' ' | '-' | '(' | ')'))
            .collect();
        if !(8..=32).contains(&phone.len())
            || !phone.starts_with('+')
            || !phone[1..].chars().all(|ch| ch.is_ascii_digit())
        {
            self.set_error("Enter your phone in international format, e.g. +15551234567");
            return;
        }
        if self.client.is_none()
            && let Err(error) = self.connect().await
        {
            self.fail(error, true);
            return;
        }
        let Some(client) = self.client.clone() else {
            self.set_error("Not connected to Telegram");
            return;
        };

        self.state.write().connection = "Requesting code".into();
        self.notify();
        match client
            .request_login_code(&phone, &self.config.api_hash)
            .await
        {
            Ok(token) => {
                self.login_token = Some(token);
                self.password_token = None;
                let mut state = self.state.write();
                state.auth = AuthState::AwaitingCode;
                state.connection = "Online".into();
                state.set_notice("Login code sent. Check Telegram on any device.", false);
                state.last_error = None;
                drop(state);
            }
            Err(error) => {
                self.fail(format!("Could not send the code: {error}"), false);
            }
        }
        self.notify();
    }

    async fn submit_code(&mut self, code: String) {
        let Some(client) = self.client.clone() else {
            self.set_error("Not connected to Telegram");
            return;
        };
        let Some(token) = self.login_token.as_ref() else {
            self.set_error("Request a login code first");
            return;
        };
        let code = code.trim().to_string();
        if code.is_empty() || code.len() > 32 {
            self.set_error("Enter the code Telegram sent you");
            return;
        }
        // BUG-FIX: Validate that login codes contain only alphanumeric characters.
        // Prevents injection of control chars or unicode exploits in the auth flow.
        if !code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        {
            self.set_error("Login code may only contain letters, digits and hyphens");
            return;
        }

        self.state.write().connection = "Verifying code".into();
        self.notify();
        let result = client.sign_in(token, &code).await;
        match result {
            Ok(user) => {
                self.login_token = None;
                self.password_token = None;
                self.adopt_user(&user).await;
                self.signed_in();
            }
            Err(SignInError::PasswordRequired(token)) => {
                self.login_token = None;
                let hint = clean_hint(token.hint());
                self.password_token = Some(token);
                let mut state = self.state.write();
                state.auth = AuthState::AwaitingPassword { hint };
                state.connection = "Online".into();
                state.set_notice("Two-step verification is enabled for this account", false);
                drop(state);
                self.notify();
            }
            Err(SignInError::InvalidCode) => {
                self.login_token = None;
                self.fail(
                    "That login code is invalid or expired. Request a fresh code.",
                    false,
                );
            }
            Err(SignInError::InvalidPassword(token)) => {
                self.password_token = Some(token);
                self.state.write().auth = AuthState::AwaitingPassword { hint: None };
                self.set_error("Incorrect two-step password");
            }
            Err(error) => {
                self.login_token = None;
                self.fail(format!("Sign in failed: {error}"), false);
            }
        }
    }

    async fn submit_password(&mut self, password: String) {
        let Some(client) = self.client.clone() else {
            self.set_error("Not connected to Telegram");
            return;
        };
        let Some(token) = self.password_token.take() else {
            self.set_error("No two-step verification challenge is active");
            return;
        };
        if password.is_empty() {
            self.password_token = Some(token);
            self.set_error("Enter your two-step verification password");
            return;
        }
        if password.len() > 1024 {
            self.password_token = Some(token);
            self.set_error("That password is too long");
            return;
        }
        self.state.write().connection = "Verifying password".into();
        self.notify();

        let result = client.check_password(token, &password).await;
        match result {
            Ok(user) => {
                self.password_token = None;
                self.login_token = None;
                self.adopt_user(&user).await;
                self.signed_in();
            }
            Err(SignInError::InvalidPassword(token)) => {
                self.password_token = Some(token);
                self.state.write().auth = AuthState::AwaitingPassword { hint: None };
                self.set_error("Incorrect two-step password");
            }
            Err(error) => {
                self.state.write().auth = AuthState::LoggedOut;
                self.fail(
                    format!("Two-step verification failed: {error}. Please sign in again."),
                    false,
                );
            }
        }
    }

    async fn logout(&mut self) {
        let was_authenticated = self.state.read().auth.is_authenticated();
        self.needs_reconnect = false;
        self.pause_all();
        // Cancel active downloads and disable session persistence immediately so a
        // busy transfer or slow network socket cannot block or resurrect sign-out.
        for token in self.download_cancel_tokens.lock().values() {
            token.cancel();
        }
        self.download_cancel_tokens.lock().clear();
        if let Some(session) = &self.session {
            let _ = session.disable();
        }
        let mut remote_error = None;
        if was_authenticated && let Some(client) = self.client.clone() {
            match tokio::time::timeout(Duration::from_secs(3), client.sign_out()).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    remote_error = Some(format!(
                        "Telegram could not end the remote session: {error}"
                    ));
                }
                Err(_) => {
                    tracing::warn!(
                        "timed out waiting for remote sign_out; completing local sign-out"
                    );
                }
            }
        }
        self.disconnect();
        self.session = None;
        // A failed earlier atomic write can leave temporary files or a
        // quarantined corrupt copy behind. All copies may contain auth keys, so
        // signing out must remove every copy, not just session.json.
        let cleanup_error = crate::config::cleanup_state_files(&self.paths.session);
        self.login_token = None;
        self.password_token = None;
        self.self_peer = None;
        self.last_account_id = None;
        self.queue_account = None;
        self.downloads_account = None;
        *self.persist.account_owner.lock() = None;
        self.persist.saved_catalog.lock().clear();
        self.account_switched = false;
        self.cancel_tokens.lock().clear();
        self.progress.lock().clear();
        self.download_progress.lock().clear();
        self.remote_media.lock().clear();
        self.target_slot.lock().take();
        self.peer_refs.lock().clear();
        self.contact_peer_refs.lock().clear();
        self.call_peer_refs.lock().clear();
        *self.chat_files_cursor.lock() = ChatFilesCursor::default();
        self.chat_files_request_id.fetch_add(1, Ordering::Relaxed);
        self.global_search_request_id
            .fetch_add(1, Ordering::Relaxed);
        let logout_error = match (remote_error, cleanup_error) {
            (Some(remote), Some(local)) => Some(format!("{remote}. {local}")),
            (remote, local) => remote.or(local),
        };
        {
            let mut state = self.state.write();
            state.auth = AuthState::LoggedOut;
            state.connection = "Online".into();
            state.account = None;
            state.account_avatar = None;
            state.profile_updating = false;
            state.profile_error = None;
            state.chats.clear();
            state.folders.clear();
            state.chats_loading = false;
            state.chats_error = None;
            state.contacts.clear();
            state.contacts_loading = false;
            state.contacts_error = None;
            state.calls.clear();
            state.calls_loading = false;
            state.calls_error = None;
            state.selected_chat = None;
            state.topics.clear();
            state.selected_topic = None;
            state.chat_files.clear();
            state.chat_files_chat = None;
            state.chat_files_topic = None;
            state.chat_files_loading = false;
            state.chat_files_has_more = false;
            state.chat_files_error = None;
            state.global_files.clear();
            state.global_files_query.clear();
            state.global_files_loading = false;
            state.global_files_error = None;
            state.downloads.clear();
            state.saved_files = Arc::new(HashMap::new());
            state.queue.clear();
            state.total_bytes = 0;
            state.uploaded_bytes = 0;
            state.queue_running = false;
            state.aggregate_speed = 0.0;
            state.auto_paused = false;
            state.auto_pause_reason = None;
            let failed = logout_error.is_some();
            state.set_notice(
                if failed {
                    "Signed out locally, but some cleanup failed. Check your active Telegram sessions."
                } else {
                    "Signed out. Your local session was removed."
                },
                failed,
            );
            state.last_error = logout_error;
        }
        self.persist();
        self.notify();
    }

    fn spawn_fetch_self_avatar(&self, account_id: i64, photo_id: i64, dc_id: i32) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        tokio::spawn(async move {
            const MAX_AVATAR_BYTES: usize = 8 * 1024 * 1024;
            let loc = SelfAvatarDownload { photo_id, dc_id };
            let mut iter = client.iter_download(&loc);
            let mut bytes = Vec::new();
            while let Ok(Some(chunk)) = iter.next().await {
                if bytes.len().saturating_add(chunk.len()) > MAX_AVATAR_BYTES {
                    return;
                }
                bytes.extend_from_slice(&chunk);
            }
            if bytes.is_empty() {
                return;
            }
            let Ok(Some((width, height, rgba))) =
                tokio::task::spawn_blocking(move || uploader_media::decode_avatar_rgba(&bytes))
                    .await
            else {
                return;
            };
            let mut state = state.write();
            if state.auth.is_authenticated()
                && state.account.as_ref().map(|a| a.id) == Some(account_id)
            {
                state.account_avatar = Some(AccountAvatar {
                    id: photo_id,
                    width,
                    height,
                    rgba: Arc::new(rgba),
                });
                drop(state);
                notifier.notify();
            }
        });
    }

    fn update_username(&mut self, username: String) {
        let normalized = match normalize_and_validate_username(&username) {
            Ok(value) => value,
            Err(message) => {
                let mut state = self.state.write();
                state.profile_error = Some(message.into());
                state.set_notice(message, true);
                drop(state);
                self.notify();
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            self.state.write().profile_error = Some("Connect to Telegram first".into());
            self.notify();
            return;
        };
        let (account_id, unchanged, busy, online) = {
            let state = self.state.read();
            let account = state.account.as_ref();
            let cur = account.and_then(|a| a.username.as_deref()).unwrap_or("");
            (
                account.map(|a| a.id),
                cur.eq_ignore_ascii_case(&normalized) && cur == normalized,
                state.profile_updating,
                state.network_online,
            )
        };
        let Some(account_id) = account_id else {
            return;
        };
        if busy {
            return;
        }
        if unchanged {
            let mut state = self.state.write();
            state.profile_error = None;
            state.set_notice("Username unchanged", false);
            drop(state);
            self.notify();
            return;
        }
        if !online {
            let mut state = self.state.write();
            state.profile_error =
                Some("You are offline. Reconnect to update your username.".into());
            drop(state);
            self.notify();
            return;
        }

        {
            let mut state = self.state.write();
            state.profile_updating = true;
            state.profile_error = None;
        }
        self.notify();

        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        tokio::spawn(async move {
            let res = client
                .invoke(&tl::functions::account::UpdateUsername {
                    username: normalized.clone(),
                })
                .await;
            let mut state = state.write();
            if !state.auth.is_authenticated()
                || state.account.as_ref().map(|a| a.id) != Some(account_id)
            {
                return;
            }
            state.profile_updating = false;
            match res {
                Ok(raw_user) => {
                    let user = User::from_raw(&client, raw_user);
                    let mut updated = account_from_user(&user);
                    if updated.username.is_none() && !normalized.is_empty() {
                        updated.username = Some(normalized.clone());
                    }
                    state.account = Some(updated);
                    state.profile_error = None;
                    state.set_notice(
                        if normalized.is_empty() {
                            "Username removed"
                        } else {
                            "Username updated"
                        },
                        false,
                    );
                }
                Err(InvocationError::Rpc(rpc)) if rpc.name == "USERNAME_NOT_MODIFIED" => {
                    if let Some(account) = state.account.as_mut() {
                        account.username = (!normalized.is_empty()).then_some(normalized);
                    }
                    state.profile_error = None;
                }
                Err(error) => {
                    let message = friendly_profile_rpc_error(&error, "Could not update username");
                    state.profile_error = Some(message.clone());
                    state.set_notice(message, true);
                }
            }
            drop(state);
            notifier.notify();
        });
    }

    fn upload_profile_photo(&mut self, path: PathBuf) {
        if ensure_existing_no_reparse_path(&path).is_err() {
            let mut state = self.state.write();
            state.profile_error = Some("Choose a regular local image file".into());
            state.set_notice("Choose a regular local image file", true);
            drop(state);
            self.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            self.state.write().profile_error = Some("Connect to Telegram first".into());
            self.notify();
            return;
        };
        let (account_id, busy, online) = {
            let state = self.state.read();
            (
                state.account.as_ref().map(|a| a.id),
                state.profile_updating,
                state.network_online,
            )
        };
        let Some(account_id) = account_id else {
            return;
        };
        if busy {
            return;
        }
        if !online {
            self.state.write().profile_error =
                Some("You are offline. Reconnect to change your profile photo.".into());
            self.notify();
            return;
        }

        {
            let mut state = self.state.write();
            state.profile_updating = true;
            state.profile_error = None;
        }
        self.notify();

        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        tokio::spawn(async move {
            let prep =
                tokio::task::spawn_blocking(move || uploader_media::prepare_profile_photo(&path))
                    .await;
            let prepared = match prep {
                Ok(Ok(prepared)) => prepared,
                Ok(Err(error)) => {
                    let mut state = state.write();
                    if state.account.as_ref().map(|a| a.id) == Some(account_id) {
                        state.profile_updating = false;
                        state.profile_error = Some(error.to_string());
                        state.set_notice("Could not read that image", true);
                        drop(state);
                        notifier.notify();
                    }
                    return;
                }
                Err(_) => {
                    let mut state = state.write();
                    if state.account.as_ref().map(|a| a.id) == Some(account_id) {
                        state.profile_updating = false;
                        state.profile_error = Some("Could not decode image".into());
                        drop(state);
                        notifier.notify();
                    }
                    return;
                }
            };

            let mut cursor = std::io::Cursor::new(&prepared.jpeg_bytes);
            let uploaded = match client
                .upload_stream(&mut cursor, prepared.jpeg_bytes.len(), "profile.jpg".into())
                .await
            {
                Ok(uploaded) => uploaded,
                Err(error) => {
                    let mut state = state.write();
                    if state.account.as_ref().map(|a| a.id) == Some(account_id) {
                        state.profile_updating = false;
                        let msg = format!("Could not upload photo: {error}");
                        state.profile_error = Some(msg.clone());
                        state.set_notice(msg, true);
                        drop(state);
                        notifier.notify();
                    }
                    return;
                }
            };

            let res = client
                .invoke(&tl::functions::photos::UploadProfilePhoto {
                    fallback: false,
                    bot: None,
                    file: Some(uploaded.raw),
                    video: None,
                    video_start_ts: None,
                    video_emoji_markup: None,
                })
                .await;

            let mut state = state.write();
            if !state.auth.is_authenticated()
                || state.account.as_ref().map(|a| a.id) != Some(account_id)
            {
                return;
            }
            state.profile_updating = false;
            match res {
                Ok(tl::enums::photos::Photo::Photo(photo)) => {
                    state.account_avatar = Some(AccountAvatar {
                        id: photo.photo.id(),
                        width: prepared.width,
                        height: prepared.height,
                        rgba: Arc::new(prepared.rgba),
                    });
                    state.profile_error = None;
                    state.set_notice("Profile photo updated", false);
                }
                Err(error) => {
                    let msg = friendly_profile_rpc_error(&error, "Could not update profile photo");
                    state.profile_error = Some(msg.clone());
                    state.set_notice(msg, true);
                }
            }
            drop(state);
            notifier.notify();
        });
    }

    fn resolve_peer_ref(&self, chat_id: i64) -> Option<PeerRef> {
        self.peer_refs
            .lock()
            .get(&chat_id)
            .copied()
            .or_else(|| self.contact_peer_refs.lock().get(&chat_id).copied())
            .or_else(|| self.call_peer_refs.lock().get(&chat_id).copied())
    }

    async fn select_target(&mut self, chat_id: i64) {
        // The active job captures its destination when it starts. Allowing a
        // change mid-run would silently send the remaining files elsewhere.
        let (running, uploading) = {
            let state = self.state.read();
            (
                state.queue_running,
                state.queue.iter().any(|item| item.status.is_active()),
            )
        };
        if running || uploading {
            self.set_error("Pause uploads before changing the destination");
            return;
        }
        let Some(peer_ref) = self.resolve_peer_ref(chat_id) else {
            self.set_error("That chat is not available yet. Refresh your chat list.");
            return;
        };
        let target_info = {
            let state = self.state.read();
            state
                .chats
                .iter()
                .find(|chat| chat.id == chat_id)
                .map(|chat| (chat.title.clone(), chat.forum))
                .or_else(|| {
                    state
                        .contacts
                        .iter()
                        .find(|c| c.id == chat_id)
                        .map(|c| (c.name.clone(), false))
                })
                .or_else(|| {
                    state
                        .calls
                        .iter()
                        .find(|c| c.peer_id == chat_id)
                        .map(|c| (c.peer_name.clone(), false))
                })
        };
        let Some((title, forum)) = target_info else {
            self.set_error("That chat is no longer in your list.");
            return;
        };

        let target = Target {
            peer: peer_ref,
            topic: None,
        };
        self.target_slot.lock().replace(target);

        {
            let mut state = self.state.write();
            state.selected_chat = Some(chat_id);
            state.selected_topic = None;
            state.topics.clear();
            state.topics_loading = forum;
            state.last_error = None;
            state.set_notice(format!("Destination: {title}"), false);
        }
        self.notify();

        if forum && let Some(client) = self.client.clone() {
            let state = Arc::clone(&self.state);
            let notifier = Arc::clone(&self.notifier);
            tokio::spawn(async move {
                match fetch_topics(&client, peer_ref).await {
                    Ok(topics) => {
                        let mut state = state.write();
                        if state.selected_chat == Some(chat_id) {
                            state.topics = topics;
                            state.topics_loading = false;
                        }
                    }
                    Err(error) => {
                        let mut state = state.write();
                        if state.selected_chat == Some(chat_id) {
                            state.topics_loading = false;
                            state.last_error =
                                Some(format!("Could not load forum topics: {error}"));
                        }
                    }
                }
                notifier.notify();
            });
        }
        self.wake.notify_one();
    }

    fn select_topic(&mut self, topic_id: Option<i32>) {
        let (running, uploading) = {
            let state = self.state.read();
            (
                state.queue_running,
                state.queue.iter().any(|item| item.status.is_active()),
            )
        };
        if running || uploading {
            self.set_error("Pause uploads before changing the forum topic");
            return;
        }
        {
            let mut slot = self.target_slot.lock();
            let Some(target) = slot.as_mut() else {
                drop(slot);
                self.set_error("Choose a destination chat first");
                return;
            };
            target.topic = topic_id;
        }
        self.state.write().selected_topic = topic_id;
        self.notify();
    }

    fn load_chat_files(
        &mut self,
        chat_id: i64,
        topic_id: Option<i32>,
        filter: ChatFileFilter,
        query: String,
        reset: bool,
    ) {
        let Some(client) = self.client.clone() else {
            self.set_error("Connect to Telegram first");
            return;
        };
        let Some(peer) = self.resolve_peer_ref(chat_id) else {
            return;
        };
        let query = clean_display_text(&query);
        let chat_title = {
            let state = self.state.read();
            state
                .chats
                .iter()
                .find(|chat| chat.id == chat_id)
                .map(|chat| chat.title.clone())
                .or_else(|| {
                    state
                        .contacts
                        .iter()
                        .find(|contact| contact.id == chat_id)
                        .map(|contact| contact.name.clone())
                })
                .or_else(|| {
                    state
                        .calls
                        .iter()
                        .find(|call| call.peer_id == chat_id)
                        .map(|call| call.peer_name.clone())
                })
                .unwrap_or_default()
        };

        let key = (chat_id, topic_id, filter, query.clone());
        let (mut offsets, mut exhausted) = {
            let mut cursor = self.chat_files_cursor.lock();
            if reset || cursor.key.as_ref() != Some(&key) {
                *cursor = ChatFilesCursor {
                    key: Some(key.clone()),
                    offsets: [0; 3],
                    exhausted: [false; 3],
                };
            }
            (cursor.offsets, cursor.exhausted)
        };
        let active_req = self.chat_files_request_id.fetch_add(1, Ordering::Relaxed) + 1;

        let pinned_keys: HashSet<(i64, i32)> = {
            let mut state = self.state.write();
            if reset {
                state.chat_files.clear();
                state.chat_files_has_more = false;
            }
            state.chat_files_chat = Some(chat_id);
            state.chat_files_topic = topic_id;
            state.chat_files_filter = filter;
            state.chat_files_query = query.clone();
            state.chat_files_loading = true;
            state.chat_files_error = None;
            state
                .downloads
                .iter()
                .filter(|d| !d.status.is_finished())
                .map(|d| (d.chat_id, d.message_id))
                .collect()
        };
        if reset {
            self.remote_media
                .lock()
                .retain(|k, _| k.0 == chat_id || pinned_keys.contains(k));
        }
        self.notify();

        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let remote_media = Arc::clone(&self.remote_media);
        let cursor_ref = Arc::clone(&self.chat_files_cursor);
        let latest_req = Arc::clone(&self.chat_files_request_id);
        let persist = self.persist.clone();

        tokio::spawn(async move {
            let mut reconciled_once = false;
            loop {
                if latest_req.load(Ordering::Relaxed) != active_req {
                    return;
                }
                let result = fetch_chat_files(
                    &client,
                    peer,
                    chat_id,
                    &chat_title,
                    topic_id,
                    filter,
                    &query,
                    offsets,
                    exhausted,
                )
                .await;

                if latest_req.load(Ordering::Relaxed) != active_req {
                    return;
                }

                let mut continue_loading = false;
                let mut should_reconcile = false;
                match result {
                    Ok((items, media_pairs, next_offsets, next_exhausted, has_more)) => {
                        {
                            let mut cache = remote_media.lock();
                            for (msg_id, media) in media_pairs {
                                if cache.len() < MAX_CACHED_REMOTE_MEDIA {
                                    cache.insert((chat_id, msg_id), media);
                                }
                            }
                        }
                        {
                            let mut cursor = cursor_ref.lock();
                            if cursor.key.as_ref() == Some(&key) {
                                cursor.offsets = next_offsets;
                                cursor.exhausted = next_exhausted;
                            }
                        }
                        let mut guard = state.write();
                        if guard.chat_files_chat != Some(chat_id)
                            || guard.chat_files_topic != topic_id
                            || guard.chat_files_filter != filter
                            || guard.chat_files_query != query
                        {
                            return;
                        }
                        let existing: HashSet<i32> =
                            guard.chat_files.iter().map(|f| f.message_id).collect();
                        for item in items {
                            if guard.chat_files.len() >= MAX_CHAT_FILES {
                                break;
                            }
                            if !existing.contains(&item.message_id) {
                                guard.chat_files.push(item);
                            }
                        }
                        sort_chat_files_chronological(&mut guard.chat_files);
                        let more = has_more && guard.chat_files.len() < MAX_CHAT_FILES;
                        guard.chat_files_has_more = more;
                        guard.chat_files_loading = more;
                        guard.chat_files_error = None;
                        continue_loading = more;
                        should_reconcile = !reconciled_once || !more;
                        reconciled_once = true;
                        offsets = next_offsets;
                        exhausted = next_exhausted;
                    }
                    Err(err) => {
                        let mut guard = state.write();
                        if guard.chat_files_chat == Some(chat_id)
                            && guard.chat_files_query == query
                            && guard.chat_files_filter == filter
                        {
                            guard.chat_files_loading = false;
                            guard.chat_files_error = Some(err);
                        }
                    }
                }
                notifier.notify();
                if should_reconcile {
                    reconcile_saved_files_async(&state, &notifier, &persist).await;
                }
                if !continue_loading {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
        });
    }

    /// Searches files across every chat, group and channel visible to the account.
    ///
    /// Telegram's global search cannot be restricted to a peer, so this runs one
    /// request per media filter and merges the hits. The query is echoed back in
    /// the snapshot so the UI can ignore results for a query the user has moved on from.
    fn search_all_files(&mut self, query: String, filter: ChatFileFilter) {
        let query = clean_display_text(&query);
        if query.chars().count() < 2 {
            self.global_search_request_id
                .fetch_add(1, Ordering::Relaxed);
            let mut state = self.state.write();
            state.global_files.clear();
            state.global_files_query.clear();
            state.global_files_loading = false;
            state.global_files_error = None;
            drop(state);
            self.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            let mut state = self.state.write();
            state.global_files_loading = false;
            state.global_files_error = Some("Connect to Telegram first".into());
            drop(state);
            self.notify();
            return;
        };

        let request_id = self
            .global_search_request_id
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let titles: HashMap<i64, String> = {
            let state = self.state.read();
            state
                .chats
                .iter()
                .map(|chat| (chat.id, chat.title.clone()))
                .collect()
        };
        {
            let mut state = self.state.write();
            state.global_files.clear();
            state.global_files_query = query.clone();
            state.global_files_loading = true;
            state.global_files_error = None;
        }
        self.notify();

        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let latest_req = Arc::clone(&self.global_search_request_id);
        let persist = self.persist.clone();
        tokio::spawn(async move {
            let result = fetch_global_files(&client, &query, filter, &titles).await;
            if latest_req.load(Ordering::Relaxed) != request_id {
                return;
            }
            let ok = result.is_ok();
            {
                let mut guard = state.write();
                if guard.global_files_query != query {
                    return;
                }
                match result {
                    Ok(items) => {
                        guard.global_files = items;
                        guard.global_files_error = None;
                    }
                    Err(err) => {
                        guard.global_files.clear();
                        guard.global_files_error = Some(err);
                    }
                }
                guard.global_files_loading = false;
            }
            notifier.notify();
            if ok {
                reconcile_saved_files_async(&state, &notifier, &persist).await;
            }
        });
    }

    fn spawn_reconcile_saved_files(&self) {
        let state = Arc::clone(&self.state);
        let notifier = Arc::clone(&self.notifier);
        let persist = self.persist.clone();
        tokio::spawn(async move {
            reconcile_saved_files_async(&state, &notifier, &persist).await;
        });
    }

    fn download_file(&mut self, chat_id: i64, message_id: i32) {
        if message_id <= 0 {
            return;
        }
        if !self.state.read().auth.is_authenticated() {
            self.set_error("Sign in before downloading files");
            return;
        }
        if self.resolve_peer_ref(chat_id).is_none() {
            self.set_error("That chat is not available yet");
            return;
        }
        let (remote, dir) = {
            let state = self.state.read();
            let remote = state
                .chat_files
                .iter()
                .chain(state.global_files.iter())
                .find(|f| f.chat_id == chat_id && f.message_id == message_id)
                .cloned();
            (remote, state.download_dir.clone())
        };
        let Some(remote) = remote else {
            self.set_error(
                "That file is no longer in the current file list. Refresh and try again.",
            );
            return;
        };

        let safe_name = sanitize_download_filename(
            &remote.file_name,
            remote.message_id,
            ext_for_mime(&remote.mime),
        );
        let dest_path = dir.join(&safe_name);
        let part_path = deterministic_part_path(&dir, chat_id, message_id);
        let resumed_bytes = is_valid_regular_file(&part_path)
            .map(|len| aligned_resume_position(len, remote.size).0)
            .unwrap_or(0);

        let mut changed = false;
        let mut wake_needed = false;
        {
            let mut state = self.state.write();
            let network_online = state.network_online;
            if let Some(existing) = state.downloads.iter_mut().find(|d| {
                d.chat_id == chat_id
                    && d.message_id == message_id
                    && matches!(
                        d.status,
                        DownloadStatus::Queued
                            | DownloadStatus::Downloading
                            | DownloadStatus::Waiting
                            | DownloadStatus::Paused
                            | DownloadStatus::Failed
                    )
            }) {
                match existing.status {
                    DownloadStatus::Queued | DownloadStatus::Downloading => {
                        state.set_notice(format!("{} is already queued", remote.file_name), false);
                    }
                    DownloadStatus::Waiting => {
                        if network_online {
                            existing.status = DownloadStatus::Queued;
                            existing.speed_bps = 0.0;
                            existing.error = None;
                            existing.downloaded = existing.downloaded.max(resumed_bytes);
                            if existing.part_path.is_none() {
                                existing.part_path = Some(part_path);
                            }
                            state.set_notice(format!("Resuming {}", remote.file_name), false);
                            changed = true;
                            wake_needed = true;
                        } else {
                            state.set_notice(
                                format!("{} is waiting for internet to return", remote.file_name),
                                false,
                            );
                        }
                    }
                    DownloadStatus::Paused | DownloadStatus::Failed => {
                        existing.status = DownloadStatus::Queued;
                        existing.speed_bps = 0.0;
                        existing.error = None;
                        existing.downloaded = existing.downloaded.max(resumed_bytes);
                        if existing.part_path.is_none() {
                            existing.part_path = Some(part_path);
                        }
                        state.set_notice(format!("Resuming {}", remote.file_name), false);
                        changed = true;
                        wake_needed = true;
                    }
                    DownloadStatus::Completed => {}
                }
            } else if state.downloads.len() >= MAX_DOWNLOAD_ITEMS {
                state.set_notice(
                    "Download list is full. Clear finished downloads first.",
                    true,
                );
                drop(state);
                self.notify();
                return;
            } else {
                let id = self.next_download_id;
                self.next_download_id += 1;
                state.downloads.push(DownloadItem {
                    id,
                    chat_id,
                    message_id,
                    file_name: safe_name,
                    dest_path,
                    part_path: Some(part_path),
                    size: remote.size,
                    kind: remote.kind,
                    status: DownloadStatus::Queued,
                    downloaded: resumed_bytes,
                    speed_bps: 0.0,
                    error: None,
                });
                state.set_notice(format!("Downloading {}", remote.file_name), false);
                changed = true;
                wake_needed = true;
            }
        }
        if changed {
            self.persist();
        }
        if wake_needed {
            self.download_wake.notify_one();
        }
        self.notify();
    }

    fn download_all_visible(&mut self) {
        if !self.state.read().auth.is_authenticated() {
            return;
        }
        let (files, dir, saved_snapshot) = {
            let state = self.state.read();
            (
                state.chat_files.clone(),
                state.download_dir.clone(),
                Arc::clone(&state.saved_files),
            )
        };
        if files.is_empty() {
            return;
        }

        struct PreparedDownload {
            remote: RemoteFileSummary,
            safe_name: String,
            dest_path: PathBuf,
            part_path: PathBuf,
            resumed_bytes: u64,
        }

        let mut discovered_saved = Vec::new();
        let mut candidates = Vec::new();
        let mut already_saved_count = 0usize;

        for remote in files {
            let key = (remote.chat_id, remote.message_id);
            if saved_snapshot.contains_key(&key) {
                already_saved_count += 1;
                continue;
            }
            let safe_name = sanitize_download_filename(
                &remote.file_name,
                remote.message_id,
                ext_for_mime(&remote.mime),
            );
            let dest_path = dir.join(&safe_name);
            if let Some(len) = is_valid_regular_file(&dest_path) {
                let size_matches =
                    (remote.size > 0 && len == remote.size) || (remote.size == 0 && len > 0);
                if size_matches {
                    discovered_saved.push((key, dest_path));
                    already_saved_count += 1;
                    continue;
                }
            }
            let part_path = deterministic_part_path(&dir, remote.chat_id, remote.message_id);
            let resumed_bytes = is_valid_regular_file(&part_path)
                .map(|len| aligned_resume_position(len, remote.size).0)
                .unwrap_or(0);
            candidates.push(PreparedDownload {
                remote,
                safe_name,
                dest_path,
                part_path,
                resumed_bytes,
            });
        }

        if !discovered_saved.is_empty() {
            let mut catalog = self.persist.saved_catalog.lock();
            for (k, p) in &discovered_saved {
                catalog.entry(*k).or_insert_with(|| p.clone());
            }
        }

        let mut added = 0usize;
        let mut skipped_active = 0usize;
        {
            let mut state = self.state.write();
            if !discovered_saved.is_empty() {
                let mut next_saved = (*state.saved_files).clone();
                for (k, p) in discovered_saved {
                    next_saved.entry(k).or_insert(p);
                }
                state.saved_files = Arc::new(next_saved);
            }

            for candidate in candidates {
                let key = (candidate.remote.chat_id, candidate.remote.message_id);
                if state.saved_files.contains_key(&key) {
                    already_saved_count += 1;
                    continue;
                }
                if let Some(existing) = state.downloads.iter_mut().find(|d| {
                    d.chat_id == candidate.remote.chat_id
                        && d.message_id == candidate.remote.message_id
                        && matches!(
                            d.status,
                            DownloadStatus::Queued
                                | DownloadStatus::Downloading
                                | DownloadStatus::Waiting
                                | DownloadStatus::Paused
                                | DownloadStatus::Failed
                        )
                }) {
                    match existing.status {
                        DownloadStatus::Queued
                        | DownloadStatus::Downloading
                        | DownloadStatus::Waiting => {
                            skipped_active += 1;
                        }
                        DownloadStatus::Paused | DownloadStatus::Failed => {
                            existing.status = DownloadStatus::Queued;
                            existing.speed_bps = 0.0;
                            existing.error = None;
                            existing.downloaded = existing.downloaded.max(candidate.resumed_bytes);
                            if existing.part_path.is_none() {
                                existing.part_path = Some(candidate.part_path);
                            }
                            added += 1;
                        }
                        DownloadStatus::Completed => {
                            already_saved_count += 1;
                        }
                    }
                    continue;
                }

                if state.downloads.len() >= MAX_DOWNLOAD_ITEMS {
                    break;
                }
                let id = self.next_download_id;
                self.next_download_id += 1;
                state.downloads.push(DownloadItem {
                    id,
                    chat_id: candidate.remote.chat_id,
                    message_id: candidate.remote.message_id,
                    file_name: candidate.safe_name,
                    dest_path: candidate.dest_path,
                    part_path: Some(candidate.part_path),
                    size: candidate.remote.size,
                    kind: candidate.remote.kind,
                    status: DownloadStatus::Queued,
                    downloaded: candidate.resumed_bytes,
                    speed_bps: 0.0,
                    error: None,
                });
                added += 1;
            }
            if added > 0 && already_saved_count > 0 {
                state.set_notice(
                    format!(
                        "Queued {added} file{} Ã‚Â· skipped {already_saved_count} already downloaded",
                        plural(added)
                    ),
                    false,
                );
            } else if added > 0 {
                state.set_notice(
                    format!("Queued {added} file{} for download", plural(added)),
                    false,
                );
            } else if already_saved_count > 0 && skipped_active == 0 {
                state.set_notice("All listed files are already downloaded", false);
            } else {
                state.set_notice("All listed files are already queued or saved", false);
            }
        }
        if added > 0 {
            self.persist();
            self.download_wake.notify_one();
        }
        self.notify();
    }

    fn pause_download(&mut self, download_id: u64) {
        let changed = {
            let mut state = self.state.write();
            if let Some(item) = state.downloads.iter_mut().find(|d| d.id == download_id)
                && matches!(
                    item.status,
                    DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Waiting
                )
            {
                item.status = DownloadStatus::Paused;
                item.speed_bps = 0.0;
                item.error = None;
                true
            } else {
                false
            }
        };
        if let Some(token) = self.download_cancel_tokens.lock().get(&download_id) {
            token.cancel();
        }
        if changed {
            self.persist();
        }
        self.notify();
    }

    fn resume_download(&mut self, download_id: u64) {
        let (changed, dir) = {
            let state = self.state.read();
            (
                state.downloads.iter().any(|d| {
                    d.id == download_id
                        && matches!(
                            d.status,
                            DownloadStatus::Paused
                                | DownloadStatus::Failed
                                | DownloadStatus::Waiting
                        )
                }),
                state.download_dir.clone(),
            )
        };
        if changed {
            let mut state = self.state.write();
            if let Some(item) = state.downloads.iter_mut().find(|d| d.id == download_id)
                && matches!(
                    item.status,
                    DownloadStatus::Paused | DownloadStatus::Failed | DownloadStatus::Waiting
                )
            {
                item.status = DownloadStatus::Queued;
                item.speed_bps = 0.0;
                item.error = None;
                if item.part_path.is_none() {
                    let parent = item.dest_path.parent().unwrap_or(&dir);
                    item.part_path = Some(deterministic_part_path(
                        parent,
                        item.chat_id,
                        item.message_id,
                    ));
                }
            }
            drop(state);
            self.persist();
        }
        self.download_wake.notify_one();
        self.notify();
    }

    fn remove_download(&mut self, download_id: u64) {
        if let Some(token) = self.download_cancel_tokens.lock().remove(&download_id) {
            token.cancel();
        }
        self.download_progress.lock().remove(&download_id);
        let orphan_part = {
            let mut state = self.state.write();
            let part = state
                .downloads
                .iter()
                .find(|item| item.id == download_id && item.status != DownloadStatus::Completed)
                .and_then(|item| item.part_path.clone());
            state.downloads.retain(|item| item.id != download_id);
            part
        };
        if let Some(part) = orphan_part {
            tokio::spawn(async move {
                let _ = tokio::fs::remove_file(part).await;
            });
        }
        self.persist();
        self.notify();
    }

    fn clear_completed_downloads(&mut self) {
        let mut state = self.state.write();
        let before = state.downloads.len();
        state
            .downloads
            .retain(|item| item.status != DownloadStatus::Completed);
        let removed = before - state.downloads.len();
        if removed > 0 {
            state.set_notice(
                format!("Cleared {removed} finished download{}", plural(removed)),
                false,
            );
        }
        drop(state);
        if removed > 0 {
            self.persist();
        }
        self.notify();
    }

    fn set_download_dir(&mut self, path: PathBuf) {
        if !is_safe_local_path(&path) {
            self.set_error("Choose a local non-UNC download folder");
            return;
        }
        if crate::path_safety::ensure_no_reparse_ancestors(&path).is_err() {
            self.set_error("Download folder and its parent folders cannot be symbolic links");
            return;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && !meta.is_dir()
        {
            self.set_error("Download path must be a folder, not a file");
            return;
        }
        {
            let mut state = self.state.write();
            state.download_dir = path.clone();
            state.set_notice(format!("Downloads will save to {}", path.display()), false);
        }
        self.persist();
        self.spawn_reconcile_saved_files();
        self.notify();
    }
    async fn enqueue(&mut self, paths: Vec<PathBuf>, mode: UploadMode) {
        if !self.state.read().auth.is_authenticated() {
            self.set_error("Sign in before adding files");
            return;
        }
        if paths.is_empty() {
            return;
        }
        // BUG-FIX: Reject relative, UNC, device, and ADS paths at the engine level.
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| is_safe_local_path(p))
            .collect();
        if paths.is_empty() {
            self.state
                .write()
                .set_notice("No valid local file paths provided", true);
            self.notify();
            return;
        }
        let ScanResult {
            files,
            skipped,
            truncated,
        } = tokio::task::spawn_blocking(move || scan_paths(paths))
            .await
            .unwrap_or_default();

        if files.is_empty() {
            let msg = if skipped == 0 {
                "No files found in the selection".to_string()
            } else {
                format!(
                    "No uploadable files found. Skipped {skipped} empty or oversized file{}.",
                    plural(skipped)
                )
            };
            self.state.write().set_notice(msg, false);
            self.notify();
            return;
        }

        let mut added = 0usize;
        let mut queue_full = truncated;
        {
            let mut state = self.state.write();
            state.settings.mode = mode;
            let caption = state.settings.caption.clone();
            for file in files {
                if state.queue.len() >= MAX_QUEUE_ITEMS {
                    queue_full = true;
                    break;
                }
                let id = self.next_id;
                self.next_id += 1;
                state.queue.push(UploadItem {
                    id,
                    path: file.path,
                    canonical_path: Some(file.canonical_path),
                    file_name: file.file_name,
                    size: file.size,
                    mime: file.mime,
                    kind: file.kind,
                    mode,
                    caption: caption.clone(),
                    status: ItemStatus::Pending,
                    uploaded: 0,
                    speed_bps: 0.0,
                    error: None,
                    retry_at: None,
                    message_id: None,
                    resume: None,
                });
                added += 1;
            }
            recalculate_totals(&mut state);
            let msg = if queue_full {
                format!(
                    "Added {added} file{} Ã‚Â· queue reached {MAX_QUEUE_ITEMS}-file limit",
                    plural(added)
                )
            } else {
                match skipped {
                    0 => format!("Added {added} file{} to the queue", plural(added)),
                    _ => format!(
                        "Added {added} file{} Ã‚Â· skipped {skipped} empty or oversized file{}",
                        plural(added),
                        plural(skipped)
                    ),
                }
            };
            state.set_notice(msg, false);
        }
        self.persist();
        self.wake.notify_one();
        self.notify();
    }

    fn set_caption(&mut self, item_id: Option<u64>, caption: String) {
        let caption = clamp_caption(caption);
        {
            let mut state = self.state.write();
            match item_id {
                Some(id) => {
                    if let Some(item) = state.queue.iter_mut().find(|item| item.id == id) {
                        item.caption = caption;
                    }
                }
                None => {
                    let previous_default = state.settings.caption.clone();
                    state.settings.caption = caption.clone();
                    for item in state
                        .queue
                        .iter_mut()
                        .filter(|item| !item.status.is_finished() && !item.status.is_active())
                    {
                        // Preserve custom per-file captions while keeping items
                        // inheriting the global default synchronized.
                        if item.caption.is_empty() || item.caption == previous_default {
                            item.caption = caption.clone();
                        }
                    }
                }
            }
        }
        self.persist();
        self.notify();
    }

    fn set_mode(&mut self, item_id: Option<u64>, mode: UploadMode) {
        {
            let mut state = self.state.write();
            if item_id.is_none() {
                state.settings.mode = mode;
            }
            match item_id {
                Some(id) => {
                    if let Some(item) = state.queue.iter_mut().find(|item| item.id == id)
                        && !item.status.is_finished()
                        && !item.status.is_active()
                    {
                        item.mode = mode;
                    }
                }
                None => {
                    for item in state
                        .queue
                        .iter_mut()
                        .filter(|item| !item.status.is_finished() && !item.status.is_active())
                    {
                        item.mode = mode;
                    }
                }
            }
        }
        self.persist();
        self.notify();
    }

    fn start_queue(&mut self) {
        if !self.state.read().auth.is_authenticated() {
            self.set_error("Sign in before starting uploads");
            return;
        }
        if !self.state.read().network_online {
            self.set_error(
                "You are offline. Uploads will start automatically when the internet returns.",
            );
            return;
        }
        if self.target_slot.lock().is_none() {
            self.set_error("Pick a destination group or channel first");
            return;
        }
        let has_work = {
            let mut state = self.state.write();
            state.auto_paused = false;
            state.auto_pause_reason = None;
            for item in &mut state.queue {
                if matches!(item.status, ItemStatus::Paused | ItemStatus::Waiting) {
                    item.status = ItemStatus::Pending;
                    item.retry_at = None;
                    item.speed_bps = 0.0;
                    item.error = None;
                }
            }
            recalculate_totals(&mut state);
            let work = state.queue.iter().any(|item| {
                matches!(item.status, ItemStatus::Pending | ItemStatus::RateLimited)
                    || item.status.is_active()
            });
            if work {
                state.queue_running = true;
                state.last_error = None;
            } else {
                state.set_notice("Nothing left to upload", false);
            }
            work
        };
        if has_work {
            self.persist();
            self.wake.notify_one();
            self.notify();
        }
    }

    fn pause_all(&mut self) {
        {
            let mut state = self.state.write();
            state.queue_running = false;
            state.auto_paused = false;
            state.auto_pause_reason = None;
            for item in &mut state.queue {
                if matches!(
                    item.status,
                    ItemStatus::Pending
                        | ItemStatus::Waiting
                        | ItemStatus::RateLimited
                        | ItemStatus::Uploading
                        | ItemStatus::Sending
                ) {
                    item.status = ItemStatus::Paused;
                    item.retry_at = None;
                    item.speed_bps = 0.0;
                    item.error = None;
                }
            }
        }
        for token in self.cancel_tokens.lock().values() {
            token.cancel();
        }
        self.wake.notify_one();
        self.persist();
        self.notify();
    }

    fn pause_item(&mut self, item_id: u64) {
        {
            let mut state = self.state.write();
            if let Some(item) = state.queue.iter_mut().find(|item| item.id == item_id)
                && !item.status.is_finished()
                && item.status != ItemStatus::Failed
            {
                item.status = ItemStatus::Paused;
                item.retry_at = None;
                item.speed_bps = 0.0;
                item.error = None;
            }
        }
        if let Some(token) = self.cancel_tokens.lock().get(&item_id) {
            token.cancel();
        }
        self.active_check();
        self.wake.notify_one();
        self.persist();
        self.notify();
    }

    fn resume_item(&mut self, item_id: u64) {
        if !self.state.read().auth.is_authenticated() {
            self.set_error("Sign in before resuming uploads");
            return;
        }
        if !self.state.read().network_online {
            self.set_error("You are offline. This file will resume when the internet returns.");
            return;
        }
        if self.target_slot.lock().is_none() {
            self.set_error("Pick a destination group or channel first");
            return;
        }
        {
            let mut state = self.state.write();
            let current = state
                .queue
                .iter()
                .find(|item| item.id == item_id)
                .map(|item| item.status);
            match current {
                Some(ItemStatus::Completed) => return,
                Some(ItemStatus::Uploading | ItemStatus::Sending) => {
                    drop(state);
                    self.set_error("Pause the active upload before resuming it");
                    return;
                }
                Some(_) => {}
                None => {
                    drop(state);
                    self.set_error("That file is no longer in the queue");
                    return;
                }
            }
            if let Some(item) = state.queue.iter_mut().find(|item| item.id == item_id) {
                item.status = ItemStatus::Pending;
                item.speed_bps = 0.0;
                item.retry_at = None;
                item.error = None;
                item.message_id = None;
                state.queue_running = true;
                state.last_error = None;
            }
            recalculate_totals(&mut state);
        }
        self.persist();
        self.wake.notify_one();
        self.notify();
    }

    fn remove_item(&mut self, item_id: u64) {
        if let Some(token) = self.cancel_tokens.lock().remove(&item_id) {
            token.cancel();
        }
        self.progress.lock().remove(&item_id);
        {
            let mut state = self.state.write();
            state.queue.retain(|item| item.id != item_id);
            if !state
                .queue
                .iter()
                .any(|item| item.status == ItemStatus::Waiting)
            {
                state.auto_paused = false;
                state.auto_pause_reason = None;
            }
            recalculate_totals(&mut state);
            state.set_notice("Removed from the queue", false);
        }
        self.persist();
        self.active_check();
        self.wake.notify_one();
        self.notify();
    }

    fn clear_completed(&mut self) {
        {
            let mut state = self.state.write();
            let before = state.queue.len();
            state
                .queue
                .retain(|item| item.status != ItemStatus::Completed);
            recalculate_totals(&mut state);
            let removed = before - state.queue.len();
            state.set_notice(
                format!("Cleared {removed} completed item{}", plural(removed)),
                false,
            );
        }
        self.persist();
        self.notify();
    }

    fn clear_queue(&mut self) {
        self.pause_all();
        {
            let mut state = self.state.write();
            state.queue.clear();
            state.queue_running = false;
            state.auto_paused = false;
            state.auto_pause_reason = None;
            state.total_bytes = 0;
            state.uploaded_bytes = 0;
            state.aggregate_speed = 0.0;
            state.set_notice("Queue cleared", false);
        }
        self.cancel_tokens.lock().clear();
        self.progress.lock().clear();
        self.persist();
        self.notify();
    }

    fn move_item(&mut self, item_id: u64, delta: i32) {
        // BUG-FIX: Clamp delta to [-1, 1] to prevent an attacker (via crafted
        // command injection) from moving items arbitrarily far in the queue.
        let delta = delta.clamp(-1, 1);
        {
            let mut state = self.state.write();
            let Some(index) = state.queue.iter().position(|item| item.id == item_id) else {
                return;
            };
            let target = index as i32 + delta;
            if target < 0 || target as usize >= state.queue.len() {
                return;
            }
            let item = state.queue.remove(index);
            state.queue.insert(target as usize, item);
        }
        self.persist();
        self.notify();
    }

    fn active_check(&mut self) {
        let mut state = self.state.write();
        let active = state.queue.iter().any(|item| {
            matches!(
                item.status,
                ItemStatus::Pending
                    | ItemStatus::RateLimited
                    | ItemStatus::Uploading
                    | ItemStatus::Sending
            )
        });
        if state.queue_running && !active {
            state.queue_running = false;
        }
    }

    fn persist(&self) {
        save_queue(&self.persist, &self.state);
        save_downloads(&self.persist, &self.state);
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.state.write().last_error = Some(message.into());
        self.notify();
    }

    fn fail(&mut self, message: impl Into<String>, needs_credentials: bool) {
        let mut state = self.state.write();
        state.last_error = Some(message.into());
        state.connection = if needs_credentials {
            "Offline".into()
        } else {
            "Online".into()
        };
        if needs_credentials {
            state.auth = AuthState::LoggedOut;
        }
        drop(state);
        self.notify();
    }

    fn notify(&self) {
        self.notifier.notify();
    }
}

/// Probes the user's Telegram home DC (when known) alongside fallback endpoints.
/// Direct IPs avoid depending on DNS, which may be unavailable during an outage.
async fn probe_network(dc_addrs: Option<(SocketAddr, SocketAddr)>) -> bool {
    async fn reachable(address: SocketAddr) -> bool {
        matches!(
            tokio::time::timeout(
                Duration::from_secs(2),
                tokio::net::TcpStream::connect(address)
            )
            .await,
            Ok(Ok(_))
        )
    }
    let dc_check = async {
        if let Some((v4, v6)) = dc_addrs {
            let (r4, r6) = tokio::join!(reachable(v4), reachable(v6));
            r4 || r6
        } else {
            false
        }
    };
    let (dc, cloudflare, google, telegram) = tokio::join!(
        dc_check,
        reachable(SocketAddr::from(([1, 1, 1, 1], 443))),
        reachable(SocketAddr::from(([8, 8, 8, 8], 53))),
        reachable(SocketAddr::from(([149, 154, 167, 50], 443))),
    );
    dc || cloudflare || google || telegram
}

fn current_dc_addrs(
    session_slot: &Mutex<Option<Arc<FileSession>>>,
) -> Option<(SocketAddr, SocketAddr)> {
    let session = session_slot.lock().clone()?;
    let home = session.home_dc_id().ok()?;
    let opt = session.dc_option(home).ok()??;
    Some((SocketAddr::V4(opt.ipv4), SocketAddr::V6(opt.ipv6)))
}

/// Watches connectivity for the whole process. When the link drops, active
/// transfers are cancelled and marked as waiting while preserving their progress;
/// when it returns, the same order is restored and transfers resume instead of
/// restarting from zero.
#[allow(clippy::too_many_arguments)]
async fn network_monitor(
    state: Arc<RwLock<EngineSnapshot>>,
    notifier: Arc<Notifier>,
    wake: Arc<Notify>,
    download_wake: Arc<Notify>,
    cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    download_cancel_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    target_slot: Arc<Mutex<Option<Target>>>,
    session_slot: Arc<Mutex<Option<Arc<FileSession>>>>,
    persist: PersistHandles,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
) {
    loop {
        let online = probe_network(current_dc_addrs(&session_slot)).await;
        let target_ready = target_slot.lock().is_some();
        let mut changed = false;
        let mut cancel_ids: Vec<u64> = Vec::new();
        let mut dl_cancel_ids: Vec<u64> = Vec::new();
        let mut resume_queue = false;
        let mut resume_downloads = false;
        let mut notify_restored = false;
        let mut persist_state = false;
        {
            let mut state = state.write();
            let was_online = state.network_online;
            if state.network_online != online {
                state.network_online = online;
                changed = true;
            }
            if !online {
                let authenticated = state.auth.is_authenticated();
                let active_upload = state.queue.iter().any(|item| item.status.is_active());
                if authenticated && (state.queue_running || active_upload) {
                    state.queue_running = false;
                    state.auto_paused = true;
                    state.auto_pause_reason =
                        Some("Internet connection lost. Uploads resume automatically.".into());
                    state.aggregate_speed = 0.0;
                    for item in &mut state.queue {
                        if item.status.is_active() {
                            item.status = ItemStatus::Waiting;
                            item.speed_bps = 0.0;
                            item.error =
                                Some("Waiting for the internet connection to return".into());
                            cancel_ids.push(item.id);
                        }
                    }
                    changed = true;
                    persist_state = true;
                }
                if authenticated
                    && state
                        .downloads
                        .iter()
                        .any(|item| item.status == DownloadStatus::Downloading)
                {
                    for item in &mut state.downloads {
                        if item.status == DownloadStatus::Downloading {
                            item.status = DownloadStatus::Waiting;
                            item.speed_bps = 0.0;
                            item.error =
                                Some("Waiting for the internet connection to return".into());
                            dl_cancel_ids.push(item.id);
                        }
                    }
                    changed = true;
                    persist_state = true;
                }
            } else {
                if !was_online || !state.auth.is_authenticated() {
                    notify_restored = true;
                }
                if state.auto_paused && state.auth.is_authenticated() {
                    for item in &mut state.queue {
                        if item.status == ItemStatus::Waiting {
                            item.status = ItemStatus::Pending;
                            item.speed_bps = 0.0;
                            item.error = None;
                            item.retry_at = None;
                        }
                    }
                    state.auto_paused = false;
                    state.auto_pause_reason = None;
                    let has_work = state.queue.iter().any(|item| {
                        matches!(item.status, ItemStatus::Pending | ItemStatus::RateLimited)
                    });
                    if has_work && target_ready {
                        state.queue_running = true;
                        resume_queue = true;
                    }
                    changed = true;
                    persist_state = true;
                }
                if state.auth.is_authenticated() {
                    for item in &mut state.downloads {
                        if item.status == DownloadStatus::Waiting {
                            item.status = DownloadStatus::Queued;
                            item.speed_bps = 0.0;
                            item.error = None;
                            resume_downloads = true;
                            changed = true;
                            persist_state = true;
                        }
                    }
                    resume_downloads |= state
                        .downloads
                        .iter()
                        .any(|item| item.status == DownloadStatus::Queued);
                }
            }
        }
        for id in cancel_ids {
            if let Some(token) = cancel_tokens.lock().get(&id) {
                token.cancel();
            }
        }
        for id in dl_cancel_ids {
            if let Some(token) = download_cancel_tokens.lock().get(&id) {
                token.cancel();
            }
        }
        if persist_state {
            save_queue(&persist, &state);
            save_downloads(&persist, &state);
        }
        if notify_restored {
            let _ = internal_tx.send(InternalEvent::NetworkRestored);
        }
        if notify_restored || resume_downloads {
            download_wake.notify_one();
        }
        if changed {
            notifier.notify();
        }
        if resume_queue {
            wake.notify_one();
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
}

/// Starts the engine task. Must be called from within a Tokio runtime.
pub fn start(paths: AppPaths) -> EngineHandle {
    Engine::start(paths)
}

/// Telegram stores users, small groups and channels in separate identifier
/// namespaces, so their bare numeric IDs can collide. The UI key keeps the
/// namespace packed into it; using a bare ID here could silently route an
/// upload to a different peer with the same number.
const SELF_CHAT_KEY: i64 = i64::MIN;

fn chat_key(id: PeerId) -> i64 {
    id.bot_api_dialog_id().unwrap_or(SELF_CHAT_KEY)
}

/// Telegram's two-step hint is server-supplied text. Apply the same bidi and
/// control-character filtering as chat names before it reaches the login UI.
fn clean_hint(hint: Option<&str>) -> Option<String> {
    hint.map(clean_display_text).filter(|hint| !hint.is_empty())
}

fn clamp_caption(caption: String) -> String {
    // BUG-FIX: Strip Unicode bidirectional override, invisible tag, and unsafe
    // control characters from captions (preserving standard newlines and tabs).
    let sanitized: String = caption
        .chars()
        .filter(|ch| {
            !is_unsafe_invisible_or_bidi(*ch) && (!ch.is_control() || matches!(ch, '\n' | '\t'))
        })
        .collect();
    if sanitized.chars().count() <= MAX_CAPTION_CHARS {
        sanitized
    } else {
        sanitized.chars().take(MAX_CAPTION_CHARS).collect()
    }
}

fn clean_title(input: &str, fallback: &str) -> String {
    let cleaned = clean_display_text(input);
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn account_from_user(user: &User) -> AccountInfo {
    AccountInfo {
        id: chat_key(user.id()),
        name: clean_title(&user.full_name(), "Telegram account"),
        username: user.username().map(ToOwned::to_owned),
        phone: user.phone().map(ToOwned::to_owned),
    }
}

fn sort_chats(chats: &mut [(ChatSummary, PeerRef)]) {
    chats.sort_by(|(left, _), (right, _)| {
        chat_rank(left.kind)
            .cmp(&chat_rank(right.kind))
            .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
    });
}

fn chat_rank(kind: ChatKind) -> u8 {
    match kind {
        ChatKind::Saved => 0,
        ChatKind::Group => 1,
        ChatKind::Channel => 2,
        ChatKind::Community => 3,
        ChatKind::User => 4,
    }
}

async fn gather_dialogs(
    client: &Client,
    self_peer: Option<PeerRef>,
) -> Result<(Vec<(ChatSummary, PeerRef)>, Vec<ChatFolder>), String> {
    let entries = collect_dialogs(client).await?;
    let mut chats = Vec::with_capacity(entries.len() + 1);
    let mut meta_by_id = HashMap::with_capacity(entries.len() + 1);
    for (summary, peer_ref, meta) in entries {
        meta_by_id.insert(summary.id, meta);
        chats.push((summary, peer_ref));
    }
    if let Some(peer) = self_peer {
        let id = chat_key(peer.id);
        if !chats.iter().any(|(chat, _)| chat.id == id) {
            meta_by_id.insert(id, DialogMeta::default());
            chats.push((
                ChatSummary {
                    id,
                    title: "Saved Messages".into(),
                    username: None,
                    kind: ChatKind::Saved,
                    forum: false,
                    created_by_me: true,
                    archived: false,
                    unread_count: 0,
                    muted: false,
                },
                peer,
            ));
        }
    }
    sort_chats(&mut chats);
    let folders = gather_folders(client, &chats, &meta_by_id).await;
    Ok((chats, folders))
}

#[derive(Clone, Copy, Default)]
struct DialogMeta {
    is_bot: bool,
    is_contact: bool,
}

#[allow(clippy::too_many_arguments)]
fn install_dialogs(
    state: &Arc<RwLock<EngineSnapshot>>,
    peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    contact_peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    call_peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    target_slot: &Arc<Mutex<Option<Target>>>,
    chats: Vec<(ChatSummary, PeerRef)>,
    folders: Vec<ChatFolder>,
    expected_account: Option<i64>,
) {
    let mut summaries = Vec::with_capacity(chats.len());
    let mut refs = HashMap::with_capacity(chats.len());
    for (chat, peer_ref) in chats {
        refs.insert(chat.id, peer_ref);
        summaries.push(chat);
    }

    // A dialog page can arrive after sign-out or after a different account
    // signs in. Do not let that stale task restore old peers or route uploads
    // to the previous account's chats. The identity check and installation
    // happen under one write lock so the account cannot change in between.
    let mut state = state.write();
    if !state.auth.is_authenticated()
        || state.account.as_ref().map(|account| account.id) != expected_account
    {
        return;
    }
    for (id, peer_ref) in contact_peer_refs.lock().iter() {
        refs.entry(*id).or_insert(*peer_ref);
    }
    for (id, peer_ref) in call_peer_refs.lock().iter() {
        refs.entry(*id).or_insert(*peer_ref);
    }
    *peer_refs.lock() = refs;
    state.chats = summaries;
    state.folders = folders;
    state.chats_loading = false;
    state.chats_error = None;
    let selection_missing = state.selected_chat.is_none_or(|id| {
        !state.chats.iter().any(|chat| chat.id == id)
            && !state.contacts.iter().any(|contact| contact.id == id)
            && !state.calls.iter().any(|call| call.peer_id == id)
    });
    if selection_missing {
        // A refresh can remove the selected chat (left, deleted, or hidden in a
        // different account). Clear the upload target too, otherwise the queue
        // could still send to a destination the UI no longer shows.
        state.selected_chat = None;
        state.selected_topic = None;
        state.topics.clear();
        target_slot.lock().take();
    }
}

fn install_contacts(
    state: &Arc<RwLock<EngineSnapshot>>,
    peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    contact_peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    entries: Vec<(ContactSummary, PeerRef)>,
    expected_account: Option<i64>,
) {
    let mut summaries = Vec::with_capacity(entries.len());
    let mut c_refs = HashMap::with_capacity(entries.len());
    for (contact, peer_ref) in entries {
        c_refs.insert(contact.id, peer_ref);
        summaries.push(contact);
    }
    let mut state = state.write();
    if !state.auth.is_authenticated()
        || state.account.as_ref().map(|account| account.id) != expected_account
    {
        return;
    }
    peer_refs
        .lock()
        .extend(c_refs.iter().map(|(k, v)| (*k, *v)));
    *contact_peer_refs.lock() = c_refs;
    state.contacts = summaries;
    state.contacts_loading = false;
    state.contacts_error = None;
}

fn install_calls(
    state: &Arc<RwLock<EngineSnapshot>>,
    peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    call_peer_refs: &Arc<Mutex<HashMap<i64, PeerRef>>>,
    calls: Vec<CallSummary>,
    call_refs: Vec<(i64, PeerRef)>,
    expected_account: Option<i64>,
) {
    let c_refs: HashMap<i64, PeerRef> = call_refs.into_iter().collect();
    let mut state = state.write();
    if !state.auth.is_authenticated()
        || state.account.as_ref().map(|account| account.id) != expected_account
    {
        return;
    }
    peer_refs
        .lock()
        .extend(c_refs.iter().map(|(k, v)| (*k, *v)));
    *call_peer_refs.lock() = c_refs;
    state.calls = calls;
    state.calls_loading = false;
    state.calls_error = None;
}

fn created_channel_id(updates: &tl::enums::Updates) -> Option<i64> {
    let list = match updates {
        tl::enums::Updates::Updates(updates) => &updates.updates,
        tl::enums::Updates::Combined(updates) => &updates.updates,
        _ => return None,
    };
    list.iter().find_map(|update| match update {
        // The update carries the bare channel ID; convert it to the same
        // namespace-tagged key used by the destination list.
        tl::enums::Update::Channel(update) => PeerId::channel(update.channel_id).map(chat_key),
        _ => None,
    })
}

async fn collect_dialogs(
    client: &Client,
) -> Result<Vec<(ChatSummary, PeerRef, DialogMeta)>, String> {
    let mut dialogs = client.iter_dialogs();
    let mut chats = Vec::new();
    let mut scanned = 0usize;
    while let Some(dialog) = dialogs
        .next()
        .await
        .map_err(|error| format!("Could not load chats: {error}"))?
    {
        scanned += 1;
        if chats.len() >= MAX_DIALOGS || scanned > MAX_SCANNED_DIALOGS {
            break;
        }
        if matches!(dialog.peer(), Peer::User(u) if u.deleted()) {
            continue;
        }
        let (summary, meta) = summarize_dialog(&dialog);
        chats.push((summary, dialog.peer_ref(), meta));
    }
    Ok(chats)
}

fn dialog_unread_and_muted(raw: &tl::enums::Dialog, now: i32) -> (u32, bool) {
    match raw {
        tl::enums::Dialog::Dialog(d) => {
            let unread = u32::try_from(d.unread_count.max(0)).unwrap_or(0);
            let unread = if unread == 0 && d.unread_mark {
                1
            } else {
                unread
            };
            let tl::enums::PeerNotifySettings::Settings(ns) = &d.notify_settings;
            let muted = ns.silent == Some(true) || ns.mute_until.is_some_and(|until| until > now);
            (unread, muted)
        }
        _ => (0, false),
    }
}

fn summarize_dialog(dialog: &grammers_client::peer::Dialog) -> (ChatSummary, DialogMeta) {
    let peer = dialog.peer();
    let id = chat_key(peer.id());
    let username = peer.username().map(ToOwned::to_owned);
    let archived = matches!(
        &dialog.raw,
        tl::enums::Dialog::Dialog(d) if d.folder_id == Some(1)
    );
    let (unread_count, muted) = dialog_unread_and_muted(&dialog.raw, now_unix() as i32);

    match peer {
        Peer::User(user) => {
            let saved = user.is_self();
            let meta = DialogMeta {
                is_bot: user.is_bot(),
                is_contact: user.contact(),
            };
            let summary = ChatSummary {
                id,
                title: if saved {
                    "Saved Messages".into()
                } else {
                    clean_title(&user.full_name(), "Telegram user")
                },
                username,
                kind: if saved {
                    ChatKind::Saved
                } else {
                    ChatKind::User
                },
                forum: false,
                created_by_me: saved,
                archived,
                unread_count,
                muted,
            };
            (summary, meta)
        }
        Peer::Group(group) => {
            let (forum, created) = match &group.raw {
                tl::enums::Chat::Channel(channel) => (channel.forum, channel.creator),
                tl::enums::Chat::ChannelForbidden(_) => (false, false),
                tl::enums::Chat::Chat(chat) => (false, chat.creator),
                _ => (false, false),
            };
            let summary = ChatSummary {
                id,
                title: clean_title(group.title().unwrap_or(""), "Untitled group"),
                username,
                kind: ChatKind::Group,
                forum,
                created_by_me: created,
                archived,
                unread_count,
                muted,
            };
            (summary, DialogMeta::default())
        }
        Peer::Channel(channel) => (
            ChatSummary {
                id,
                title: clean_title(channel.title(), "Untitled channel"),
                username,
                kind: ChatKind::Channel,
                forum: channel.raw.forum,
                created_by_me: channel.raw.creator,
                archived,
                unread_count,
                muted,
            },
            DialogMeta::default(),
        ),
        Peer::Community(community) => (
            ChatSummary {
                id,
                title: clean_title(community.title(), "Untitled group"),
                username,
                kind: ChatKind::Community,
                forum: false,
                created_by_me: community.raw.creator,
                archived,
                unread_count,
                muted,
            },
            DialogMeta::default(),
        ),
    }
}

fn input_peer_to_chat_key(peer: &tl::enums::InputPeer) -> Option<i64> {
    match peer {
        tl::enums::InputPeer::PeerSelf => Some(SELF_CHAT_KEY),
        tl::enums::InputPeer::Chat(c) => PeerId::chat(c.chat_id).map(chat_key),
        tl::enums::InputPeer::Channel(c) => PeerId::channel(c.channel_id).map(chat_key),
        tl::enums::InputPeer::User(u) => PeerId::user(u.user_id).map(chat_key),
        tl::enums::InputPeer::ChannelFromMessage(c) => PeerId::channel(c.channel_id).map(chat_key),
        tl::enums::InputPeer::UserFromMessage(u) => PeerId::user(u.user_id).map(chat_key),
        tl::enums::InputPeer::Empty => None,
    }
}

fn text_with_entities_str(val: &tl::enums::TextWithEntities) -> &str {
    let tl::enums::TextWithEntities::Entities(inner) = val;
    &inner.text
}

struct FolderFilterFlags<'a> {
    title: &'a str,
    emoticon: Option<&'a str>,
    contacts: bool,
    non_contacts: bool,
    groups: bool,
    broadcasts: bool,
    bots: bool,
    exclude_read: bool,
    exclude_muted: bool,
}

fn classify_folder_icon(flags: &FolderFilterFlags<'_>) -> FolderIconKind {
    if let Some(emo) = flags.emoticon {
        let icon = match emo.trim() {
            "\u{1F4AC}" | "\u{1F5E8}" => Some(FolderIconKind::Chats),
            "\u{1F465}" | "\u{1F46B}" => Some(FolderIconKind::Groups),
            "\u{1F4E2}" | "\u{1F4F0}" => Some(FolderIconKind::Channels),
            "\u{1F916}" => Some(FolderIconKind::Bots),
            "\u{1F464}" => Some(FolderIconKind::Contacts),
            "\u{2705}" | "\u{1F514}" | "\u{1F4EB}" => Some(FolderIconKind::Unread),
            "\u{1F4BC}" | "\u{1F4C1}" | "\u{1F4C2}" => Some(FolderIconKind::Work),
            "\u{1F4DA}" | "\u{1F393}" | "\u{1F4D6}" => Some(FolderIconKind::Study),
            "\u{2B50}" | "\u{1F31F}" | "\u{2764}" => Some(FolderIconKind::Star),
            "\u{1F3E0}" => Some(FolderIconKind::Home),
            "\u{1F3B5}" | "\u{1F3A7}" => Some(FolderIconKind::Music),
            "\u{1F3AE}" => Some(FolderIconKind::Game),
            _ => None,
        };
        if let Some(found) = icon {
            return found;
        }
    }
    let lower = flags.title.to_lowercase();
    if lower.contains("unread") {
        return FolderIconKind::Unread;
    }
    if lower.contains("bot") {
        return FolderIconKind::Bots;
    }
    if lower.contains("course") || lower.contains("study") || lower.contains("learn") {
        return FolderIconKind::Study;
    }
    if lower.contains("work") || lower.contains("job") || lower.contains("office") {
        return FolderIconKind::Work;
    }
    if lower.contains("channel") || lower.contains("news") {
        return FolderIconKind::Channels;
    }
    if lower.contains("group") || lower.contains("communit") {
        return FolderIconKind::Groups;
    }
    if lower.contains("music") || lower.contains("audio") {
        return FolderIconKind::Music;
    }
    if lower.contains("game") {
        return FolderIconKind::Game;
    }
    if lower.contains("star") || lower.contains("fav") {
        return FolderIconKind::Star;
    }
    if flags.exclude_read && flags.exclude_muted {
        return FolderIconKind::Unmuted;
    }
    if flags.exclude_read {
        return FolderIconKind::Unread;
    }
    if flags.bots && !flags.groups && !flags.broadcasts && !flags.contacts {
        return FolderIconKind::Bots;
    }
    if flags.broadcasts && !flags.groups && !flags.contacts && !flags.bots {
        return FolderIconKind::Channels;
    }
    if flags.groups && !flags.broadcasts && !flags.contacts && !flags.bots {
        return FolderIconKind::Groups;
    }
    if flags.contacts && !flags.groups && !flags.broadcasts && !flags.bots && !flags.non_contacts {
        return FolderIconKind::Contacts;
    }
    if flags.contacts || flags.non_contacts {
        return FolderIconKind::Chats;
    }
    FolderIconKind::Custom
}

fn summarize_folder_unread(chat_ids: &[i64], chats: &[(ChatSummary, PeerRef)]) -> (u32, bool) {
    let mut unread_total: u32 = 0;
    let mut has_unmuted = false;
    for (chat, _) in chats {
        if chat.unread_count > 0 && chat_ids.contains(&chat.id) {
            unread_total = unread_total.saturating_add(chat.unread_count);
            if !chat.muted {
                has_unmuted = true;
            }
        }
    }
    (unread_total, has_unmuted)
}

fn folder_matches_chat(
    chat: &ChatSummary,
    meta: DialogMeta,
    f: &tl::types::DialogFilter,
    included: &HashSet<i64>,
    excluded: &HashSet<i64>,
) -> bool {
    if excluded.contains(&chat.id) {
        return false;
    }
    if included.contains(&chat.id) {
        return true;
    }
    let category = match chat.kind {
        ChatKind::Group | ChatKind::Community => f.groups,
        ChatKind::Channel => f.broadcasts,
        ChatKind::Saved => f.contacts || f.non_contacts,
        ChatKind::User => {
            (f.bots && meta.is_bot)
                || (f.contacts && !meta.is_bot && meta.is_contact)
                || (f.non_contacts && !meta.is_bot && !meta.is_contact)
        }
    };
    if !category {
        return false;
    }
    if f.exclude_archived && chat.archived {
        return false;
    }
    if f.exclude_read && chat.unread_count == 0 {
        return false;
    }
    if f.exclude_muted && chat.muted {
        return false;
    }
    true
}

async fn gather_folders(
    client: &Client,
    chats: &[(ChatSummary, PeerRef)],
    meta_by_id: &HashMap<i64, DialogMeta>,
) -> Vec<ChatFolder> {
    let Ok(response) = client
        .invoke(&tl::functions::messages::GetDialogFilters {})
        .await
    else {
        return Vec::new();
    };
    let tl::enums::messages::DialogFilters::Filters(result) = response;
    let mut folders = Vec::new();
    for filter in result.filters {
        match filter {
            tl::enums::DialogFilter::Default => {}
            tl::enums::DialogFilter::Filter(f) => {
                let title = clean_display_text(text_with_entities_str(&f.title));
                if title.is_empty() {
                    continue;
                }
                let included: HashSet<i64> = f
                    .pinned_peers
                    .iter()
                    .chain(f.include_peers.iter())
                    .filter_map(input_peer_to_chat_key)
                    .collect();
                let excluded: HashSet<i64> = f
                    .exclude_peers
                    .iter()
                    .filter_map(input_peer_to_chat_key)
                    .collect();

                let mut chat_ids = Vec::new();
                for (chat, _) in chats {
                    let meta = meta_by_id.get(&chat.id).copied().unwrap_or_default();
                    if folder_matches_chat(chat, meta, &f, &included, &excluded) {
                        chat_ids.push(chat.id);
                    }
                }
                let icon = classify_folder_icon(&FolderFilterFlags {
                    title: &title,
                    emoticon: f.emoticon.as_deref(),
                    contacts: f.contacts,
                    non_contacts: f.non_contacts,
                    groups: f.groups,
                    broadcasts: f.broadcasts,
                    bots: f.bots,
                    exclude_read: f.exclude_read,
                    exclude_muted: f.exclude_muted,
                });
                let (unread_count, has_unmuted_unread) = summarize_folder_unread(&chat_ids, chats);
                folders.push(ChatFolder {
                    id: f.id,
                    title,
                    chat_ids,
                    icon,
                    unread_count,
                    has_unmuted_unread,
                });
            }
            tl::enums::DialogFilter::Chatlist(c) => {
                let title = clean_display_text(text_with_entities_str(&c.title));
                if title.is_empty() {
                    continue;
                }
                let included: HashSet<i64> = c
                    .pinned_peers
                    .iter()
                    .chain(c.include_peers.iter())
                    .filter_map(input_peer_to_chat_key)
                    .collect();
                let chat_ids: Vec<i64> = chats
                    .iter()
                    .filter(|(chat, _)| included.contains(&chat.id))
                    .map(|(chat, _)| chat.id)
                    .collect();
                let icon = classify_folder_icon(&FolderFilterFlags {
                    title: &title,
                    emoticon: c.emoticon.as_deref(),
                    contacts: false,
                    non_contacts: false,
                    groups: true,
                    broadcasts: true,
                    bots: false,
                    exclude_read: false,
                    exclude_muted: false,
                });
                let (unread_count, has_unmuted_unread) = summarize_folder_unread(&chat_ids, chats);
                folders.push(ChatFolder {
                    id: c.id,
                    title,
                    chat_ids,
                    icon,
                    unread_count,
                    has_unmuted_unread,
                });
            }
        }
    }
    folders
}

fn format_user_status(status: Option<&tl::enums::UserStatus>, is_bot: bool) -> (bool, String) {
    if is_bot {
        return (false, "Bot".into());
    }
    match status {
        Some(tl::enums::UserStatus::Online(_)) => (true, "Online".into()),
        Some(tl::enums::UserStatus::Recently(_)) => (false, "Last seen recently".into()),
        Some(tl::enums::UserStatus::LastWeek(_)) => (false, "Last seen within a week".into()),
        Some(tl::enums::UserStatus::LastMonth(_)) => (false, "Last seen within a month".into()),
        Some(tl::enums::UserStatus::Offline(o)) => {
            let age = (now_unix() as i64).saturating_sub(o.was_online as i64);
            let label = if age < 3600 {
                let mins = (age / 60).max(1);
                format!("Last seen {mins}m ago")
            } else if age < 86_400 {
                format!("Last seen {}h ago", age / 3600)
            } else {
                format!("Last seen {}d ago", age / 86_400)
            };
            (false, label)
        }
        Some(tl::enums::UserStatus::Empty) | None => (false, "Telegram contact".into()),
    }
}

fn contact_from_tl_user(u: &tl::types::User) -> Option<ContactSummary> {
    if u.deleted || u.is_self {
        return None;
    }
    let peer_id = PeerId::user(u.id)?;
    let first = u.first_name.as_deref().unwrap_or("");
    let last = u.last_name.as_deref().unwrap_or("");
    let combined = format!("{first} {last}").trim().to_string();
    let username = u
        .username
        .as_deref()
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let name = clean_display_text(&combined);
    let name = if !name.is_empty() {
        name
    } else if let Some(handle) = &username {
        format!("@{handle}")
    } else {
        "Telegram user".into()
    };
    let phone = u
        .phone
        .as_deref()
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let (online, status_text) = format_user_status(u.status.as_ref(), u.bot);
    Some(ContactSummary {
        id: chat_key(peer_id),
        name,
        username,
        phone,
        is_mutual: u.mutual_contact,
        is_bot: u.bot,
        online,
        status_text,
    })
}

async fn gather_contacts(client: &Client) -> Result<Vec<(ContactSummary, PeerRef)>, String> {
    let response = client
        .invoke(&tl::functions::contacts::GetContacts { hash: 0 })
        .await
        .map_err(|error| format!("Could not load contacts: {error}"))?;
    let tl::enums::contacts::Contacts::Contacts(data) = response else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::with_capacity(data.users.len());
    for raw_user in data.users {
        let tl::enums::User::User(ref u) = raw_user else {
            continue;
        };
        let Some(summary) = contact_from_tl_user(u) else {
            continue;
        };
        if let Ok(Some(peer_ref)) = User::from_raw(client, raw_user).to_ref().await {
            entries.push((summary, peer_ref));
        }
    }
    entries.sort_by(|(a, _), (b, _)| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

fn call_from_service_message(
    msg: &tl::types::MessageService,
    users_by_id: &HashMap<i64, (String, Option<String>)>,
) -> Option<CallSummary> {
    let tl::enums::MessageAction::PhoneCall(call) = &msg.action else {
        return None;
    };
    let raw_user_id = match &msg.peer_id {
        tl::enums::Peer::User(u) => u.user_id,
        _ => return None,
    };
    let peer_id = PeerId::user(raw_user_id).map(chat_key)?;
    let (peer_name, username) = users_by_id
        .get(&raw_user_id)
        .cloned()
        .unwrap_or_else(|| ("Telegram call".into(), None));
    let direction = match call.reason {
        Some(tl::enums::PhoneCallDiscardReason::Missed) if !msg.out => CallDirection::Missed,
        Some(tl::enums::PhoneCallDiscardReason::Busy) if !msg.out => CallDirection::Missed,
        _ if msg.out => CallDirection::Outgoing,
        _ => CallDirection::Incoming,
    };
    Some(CallSummary {
        message_id: msg.id,
        peer_id,
        peer_name,
        username,
        video: call.video,
        direction,
        duration_secs: call.duration.and_then(|d| u32::try_from(d).ok()),
        date_unix: i64::from(msg.date),
    })
}

fn call_user_display(u: &tl::types::User) -> Option<(String, Option<String>)> {
    if u.is_self {
        return None;
    }
    if u.deleted {
        return Some(("Deleted Account".into(), None));
    }
    let first = u.first_name.as_deref().unwrap_or("");
    let last = u.last_name.as_deref().unwrap_or("");
    let combined = format!("{first} {last}").trim().to_string();
    let username = u
        .username
        .as_deref()
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let name = clean_display_text(&combined);
    let name = if !name.is_empty() {
        name
    } else if let Some(handle) = &username {
        format!("@{handle}")
    } else {
        "Telegram user".into()
    };
    Some((name, username))
}

async fn gather_calls(client: &Client) -> Result<(Vec<CallSummary>, Vec<(i64, PeerRef)>), String> {
    let req = tl::functions::messages::SearchGlobal {
        broadcasts_only: false,
        groups_only: false,
        users_only: false,
        folder_id: None,
        community: None,
        q: String::new(),
        filter: tl::enums::MessagesFilter::InputMessagesFilterPhoneCalls(
            tl::types::InputMessagesFilterPhoneCalls { missed: false },
        ),
        min_date: 0,
        max_date: 0,
        offset_rate: 0,
        offset_peer: tl::enums::InputPeer::Empty,
        offset_id: 0,
        limit: 50,
    };
    let response = client
        .invoke(&req)
        .await
        .map_err(|error| format!("Could not load call log: {error}"))?;
    let (messages, users) = match response {
        tl::enums::messages::Messages::Messages(m) => (m.messages, m.users),
        tl::enums::messages::Messages::Slice(m) => (m.messages, m.users),
        tl::enums::messages::Messages::ChannelMessages(m) => (m.messages, m.users),
        tl::enums::messages::Messages::NotModified(_) => (Vec::new(), Vec::new()),
    };
    let mut users_by_id = HashMap::with_capacity(users.len());
    let mut call_refs = Vec::with_capacity(users.len());
    for raw_user in users {
        if let tl::enums::User::User(ref u) = raw_user {
            if let Some(display) = call_user_display(u) {
                users_by_id.insert(u.id, display);
            }
            if !u.deleted
                && !u.is_self
                && let Some(pid) = PeerId::user(u.id)
                && let Ok(Some(peer_ref)) = User::from_raw(client, raw_user).to_ref().await
            {
                call_refs.push((chat_key(pid), peer_ref));
            }
        }
    }
    let mut calls = Vec::new();
    for raw_msg in messages {
        if let tl::enums::Message::Service(m) = raw_msg
            && let Some(entry) = call_from_service_message(&m, &users_by_id)
        {
            calls.push(entry);
        }
    }
    calls.sort_by_key(|a| std::cmp::Reverse(a.date_unix));
    Ok((calls, call_refs))
}

// The arguments describe one paginated Telegram request; splitting them into a
// struct would only move the same fields to the call site.
#[allow(clippy::too_many_arguments)]
async fn fetch_chat_files(
    client: &Client,
    peer: PeerRef,
    chat_id: i64,
    chat_title: &str,
    topic_id: Option<i32>,
    filter: ChatFileFilter,
    query: &str,
    offsets: [i32; 3],
    exhausted: [bool; 3],
) -> Result<
    (
        Vec<RemoteFileSummary>,
        Vec<(i32, Media)>,
        [i32; 3],
        [bool; 3],
        bool,
    ),
    String,
> {
    let tl_filters = chat_file_tl_filters(filter);

    let per_limit = if tl_filters.len() > 1 { 35 } else { 60 };
    let mut items = Vec::new();
    let mut media_pairs = Vec::new();
    let mut next_offsets = offsets;
    let mut next_exhausted = exhausted;
    let top_msg = topic_id.filter(|id| *id > 1);

    for (idx, tl_filter) in tl_filters.iter().enumerate() {
        if next_exhausted[idx] {
            continue;
        }
        let offset_id = next_offsets[idx];
        let req = tl::functions::messages::Search {
            peer: peer.into(),
            q: query.to_string(),
            from_id: None,
            saved_peer_id: None,
            saved_reaction: None,
            top_msg_id: top_msg,
            filter: tl_filter.clone(),
            min_date: 0,
            max_date: 0,
            offset_id,
            add_offset: 0,
            limit: per_limit,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };
        let res = client
            .invoke(&req)
            .await
            .map_err(|e| format!("Could not load chat files: {e}"))?;
        let (messages, filter_has_more) = match res {
            tl::enums::messages::Messages::Messages(m) => (m.messages, false),
            tl::enums::messages::Messages::Slice(m) => {
                let more = m.messages.len() >= per_limit as usize;
                (m.messages, more)
            }
            tl::enums::messages::Messages::ChannelMessages(m) => {
                let more = m.messages.len() >= per_limit as usize;
                (m.messages, more)
            }
            tl::enums::messages::Messages::NotModified(_) => {
                next_exhausted[idx] = true;
                continue;
            }
        };
        if !filter_has_more {
            next_exhausted[idx] = true;
        }
        let mut filter_min_id = i32::MAX;
        for raw_msg in messages {
            let tl::enums::Message::Message(msg) = raw_msg else {
                continue;
            };
            let msg_id = msg.id;
            if msg_id < filter_min_id {
                filter_min_id = msg_id;
            }
            let media = match msg.media {
                Some(tl::enums::MessageMedia::Document(doc)) => {
                    Media::Document(Document::from_raw_media(doc))
                }
                Some(tl::enums::MessageMedia::Photo(photo)) => {
                    Media::Photo(Photo::from_raw_media(photo))
                }
                _ => continue,
            };
            let date_unix = msg.date;
            let caption = clean_display_text(&msg.message);
            if let Some(item) =
                summarize_remote_media(msg_id, chat_id, chat_title, &media, &caption, date_unix)
            {
                items.push(item);
                media_pairs.push((msg_id, media));
            }
        }
        if filter_min_id != i32::MAX {
            next_offsets[idx] = filter_min_id;
        } else {
            next_exhausted[idx] = true;
        }
    }

    sort_chat_files_chronological(&mut items);
    let any_more = (0..tl_filters.len()).any(|idx| !next_exhausted[idx]);
    Ok((items, media_pairs, next_offsets, next_exhausted, any_more))
}

/// Media filters to search with. `All` needs three passes because Telegram has
/// no single filter that spans documents, photos/videos and music.
fn chat_file_tl_filters(filter: ChatFileFilter) -> Vec<tl::enums::MessagesFilter> {
    match filter {
        ChatFileFilter::All => vec![
            tl::enums::MessagesFilter::InputMessagesFilterDocument,
            tl::enums::MessagesFilter::InputMessagesFilterPhotoVideo,
            tl::enums::MessagesFilter::InputMessagesFilterMusic,
        ],
        ChatFileFilter::Documents => {
            vec![tl::enums::MessagesFilter::InputMessagesFilterDocument]
        }
        ChatFileFilter::Media => {
            vec![tl::enums::MessagesFilter::InputMessagesFilterPhotoVideo]
        }
        ChatFileFilter::Audio => {
            vec![tl::enums::MessagesFilter::InputMessagesFilterMusic]
        }
    }
}

/// Yardstick for how many hits a global search returns.
const MAX_GLOBAL_FILES: usize = 60;

/// Files matching `query` in any chat, group or channel the account can see.
async fn fetch_global_files(
    client: &Client,
    query: &str,
    filter: ChatFileFilter,
    titles: &HashMap<i64, String>,
) -> Result<Vec<RemoteFileSummary>, String> {
    let tl_filters = chat_file_tl_filters(filter);
    let per_limit = if tl_filters.len() > 1 {
        22
    } else {
        MAX_GLOBAL_FILES as i32
    };
    let mut items: Vec<RemoteFileSummary> = Vec::new();
    let mut seen: HashSet<(i64, i32)> = HashSet::new();
    let mut last_error: Option<String> = None;

    for tl_filter in tl_filters {
        let req = tl::functions::messages::SearchGlobal {
            broadcasts_only: false,
            groups_only: false,
            users_only: false,
            folder_id: None,
            community: None,
            q: query.to_string(),
            filter: tl_filter,
            min_date: 0,
            max_date: 0,
            offset_rate: 0,
            offset_peer: tl::enums::InputPeer::Empty,
            offset_id: 0,
            limit: per_limit,
        };
        let messages = match client.invoke(&req).await {
            Ok(tl::enums::messages::Messages::Messages(m)) => m.messages,
            Ok(tl::enums::messages::Messages::Slice(m)) => m.messages,
            Ok(tl::enums::messages::Messages::ChannelMessages(m)) => m.messages,
            Ok(tl::enums::messages::Messages::NotModified(_)) => Vec::new(),
            Err(err) => {
                last_error = Some(format!("Search failed: {err}"));
                continue;
            }
        };
        for raw_msg in messages {
            let tl::enums::Message::Message(msg) = raw_msg else {
                continue;
            };
            let Some(chat_id) = peer_chat_key(&msg.peer_id) else {
                continue;
            };
            // Skip unindexed User DM search hits that are not present in dialogs/titles.
            if matches!(msg.peer_id, tl::enums::Peer::User(_)) && !titles.contains_key(&chat_id) {
                continue;
            }
            let media = match msg.media {
                Some(tl::enums::MessageMedia::Document(doc)) => {
                    Media::Document(Document::from_raw_media(doc))
                }
                Some(tl::enums::MessageMedia::Photo(photo)) => {
                    Media::Photo(Photo::from_raw_media(photo))
                }
                _ => continue,
            };
            if items.len() >= MAX_GLOBAL_FILES {
                break;
            }
            if !seen.insert((chat_id, msg.id)) {
                continue;
            }
            let title = titles.get(&chat_id).cloned().unwrap_or_default();
            let caption = clean_display_text(&msg.message);
            if let Some(item) =
                summarize_remote_media(msg.id, chat_id, &title, &media, &caption, msg.date)
            {
                items.push(item);
            }
        }
        if items.len() >= MAX_GLOBAL_FILES {
            break;
        }
    }

    if items.is_empty()
        && let Some(err) = last_error
    {
        return Err(err);
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.date_unix));
    Ok(items)
}

/// Describes one downloadable document or photo. Returns `None` for media the
/// app cannot fetch (animated stickers, polls, geo, and so on).
fn summarize_remote_media(
    msg_id: i32,
    chat_id: i64,
    chat_title: &str,
    media: &Media,
    caption: &str,
    date_unix: i32,
) -> Option<RemoteFileSummary> {
    match media {
        Media::Document(doc) => {
            if doc.is_animated() {
                return None;
            }
            let mime = doc
                .mime_type()
                .unwrap_or("application/octet-stream")
                .to_string();
            let kind = classify_remote_mime(&mime);
            let raw_name = doc.name().unwrap_or("");
            let file_name = if raw_name.trim().is_empty() {
                format!("file_{msg_id}.{}", ext_for_mime(&mime))
            } else {
                clean_display_text(raw_name)
            };
            Some(RemoteFileSummary {
                message_id: msg_id,
                chat_id,
                chat_title: chat_title.to_string(),
                file_name,
                size: u64::try_from(doc.size().unwrap_or(0)).unwrap_or(0),
                mime,
                kind,
                caption: caption.to_string(),
                date_unix,
            })
        }
        Media::Photo(photo) => Some(RemoteFileSummary {
            message_id: msg_id,
            chat_id,
            chat_title: chat_title.to_string(),
            file_name: format!("photo_{msg_id}.jpg"),
            size: u64::try_from(photo.size().unwrap_or(0)).unwrap_or(0),
            mime: "image/jpeg".into(),
            kind: MediaKind::Image,
            caption: caption.to_string(),
            date_unix,
        }),
        _ => None,
    }
}

/// Namespace-tagged chat key for the peer a message was posted in.
fn peer_chat_key(peer: &tl::enums::Peer) -> Option<i64> {
    match peer {
        tl::enums::Peer::User(user) => PeerId::user(user.user_id).map(chat_key),
        tl::enums::Peer::Chat(chat) => PeerId::chat(chat.chat_id).map(chat_key),
        tl::enums::Peer::Channel(channel) => PeerId::channel(channel.channel_id).map(chat_key),
    }
}

fn classify_remote_mime(mime: &str) -> MediaKind {
    if mime.starts_with("image/") {
        MediaKind::Image
    } else if mime.starts_with("video/") {
        MediaKind::Video
    } else if mime.starts_with("audio/") {
        MediaKind::Audio
    } else {
        MediaKind::Document
    }
}

fn ext_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        _ => "bin",
    }
}
async fn fetch_topics(client: &Client, peer: PeerRef) -> Result<Vec<TopicSummary>, String> {
    let input: tl::enums::InputPeer = peer.into();
    let request = tl::functions::messages::GetForumTopics {
        peer: input,
        q: None,
        offset_date: 0,
        offset_id: 0,
        offset_topic: 0,
        limit: 100,
    };
    let response = client
        .invoke(&request)
        .await
        .map_err(|error| error.to_string())?;
    let tl::enums::messages::ForumTopics::Topics(result) = response;
    let mut topics: Vec<TopicSummary> = result
        .topics
        .into_iter()
        .filter_map(|topic| match topic {
            tl::enums::ForumTopic::Topic(topic) => Some(TopicSummary {
                id: topic.id,
                title: clean_display_text(&topic.title),
                closed: topic.closed,
            }),
            tl::enums::ForumTopic::Deleted(_) => None,
        })
        .filter(|topic| !topic.title.is_empty())
        .collect();
    topics.sort_by_key(|topic| topic.id);
    if !topics.iter().any(|topic| topic.id == 1) {
        topics.insert(
            0,
            TopicSummary {
                id: 1,
                title: "General".into(),
                closed: false,
            },
        );
    }
    Ok(topics)
}

async fn reconcile_saved_files_async(
    state: &Arc<RwLock<EngineSnapshot>>,
    notifier: &Arc<Notifier>,
    persist: &PersistHandles,
) {
    let (download_dir, visible_files, completed_downloads) = {
        let guard = state.read();
        if !guard.auth.is_authenticated() {
            return;
        }
        let mut visible = guard.chat_files.clone();
        visible.extend(guard.global_files.iter().cloned());
        let completed: Vec<(i64, i32, PathBuf)> = guard
            .downloads
            .iter()
            .filter(|item| item.status == DownloadStatus::Completed)
            .map(|item| (item.chat_id, item.message_id, item.dest_path.clone()))
            .collect();
        (guard.download_dir.clone(), visible, completed)
    };
    let catalog = persist.saved_catalog.lock().clone();
    let Ok(outcome) = tokio::task::spawn_blocking(move || {
        reconcile_saved_files_blocking(
            &download_dir,
            &visible_files,
            &completed_downloads,
            &catalog,
            ext_for_mime,
        )
    })
    .await
    else {
        return;
    };

    let (stale_removed, discovered) = {
        let mut catalog_guard = persist.saved_catalog.lock();
        let before_len = catalog_guard.len();
        for key in &outcome.stale_keys {
            catalog_guard.remove(key);
        }
        let stale_removed = catalog_guard.len() != before_len;
        let mut inserted = false;
        for (key, path) in &outcome.saved_files {
            if !catalog_guard.contains_key(key) {
                catalog_guard.insert(*key, path.clone());
                inserted = true;
            }
        }
        let merged = catalog_guard.clone();
        drop(catalog_guard);

        let mut guard = state.write();
        if !guard.auth.is_authenticated() {
            return;
        }
        let mut next_saved = merged;
        for (key, path) in guard.saved_files.iter() {
            if !outcome.stale_keys.contains(key) {
                next_saved.entry(*key).or_insert_with(|| path.clone());
            }
        }
        let changed = next_saved.len() != guard.saved_files.len() || !outcome.stale_keys.is_empty();
        guard.saved_files = Arc::new(next_saved);
        drop(guard);
        if changed {
            notifier.notify();
        }
        (stale_removed, inserted)
    };

    if stale_removed || discovered {
        save_downloads(persist, state);
    }
}

fn load_queue(paths: &AppPaths) -> (Vec<UploadItem>, u64, Option<i64>, bool) {
    load_persisted_queue(paths, clamp_caption, file_name_of)
}

fn should_clear_previous_account(
    last_account: Option<i64>,
    queue_owner: Option<i64>,
    account_id: i64,
) -> bool {
    last_account.is_some_and(|previous| previous != account_id)
        || queue_owner.is_some_and(|owner| owner != account_id)
}

fn recalculate_totals(state: &mut EngineSnapshot) {
    state.total_bytes = state.queue.iter().map(|item| item.size).sum();
    state.uploaded_bytes = state
        .queue
        .iter()
        .map(|item| item.uploaded.min(item.size))
        .sum();
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Default)]
struct ScanResult {
    files: Vec<ScannedFile>,
    skipped: usize,
    truncated: bool,
}

struct ScannedFile {
    path: PathBuf,
    canonical_path: PathBuf,
    file_name: String,
    size: u64,
    mime: String,
    kind: MediaKind,
}

fn scan_paths(paths: Vec<PathBuf>) -> ScanResult {
    let mut seen = HashSet::new();
    let mut collected = Vec::new();
    let mut truncated = false;
    for path in paths {
        if collected.len() >= MAX_QUEUE_ITEMS {
            truncated = true;
            break;
        }
        if !is_safe_local_path(&path) {
            continue;
        }
        let Ok(path) = std::path::absolute(&path) else {
            continue;
        };
        if !is_safe_local_path(&path) {
            continue;
        }
        let Ok(root) = std::fs::canonicalize(&path) else {
            continue;
        };
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link(&metadata) {
            continue;
        }
        walk(&path, &root, &mut collected, &mut seen, &mut truncated, 0);
    }
    natural::sort_paths(&mut collected);

    let mut result = ScanResult {
        files: Vec::new(),
        skipped: 0,
        truncated,
    };
    for path in collected {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            result.skipped += 1;
            continue;
        };
        if is_link(&metadata)
            || !metadata.is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_FILE_SIZE
        {
            result.skipped += 1;
            continue;
        }
        let Ok(canonical_path) = std::fs::canonicalize(&path) else {
            result.skipped += 1;
            continue;
        };
        match uploader_media::probe(&path) {
            Ok(probe) => {
                let display_name = clean_display_text(&probe.file_name);
                result.files.push(ScannedFile {
                    file_name: if display_name.is_empty() {
                        "file".into()
                    } else {
                        display_name
                    },
                    path,
                    canonical_path,
                    size: probe.size,
                    mime: probe.mime,
                    kind: probe.kind,
                });
            }
            Err(_) => result.skipped += 1,
        }
    }
    result
}

fn walk(
    path: &Path,
    root: &Path,
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    truncated: &mut bool,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if out.len() >= MAX_QUEUE_ITEMS || seen.len() >= MAX_WALK_ENTRIES {
        *truncated = true;
        return;
    }
    if !is_safe_local_path(path) {
        return;
    }
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    // Directory junctions and symbolic links are reparse points. Following one
    // would let a folder selected for upload pull in files from anywhere the
    // user can read (for example the rest of their profile).
    if is_link(&metadata) {
        return;
    }
    if metadata.is_file() {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            return;
        };
        // Defense in depth: never queue a file whose real target is outside the
        // selected root, even if a reparse point somehow slipped through.
        if !canonical.starts_with(root) {
            return;
        }
        if seen.insert(canonical) {
            out.push(path.to_path_buf());
        }
        return;
    }
    if !metadata.is_dir() {
        return;
    }
    // Check the real directory target before descending. A directory junction
    // inside the selected folder (which Windows may not classify as a symbolic
    // link) could otherwise make the scan walk an unrelated, huge tree even
    // though its files are later rejected. Canonicalizing also deduplicates
    // junction loops inside the selected root.
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return;
    };
    if !canonical.starts_with(root) || !seen.insert(canonical) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_QUEUE_ITEMS || seen.len() >= MAX_WALK_ENTRIES {
            *truncated = true;
            break;
        }
        walk(&entry.path(), root, out, seen, truncated, depth + 1);
    }
}

/// True for symbolic links and directory junctions on Windows. Cloud
/// placeholders (for example OneDrive files on demand) are reparse points too,
/// but `FileType::is_symlink` deliberately excludes them so they stay uploadable.
fn is_link(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

struct SelfAvatarDownload {
    photo_id: i64,
    dc_id: i32,
}

impl Downloadable for SelfAvatarDownload {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(tl::enums::InputFileLocation::InputPeerPhotoFileLocation(
            tl::types::InputPeerPhotoFileLocation {
                big: true,
                peer: tl::enums::InputPeer::PeerSelf,
                photo_id: self.photo_id,
            },
        ))
    }

    fn dc_id(&self) -> Option<i32> {
        (self.dc_id > 0).then_some(self.dc_id)
    }
}

fn friendly_profile_rpc_error(error: &InvocationError, fallback: &str) -> String {
    match error {
        InvocationError::Rpc(rpc) => map_profile_rpc_code(&rpc.name, rpc.value, fallback),
        other => format!("{fallback}: {other}"),
    }
}

fn map_profile_rpc_code(name: &str, value: Option<u32>, fallback: &str) -> String {
    match name {
        "USERNAME_OCCUPIED" => "That username is already taken.".into(),
        "USERNAME_INVALID" => "Username must be 5 to 32 letters, numbers, or underscores.".into(),
        "USERNAME_PURCHASE_AVAILABLE" => {
            "That username is reserved on Fragment and cannot be claimed here.".into()
        }
        "PHOTO_EXT_INVALID" | "IMAGE_PROCESS_FAILED" => {
            "Telegram rejected that photo format. Choose another PNG or JPEG image.".into()
        }
        "PHOTO_INVALID" | "PHOTO_CROP_SIZE_SMALL" => {
            "Photo is too small or invalid. Choose a larger image.".into()
        }
        "FLOOD_WAIT" => match value {
            Some(secs) => format!("Too many profile changes. Wait {secs}s and try again."),
            None => "Too many profile changes. Please wait a moment and try again.".into(),
        },
        _ => format!("{fallback}: {name}"),
    }
}

fn sort_chat_files_chronological(files: &mut [RemoteFileSummary]) {
    files.sort_by_key(|file| file.message_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::write_json_atomic;
    use crate::persist::{PersistedItem, PersistedQueue};

    #[test]
    fn pluralizes_correctly() {
        assert_eq!(format!("1 file{}", plural(1)), "1 file");
        assert_eq!(format!("2 file{}", plural(2)), "2 files");
    }

    #[test]
    fn profile_rpc_errors_map_to_user_messages() {
        assert!(
            map_profile_rpc_code("USERNAME_OCCUPIED", None, "fallback").contains("already taken")
        );
        assert!(map_profile_rpc_code("FLOOD_WAIT", Some(15), "fallback").contains("15s"));
    }

    #[test]
    fn chat_ranking_places_groups_before_users() {
        assert!(chat_rank(ChatKind::Saved) < chat_rank(ChatKind::Group));
        assert!(chat_rank(ChatKind::Channel) < chat_rank(ChatKind::User));
    }

    #[test]
    fn peer_keys_keep_user_chat_and_channel_namespaces_distinct() {
        let user = chat_key(PeerId::user(123).unwrap());
        let chat = chat_key(PeerId::chat(123).unwrap());
        let channel = chat_key(PeerId::channel(123).unwrap());
        assert_ne!(user, chat);
        assert_ne!(chat, channel);
        assert_ne!(user, channel);
        assert_ne!(chat_key(PeerId::self_user()), user);
    }

    #[test]
    fn two_factor_hint_is_sanitized_before_display() {
        let hint = clean_hint(Some("Bank\u{202E}\ncode")).expect("hint");
        assert_eq!(hint, "Bank code");
        assert_eq!(clean_hint(Some("\u{202E}\n")), None);
    }

    #[test]
    fn queue_owner_mismatch_is_detected() {
        // A restart has no previous in-memory account, so the persisted queue
        // owner is the only evidence that the queue belongs to someone else.
        assert!(should_clear_previous_account(None, Some(1), 2));
        assert!(should_clear_previous_account(Some(1), Some(1), 2));
        assert!(should_clear_previous_account(Some(1), None, 2));
        // Same account, or a legacy queue with no recorded owner, is kept.
        assert!(!should_clear_previous_account(Some(2), Some(2), 2));
        assert!(!should_clear_previous_account(None, Some(2), 2));
        assert!(!should_clear_previous_account(None, None, 2));
        assert!(!should_clear_previous_account(Some(2), None, 2));
    }

    #[test]
    fn persisted_queue_records_its_account_owner() {
        let saved = PersistedQueue {
            items: Vec::new(),
            account_id: Some(77),
        };
        let json = serde_json::to_vec(&saved).unwrap();
        let loaded: PersistedQueue = serde_json::from_slice(&json).unwrap();
        assert_eq!(loaded.account_id, Some(77));

        let legacy: PersistedQueue = serde_json::from_slice(br#"{"items":[]}"#).unwrap();
        assert_eq!(legacy.account_id, None);
    }

    #[test]
    fn queue_owner_survives_a_restart_load() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-queue-owner-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let queue_path = dir.join("queue.json");
        let saved = PersistedQueue {
            items: Vec::new(),
            account_id: Some(42),
        };
        std::fs::write(&queue_path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let paths = AppPaths {
            dir: dir.clone(),
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: queue_path,
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
        };
        let (items, next_id, owner, corrupt) = load_queue(&paths);
        assert!(items.is_empty());
        assert_eq!(next_id, 1);
        assert_eq!(owner, Some(42));
        assert!(!corrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_queue_rejects_plaintext_downgrade_when_encrypted_state_exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-downgrade-queue-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = AppPaths {
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: dir.join("queue.json"),
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
            dir: dir.clone(),
        };
        let cfg = ApiConfig {
            api_id: 12345,
            api_hash: "0123456789abcdef0123456789abcdef".into(),
        };
        paths.save_config(&cfg).unwrap();

        let payload = dir.join("secret.txt");
        std::fs::write(&payload, b"secret").unwrap();
        let injected = PersistedQueue {
            items: vec![PersistedItem {
                path: payload,
                canonical_path: None,
                mode: UploadMode::Document,
                caption: String::new(),
                paused: false,
                resume: None,
            }],
            account_id: None,
        };
        std::fs::write(&paths.queue, serde_json::to_vec(&injected).unwrap()).unwrap();

        #[cfg(windows)]
        {
            let (items, _, _, corrupt) = load_queue(&paths);
            assert!(items.is_empty());
            assert!(corrupt);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_queue_preserves_manual_order_and_paused_status() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-queue-order-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("10_second_name.txt");
        let second = dir.join("2_first_name.txt");
        std::fs::write(&first, b"10").unwrap();
        std::fs::write(&second, b"2").unwrap();

        let paths = AppPaths {
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: dir.join("queue.json"),
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
            dir: dir.clone(),
        };
        let saved = PersistedQueue {
            items: vec![
                PersistedItem {
                    path: first.clone(),
                    canonical_path: std::fs::canonicalize(&first).ok(),
                    mode: UploadMode::Document,
                    caption: String::new(),
                    paused: true,
                    resume: None,
                },
                PersistedItem {
                    path: second.clone(),
                    canonical_path: std::fs::canonicalize(&second).ok(),
                    mode: UploadMode::Document,
                    caption: String::new(),
                    paused: false,
                    resume: None,
                },
            ],
            account_id: Some(99),
        };
        write_json_atomic(&paths.queue, &saved).unwrap();

        let (items, _, owner, corrupt) = load_queue(&paths);
        assert!(!corrupt);
        assert_eq!(owner, Some(99));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, first);
        assert_eq!(items[0].status, ItemStatus::Paused);
        assert_eq!(items[1].path, second);
        assert_eq!(items[1].status, ItemStatus::Pending);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caption_sanitization_strips_controls_and_unicode_tags() {
        let dirty = "Hello\x00\x1B[31m\u{E0041}\u{202E}\nWorld\t!";
        let cleaned = clamp_caption(dirty.into());
        assert_eq!(cleaned, "Hello[31m\nWorld\t!");
    }

    #[test]
    fn classify_folder_icon_matches_emoticon_flags_and_titles() {
        assert_eq!(
            classify_folder_icon(&FolderFilterFlags {
                title: "Courses",
                emoticon: None,
                contacts: false,
                non_contacts: false,
                groups: false,
                broadcasts: false,
                bots: false,
                exclude_read: false,
                exclude_muted: false,
            }),
            FolderIconKind::Study
        );
        assert_eq!(
            classify_folder_icon(&FolderFilterFlags {
                title: "Channels",
                emoticon: Some("\u{1F4E2}"),
                contacts: false,
                non_contacts: false,
                groups: false,
                broadcasts: true,
                bots: false,
                exclude_read: false,
                exclude_muted: false,
            }),
            FolderIconKind::Channels
        );
        assert_eq!(
            classify_folder_icon(&FolderFilterFlags {
                title: "Personal",
                emoticon: None,
                contacts: false,
                non_contacts: false,
                groups: false,
                broadcasts: false,
                bots: false,
                exclude_read: true,
                exclude_muted: false,
            }),
            FolderIconKind::Unread
        );
    }

    #[test]
    fn contact_from_tl_user_filters_self_deleted_and_sanitizes_fields() {
        let base = tl::types::User {
            is_self: false,
            contact: true,
            mutual_contact: true,
            deleted: false,
            bot: false,
            bot_chat_history: false,
            bot_nochats: false,
            verified: false,
            restricted: false,
            min: false,
            bot_inline_geo: false,
            support: false,
            scam: false,
            apply_min_photo: false,
            fake: false,
            bot_attach_menu: false,
            premium: false,
            attach_menu_enabled: false,
            bot_can_edit: false,
            close_friend: false,
            stories_hidden: false,
            stories_unavailable: false,
            contact_require_premium: false,
            bot_business: false,
            bot_has_main_app: false,
            bot_forum_view: false,
            bot_forum_can_manage_topics: false,
            bot_can_manage_bots: false,
            bot_guestchat: false,
            bot_guard: false,
            bot_forum_sidebar: false,
            id: 42,
            access_hash: Some(777),
            first_name: Some("Ada\u{202E}".into()),
            last_name: Some("Lovelace".into()),
            username: Some("ada".into()),
            phone: Some("15550101".into()),
            photo: None,
            status: Some(tl::enums::UserStatus::Online(tl::types::UserStatusOnline {
                expires: i32::MAX,
            })),
            bot_info_version: None,
            restriction_reason: None,
            bot_inline_placeholder: None,
            lang_code: None,
            emoji_status: None,
            usernames: None,
            stories_max_id: None,
            color: None,
            profile_color: None,
            bot_active_users: None,
            bot_verification_icon: None,
            send_paid_messages_stars: None,
            linked_community_id: None,
        };
        let contact = contact_from_tl_user(&base).unwrap();
        assert_eq!(contact.name, "Ada Lovelace");
        assert_eq!(contact.username.as_deref(), Some("ada"));
        assert!(contact.online);
        assert_eq!(contact.status_text, "Online");

        let mut deleted = base.clone();
        deleted.deleted = true;
        assert!(contact_from_tl_user(&deleted).is_none());

        let mut self_user = base;
        self_user.is_self = true;
        assert!(contact_from_tl_user(&self_user).is_none());
    }

    #[test]
    fn call_from_service_message_maps_directions_and_video() {
        let mut users = HashMap::new();
        users.insert(7, ("Grace Hopper".into(), Some("grace".into())));

        let missed = tl::types::MessageService {
            out: false,
            mentioned: false,
            media_unread: false,
            reactions_are_possible: false,
            silent: false,
            post: false,
            legacy: false,
            id: 100,
            from_id: None,
            peer_id: tl::enums::Peer::User(tl::types::PeerUser { user_id: 7 }),
            saved_peer_id: None,
            reply_to: None,
            date: 1_700_000_000,
            action: tl::enums::MessageAction::PhoneCall(tl::types::MessageActionPhoneCall {
                video: true,
                call_id: 99,
                reason: Some(tl::enums::PhoneCallDiscardReason::Missed),
                duration: None,
            }),
            reactions: None,
            ttl_period: None,
        };
        let parsed = call_from_service_message(&missed, &users).unwrap();
        assert_eq!(parsed.peer_name, "Grace Hopper");
        assert_eq!(parsed.direction, CallDirection::Missed);
        assert!(parsed.video);
        assert_eq!(parsed.duration_secs, None);

        let outgoing = tl::types::MessageService {
            out: true,
            action: tl::enums::MessageAction::PhoneCall(tl::types::MessageActionPhoneCall {
                video: false,
                call_id: 100,
                reason: Some(tl::enums::PhoneCallDiscardReason::Hangup),
                duration: Some(125),
            }),
            ..missed
        };
        let parsed_out = call_from_service_message(&outgoing, &users).unwrap();
        assert_eq!(parsed_out.direction, CallDirection::Outgoing);
        assert!(!parsed_out.video);
        assert_eq!(parsed_out.duration_secs, Some(125));
    }

    #[test]
    fn folder_matches_chat_enforces_exclusions_and_bot_flags() {
        let unread_group = ChatSummary {
            id: 1,
            title: "Active".into(),
            username: None,
            kind: ChatKind::Group,
            forum: false,
            created_by_me: false,
            archived: false,
            unread_count: 3,
            muted: false,
        };
        let muted_unread_group = ChatSummary {
            id: 2,
            muted: true,
            ..unread_group.clone()
        };
        let read_group = ChatSummary {
            id: 3,
            unread_count: 0,
            ..unread_group.clone()
        };
        let bot_user = ChatSummary {
            id: 4,
            title: "BotFather".into(),
            username: Some("BotFather".into()),
            kind: ChatKind::User,
            forum: false,
            created_by_me: false,
            archived: false,
            unread_count: 1,
            muted: false,
        };

        let filter = tl::types::DialogFilter {
            contacts: false,
            non_contacts: false,
            groups: true,
            broadcasts: false,
            bots: true,
            exclude_muted: true,
            exclude_read: true,
            exclude_archived: true,
            title_noanimate: false,
            id: 10,
            title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
                text: "Active".into(),
                entities: Vec::new(),
            }),
            emoticon: None,
            color: None,
            pinned_peers: Vec::new(),
            include_peers: Vec::new(),
            exclude_peers: Vec::new(),
        };
        let included = HashSet::from([3]);
        let excluded = HashSet::new();

        assert!(folder_matches_chat(
            &unread_group,
            DialogMeta::default(),
            &filter,
            &included,
            &excluded
        ));
        assert!(!folder_matches_chat(
            &muted_unread_group,
            DialogMeta::default(),
            &filter,
            &included,
            &excluded
        ));
        // Explicitly included chats bypass category exclusions unless in exclude_peers.
        assert!(folder_matches_chat(
            &read_group,
            DialogMeta::default(),
            &filter,
            &included,
            &excluded
        ));
        assert!(folder_matches_chat(
            &bot_user,
            DialogMeta {
                is_bot: true,
                is_contact: false
            },
            &filter,
            &HashSet::new(),
            &excluded
        ));
        assert!(!folder_matches_chat(
            &bot_user,
            DialogMeta {
                is_bot: false,
                is_contact: true
            },
            &filter,
            &HashSet::new(),
            &excluded
        ));
    }

    #[test]
    fn install_contacts_and_dialogs_preserve_non_contact_call_peer_refs() {
        use grammers_client::session::types::PeerAuth;

        let state = Arc::new(RwLock::new(EngineSnapshot {
            auth: AuthState::Authenticated,
            account: Some(AccountInfo {
                id: 10,
                name: "Tester".into(),
                username: None,
                phone: None,
            }),
            ..EngineSnapshot::default()
        }));
        let peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let contact_peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let call_peer_refs = Arc::new(Mutex::new(HashMap::new()));
        let target_slot = Arc::new(Mutex::new(None));

        let call_pid = PeerId::user(9001).unwrap();
        let call_key = chat_key(call_pid);
        let call_ref = PeerRef {
            id: call_pid,
            auth: PeerAuth::from_hash(111),
        };
        let contact_pid = PeerId::user(9002).unwrap();
        let contact_key = chat_key(contact_pid);
        let contact_ref = PeerRef {
            id: contact_pid,
            auth: PeerAuth::from_hash(222),
        };

        install_calls(
            &state,
            &peer_refs,
            &call_peer_refs,
            vec![CallSummary {
                message_id: 1,
                peer_id: call_key,
                peer_name: "Caller".into(),
                username: None,
                video: false,
                direction: CallDirection::Incoming,
                duration_secs: Some(30),
                date_unix: 1000,
            }],
            vec![(call_key, call_ref)],
            Some(10),
        );
        install_contacts(
            &state,
            &peer_refs,
            &contact_peer_refs,
            vec![(
                ContactSummary {
                    id: contact_key,
                    name: "Contact".into(),
                    username: None,
                    phone: None,
                    is_mutual: true,
                    is_bot: false,
                    online: true,
                    status_text: "Online".into(),
                },
                contact_ref,
            )],
            Some(10),
        );
        install_dialogs(
            &state,
            &peer_refs,
            &contact_peer_refs,
            &call_peer_refs,
            &target_slot,
            Vec::new(),
            Vec::new(),
            Some(10),
        );

        let refs = peer_refs.lock();
        assert_eq!(refs.get(&call_key), Some(&call_ref));
        assert_eq!(refs.get(&contact_key), Some(&contact_ref));
    }

    #[test]
    fn persisted_queue_and_downloads_preserve_partial_progress_and_disk_matches() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("amar-gram-persist-resume-{stamp}"));
        let dl_dir = dir.join("downloads");
        std::fs::create_dir_all(&dl_dir).unwrap();

        let paths = AppPaths {
            dir: dir.clone(),
            config: dir.join("config.json"),
            session: dir.join("session.json"),
            queue: dir.join("queue.json"),
            downloads: dir.join("downloads.json"),
            ui_prefs: dir.join("ui_prefs.json"),
        };

        // 1. Upload resume state survives save_queue -> load_queue.
        let upload_src = dir.join("lesson.mp4");
        let upload_bytes = vec![0xABu8; 1024 * 1024]; // 1 MiB = 2 parts of 512 KiB
        std::fs::write(&upload_src, &upload_bytes).unwrap();
        let mut resume = crate::types::UploadResumeState::new(
            777_888,
            512 * 1024,
            2,
            false,
            Some("0123456789abcdef0123456789abcdef".into()),
            now_unix(),
        );
        resume.mark_part_done(0);

        let handles = PersistHandles::new(paths.clone());
        let state = Arc::new(RwLock::new(EngineSnapshot {
            account: Some(AccountInfo {
                id: 55,
                name: "Test User".into(),
                username: None,
                phone: None,
            }),
            download_dir: dl_dir.clone(),
            queue: vec![UploadItem {
                id: 1,
                path: upload_src.clone(),
                canonical_path: std::fs::canonicalize(&upload_src).ok(),
                file_name: "lesson.mp4".into(),
                size: upload_bytes.len() as u64,
                mime: "video/mp4".into(),
                kind: MediaKind::Video,
                mode: UploadMode::Document,
                caption: String::new(),
                status: ItemStatus::Waiting,
                uploaded: 512 * 1024,
                speed_bps: 0.0,
                error: None,
                retry_at: None,
                message_id: None,
                resume: Some(resume),
            }],
            ..EngineSnapshot::default()
        }));
        save_queue(&handles, &state);
        let (reloaded_q, _, owner, q_corrupt) = load_queue(&paths);
        assert!(!q_corrupt);
        assert_eq!(owner, Some(55));
        assert_eq!(reloaded_q.len(), 1);
        assert_eq!(reloaded_q[0].uploaded, 512 * 1024);
        assert!(reloaded_q[0].resume.is_some());

        // 2. Partial download .part file aligns on reload and pre-existing disk files reconcile.
        let part_path = deterministic_part_path(&dl_dir, 1001, 42);
        std::fs::write(&part_path, vec![0xCDu8; 512 * 1024 + 12_345]).unwrap();
        let existing_video = dl_dir.join("existing_clip.mp4");
        std::fs::write(&existing_video, vec![0x11u8; 2048]).unwrap();

        {
            let mut guard = state.write();
            guard.downloads.push(DownloadItem {
                id: 1,
                chat_id: 1001,
                message_id: 42,
                file_name: "partial.mp4".into(),
                dest_path: dl_dir.join("partial.mp4"),
                part_path: Some(part_path.clone()),
                size: 2 * 1024 * 1024,
                kind: MediaKind::Video,
                status: DownloadStatus::Downloading,
                downloaded: 512 * 1024 + 12_345,
                speed_bps: 1000.0,
                error: None,
            });
        }
        save_downloads(&handles, &state);
        let loaded_dl = load_downloads(&paths);
        assert!(!loaded_dl.corrupt);
        assert_eq!(loaded_dl.account_id, Some(55));
        assert_eq!(loaded_dl.items.len(), 1);
        assert_eq!(loaded_dl.items[0].status, DownloadStatus::Queued);
        assert_eq!(loaded_dl.items[0].downloaded, 512 * 1024);

        let remote_visible = vec![
            RemoteFileSummary {
                chat_id: 1001,
                chat_title: "Course".into(),
                message_id: 99,
                file_name: "existing_clip.mp4".into(),
                size: 2048,
                mime: "video/mp4".into(),
                kind: MediaKind::Video,
                date_unix: 100,
                caption: String::new(),
            },
            RemoteFileSummary {
                chat_id: 1001,
                chat_title: "Course".into(),
                message_id: 100,
                file_name: "missing_clip.mp4".into(),
                size: 4096,
                mime: "video/mp4".into(),
                kind: MediaKind::Video,
                date_unix: 101,
                caption: String::new(),
            },
        ];
        let outcome = reconcile_saved_files_blocking(
            &dl_dir,
            &remote_visible,
            &[],
            &loaded_dl.catalog,
            ext_for_mime,
        );
        assert_eq!(outcome.saved_files.get(&(1001, 99)), Some(&existing_video));
        assert!(!outcome.saved_files.contains_key(&(1001, 100)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chat_files_sort_chronologically_oldest_first() {
        let make = |id: i32| RemoteFileSummary {
            chat_id: 1,
            chat_title: String::new(),
            message_id: id,
            file_name: format!("{id}.mp4"),
            size: 1024,
            mime: "video/mp4".into(),
            kind: MediaKind::Video,
            date_unix: id * 10,
            caption: String::new(),
        };
        let mut files = vec![make(142), make(101), make(139)];
        sort_chat_files_chronological(&mut files);
        let ids: Vec<i32> = files.into_iter().map(|f| f.message_id).collect();
        assert_eq!(ids, vec![101, 139, 142]);
    }
}
