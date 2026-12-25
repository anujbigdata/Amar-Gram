//! Main application shell: login wizard, destination browser, upload queue, chat files, downloads and inspector.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{
    Align, Align2, Color32, CornerRadius, Frame, Id, Layout, Margin, Order, RichText, Sense,
    Stroke, StrokeKind, TextEdit, TextStyle, Vec2, pos2, vec2,
};
use uploader_engine::{
    AppPaths, AudioFormat, AuthState, ChatFileFilter, ChatKind, ChatSummary, ContactSummary,
    DownloadItem, DownloadStatus, EngineCommand, EngineHandle, EngineSnapshot, ImageFormat,
    ItemStatus, NewChatKind, ParseMode, PersistedBackdrop, RemoteFileSummary, UiPrefs, UploadItem,
    UploadMode, VideoFormat, format_bytes, format_eta, format_speed, read_json, write_json_atomic,
};
use uploader_win_glass::WinBackdrop;

use crate::glass::{GlassBackdrop, LoginLayout, WorkspaceGlassLayout};
use crate::icons::{self, Icon};
use crate::motion::{self, Curve};
use crate::reveal::ThemeReveal;
use crate::theme::{self, Palette, ThemeMode};
use crate::widgets;

const MAX_CAPTION: usize = 1024;
/// Width of the far-left Telegram-style vertical folder rail.
const FOLDER_RAIL_WIDTH: f32 = 82.0;
/// Width reserved for the upload-settings drawer.
const INSPECTOR_WIDTH: f32 = 320.0;
/// The workspace column never gets narrower than this; side panels yield first.
const MIN_CENTER_WIDTH: f32 = 400.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatFilter {
    All,
    Groups,
    Channels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Contacts,
    Messages,
    Settings,
    Profile,
}

impl SidebarTab {
    const ALL: [Self; 4] = [
        Self::Contacts,
        Self::Messages,
        Self::Settings,
        Self::Profile,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Contacts => "Contacts",
            Self::Messages => "Messages",
            Self::Settings => "Settings",
            Self::Profile => "Profile",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Contacts => Icon::Contact,
            Self::Messages => Icon::Chats,
            Self::Settings => Icon::Settings,
            Self::Profile => Icon::User,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Contacts => 0,
            Self::Messages => 1,
            Self::Settings => 2,
            Self::Profile => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    Upload,
    ChatFiles,
}

impl WorkspaceTab {
    fn index(self) -> usize {
        match self {
            Self::Upload => 0,
            Self::ChatFiles => 1,
        }
    }
}

#[derive(Debug, Clone)]
struct WorkspaceAnimState {
    last_sidebar_tab: SidebarTab,
    outgoing_sidebar_tab: Option<SidebarTab>,
    sidebar_tab_dir: f32,
    last_folder: Option<i32>,
    last_workspace_tab: WorkspaceTab,
    workspace_tab_dir: f32,
    sidebar_resize_dirty: bool,
}

impl WorkspaceAnimState {
    fn new(initial_sidebar_tab: SidebarTab) -> Self {
        Self {
            last_sidebar_tab: initial_sidebar_tab,
            outgoing_sidebar_tab: None,
            sidebar_tab_dir: 1.0,
            last_folder: None,
            last_workspace_tab: WorkspaceTab::Upload,
            workspace_tab_dir: 1.0,
            sidebar_resize_dirty: false,
        }
    }
}

#[derive(Debug, Clone)]
struct DownloadPopupState {
    tracked_ids: Vec<u64>,
    suppressed_ids: Vec<u64>,
    awaiting_since: Option<(Instant, u64)>,
    dismiss_at: Option<Instant>,
    user_dismissed: bool,
    expanded: bool,
}

impl Default for DownloadPopupState {
    fn default() -> Self {
        Self {
            tracked_ids: Vec::new(),
            suppressed_ids: Vec::new(),
            awaiting_since: None,
            dismiss_at: None,
            user_dismissed: false,
            expanded: true,
        }
    }
}

impl DownloadPopupState {
    fn note_requested(&mut self, resume_id: Option<u64>, downloads: &[DownloadItem], now: Instant) {
        self.user_dismissed = false;
        self.dismiss_at = None;
        self.suppressed_ids.clear();
        if let Some(id) = resume_id {
            if !self.tracked_ids.contains(&id) {
                self.tracked_ids.push(id);
            }
            self.awaiting_since = None;
        } else {
            let max_id = downloads.iter().map(|d| d.id).max().unwrap_or(0);
            self.awaiting_since = Some((now, max_id));
        }
    }

    fn dismiss_now(&mut self, now: Instant) {
        for id in &self.tracked_ids {
            if !self.suppressed_ids.contains(id) {
                self.suppressed_ids.push(*id);
            }
        }
        self.user_dismissed = true;
        self.awaiting_since = None;
        self.dismiss_at = Some(now);
    }

    fn sync(&mut self, downloads: &[DownloadItem], now: Instant) {
        self.suppressed_ids.retain(|id| {
            downloads
                .iter()
                .any(|d| d.id == *id && d.status != DownloadStatus::Completed)
        });

        for item in downloads {
            if matches!(
                item.status,
                DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Waiting
            ) && !self.tracked_ids.contains(&item.id)
                && !self.suppressed_ids.contains(&item.id)
            {
                self.tracked_ids.push(item.id);
                self.dismiss_at = None;
                self.user_dismissed = false;
            }
        }

        if let Some((since, baseline_max_id)) = self.awaiting_since {
            let mut saw_new = false;
            for item in downloads {
                if item.id > baseline_max_id {
                    saw_new = true;
                    self.suppressed_ids.retain(|id| *id != item.id);
                    if !self.tracked_ids.contains(&item.id) {
                        self.tracked_ids.push(item.id);
                        self.dismiss_at = None;
                        self.user_dismissed = false;
                    }
                }
            }
            if saw_new || now.saturating_duration_since(since) > Duration::from_secs(2) {
                self.awaiting_since = None;
            }
        }

        self.tracked_ids
            .retain(|id| downloads.iter().any(|d| d.id == *id));

        if self.tracked_ids.is_empty() {
            self.dismiss_at = None;
            self.user_dismissed = false;
            return;
        }

        if self.user_dismissed {
            return;
        }

        let any_unfinished = self.tracked_ids.iter().any(|id| {
            downloads
                .iter()
                .find(|d| d.id == *id)
                .is_some_and(|d| d.status != DownloadStatus::Completed)
        });

        if any_unfinished || self.awaiting_since.is_some() {
            self.dismiss_at = None;
        } else {
            self.dismiss_at
                .get_or_insert_with(|| now + Duration::from_millis(900));
        }
    }

    fn is_open(&self, now: Instant) -> bool {
        !self.tracked_ids.is_empty() && self.dismiss_at.is_none_or(|until| now < until)
    }

    fn settle_closed(&mut self) {
        self.tracked_ids.clear();
        self.awaiting_since = None;
        self.dismiss_at = None;
        self.user_dismissed = false;
    }

    fn is_ticking(&self) -> bool {
        self.awaiting_since.is_some() || !self.tracked_ids.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginStep {
    Connecting,
    Credentials,
    Phone,
    Code,
    Password,
}

#[derive(Debug, Clone)]
struct ToastState {
    text: String,
    kind: ToastKind,
    until: Instant,
    dismissing_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Error,
}

pub struct UploaderApp {
    engine: EngineHandle,
    snapshot: EngineSnapshot,
    dirty: Arc<AtomicBool>,
    last_sync: Instant,

    theme: ThemeMode,
    theme_reveal: ThemeReveal,
    palette: Palette,
    last_theme_t: f32,

    glass: GlassBackdrop,
    backdrop: WinBackdrop,
    last_applied_glass: Option<(bool, WinBackdrop)>,
    login_layout: LoginLayout,
    workspace_glass: WorkspaceGlassLayout,

    api_id_input: String,
    api_hash_input: String,
    phone_input: String,
    submitted_phone: String,
    code_input: String,
    password_input: String,
    show_password: bool,
    show_credentials: bool,
    form_error: Option<String>,

    search: String,
    filter: ChatFilter,
    /// Debounce state for the cross-chat file search driven by `search`.
    global_search_sent: String,
    global_search_dispatched: bool,
    global_search_at: Instant,
    /// By default (false) only groups & channels created by the user are shown.
    /// Toggling this button reveals joined groups & channels as well.
    show_joined: bool,
    selected_folder: Option<i32>,
    sidebar_tab: SidebarTab,
    filter_popover_open: bool,
    workspace_tab: WorkspaceTab,
    last_workspace_tab: WorkspaceTab,
    tab_switched_at: Instant,

    file_search: String,
    file_filter: ChatFileFilter,
    last_loaded_files_key: Option<(i64, Option<i32>)>,

    inspector_open: bool,
    /// Whether the destination sidebar is expanded.
    sidebar_open: bool,
    /// Last measured width of the destinations panel, used to decide whether
    /// the inspector still fits next to it and the centre pane.
    sidebar_width: f32,
    help_open: bool,
    confirm_logout: bool,
    confirm_clear: bool,

    create_chat_open: bool,
    create_kind: NewChatKind,
    create_title: String,
    create_about: String,
    create_pending: bool,
    create_seen_running: bool,
    create_request_baseline: u64,
    create_error: Option<String>,

    caption_draft: String,
    caption_dirty_at: Option<Instant>,
    editing_caption: Option<u64>,
    caption_item_draft: String,

    last_notice_seq: u64,
    toast: Option<ToastState>,
    last_auth: Option<AuthState>,
    last_account_id: Option<i64>,
    last_dir: Option<PathBuf>,
    paths: AppPaths,
    show_api_hash: bool,

    avatar_texture: Option<(i64, egui::TextureHandle)>,
    editing_username: bool,
    username_draft: String,
    username_local_error: Option<String>,
    username_submit_pending: bool,
    anim: WorkspaceAnimState,
    download_popup: DownloadPopupState,
}

/// Theme used for the first frame. `AMARGRAM_THEME` lets QA and the screenshot
/// harness open directly in either palette without touching the real session.
fn initial_theme(prefs: &UiPrefs) -> ThemeMode {
    match std::env::var("AMARGRAM_THEME").ok().as_deref() {
        Some("light") => ThemeMode::Light,
        Some("dark") => ThemeMode::Dark,
        _ => {
            if prefs.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
    }
}

impl UploaderApp {
    pub fn new(cc: &eframe::CreationContext<'_>, engine: EngineHandle) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let paths = AppPaths::discover();
        let prefs = read_json::<UiPrefs>(&paths.ui_prefs).unwrap_or_default();
        let theme = initial_theme(&prefs);
        let backdrop = to_win_backdrop(prefs.backdrop);
        theme::apply(&cc.egui_ctx, theme);
        let _ = uploader_win_glass::apply_window_glass(cc, theme == ThemeMode::Dark, backdrop);

        let dirty = Arc::new(AtomicBool::new(true));
        let repaint_dirty = Arc::clone(&dirty);
        let ctx = cc.egui_ctx.clone();
        engine.set_repaint_callback(Arc::new(move || {
            repaint_dirty.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        }));

        let snapshot = engine.snapshot();
        let api_id_input = if snapshot.api_id > 0 {
            snapshot.api_id.to_string()
        } else {
            String::new()
        };
        let mut app = Self {
            engine,
            snapshot,
            dirty,
            last_sync: Instant::now(),
            theme,
            theme_reveal: ThemeReveal::new(theme),
            palette: *theme.palette(),
            last_theme_t: if theme == ThemeMode::Light { 1.0 } else { 0.0 },
            glass: GlassBackdrop::new(cc),
            backdrop,
            last_applied_glass: Some((theme == ThemeMode::Dark, backdrop)),
            login_layout: LoginLayout::default(),
            workspace_glass: WorkspaceGlassLayout::default(),
            api_id_input,
            api_hash_input: String::new(),
            phone_input: String::new(),
            submitted_phone: String::new(),
            code_input: String::new(),
            password_input: String::new(),
            show_password: false,
            show_credentials: false,
            form_error: None,
            search: String::new(),
            filter: ChatFilter::All,
            global_search_sent: String::new(),
            global_search_dispatched: true,
            global_search_at: Instant::now(),
            show_joined: prefs.show_joined,
            selected_folder: None,
            sidebar_tab: SidebarTab::Messages,
            anim: WorkspaceAnimState::new(SidebarTab::Messages),
            download_popup: DownloadPopupState::default(),
            filter_popover_open: false,
            workspace_tab: WorkspaceTab::Upload,
            last_workspace_tab: WorkspaceTab::Upload,
            tab_switched_at: Instant::now(),
            file_search: String::new(),
            file_filter: ChatFileFilter::All,
            last_loaded_files_key: None,
            inspector_open: prefs.inspector_open && cc.egui_ctx.content_rect().width() >= 1220.0,
            sidebar_open: prefs.sidebar_open,
            sidebar_width: prefs.sidebar_width.clamp(240.0, 560.0),
            help_open: false,
            confirm_logout: false,
            confirm_clear: false,
            create_chat_open: false,
            create_kind: NewChatKind::Group,
            create_title: String::new(),
            create_about: String::new(),
            create_pending: false,
            create_seen_running: false,
            create_request_baseline: 0,
            create_error: None,
            caption_draft: String::new(),
            caption_dirty_at: None,
            editing_caption: None,
            caption_item_draft: String::new(),
            last_notice_seq: 0,
            toast: None,
            last_auth: None,
            last_account_id: None,
            last_dir: None,
            paths,
            show_api_hash: false,
            avatar_texture: None,
            editing_username: false,
            username_draft: String::new(),
            username_local_error: None,
            username_submit_pending: false,
        };
        app.caption_draft = app.snapshot.settings.caption.clone();
        app.last_auth = Some(app.snapshot.auth.clone());
        app.last_account_id = app.snapshot.account.as_ref().map(|a| a.id);
        app.last_notice_seq = app.snapshot.notice_seq;
        #[cfg(debug_assertions)]
        app.apply_qa_preview_if_requested();
        app
    }

    #[cfg(debug_assertions)]
    fn apply_qa_preview_if_requested(&mut self) {
        if std::env::var_os("AMARGRAM_QA_PREVIEW").is_none() {
            return;
        }
        use uploader_engine::{AccountInfo, ChatFolder, FolderIconKind};
        self.snapshot.auth = AuthState::Authenticated;
        self.snapshot.api_id = 2_040_123;
        self.snapshot.connection = "Online".into();
        self.snapshot.network_online = true;
        self.snapshot.account = Some(AccountInfo {
            id: 777_001,
            name: "Anuj".into(),
            username: Some("anuj_tg".into()),
            phone: Some("+91 98765 43210".into()),
        });
        self.show_joined = true;
        self.snapshot.chats = vec![
            ChatSummary {
                id: 1,
                title: "Saved Messages".into(),
                username: None,
                kind: ChatKind::Saved,
                forum: false,
                created_by_me: true,
                archived: false,
                unread_count: 0,
                muted: false,
            },
            ChatSummary {
                id: 2,
                title: "Amar Gram Releases".into(),
                username: Some("amargram_dev".into()),
                kind: ChatKind::Channel,
                forum: false,
                created_by_me: true,
                archived: false,
                unread_count: 3,
                muted: false,
            },
            ChatSummary {
                id: 3,
                title: "ML & Data Courses".into(),
                username: Some("ml_courses_hub".into()),
                kind: ChatKind::Group,
                forum: true,
                created_by_me: false,
                archived: false,
                unread_count: 14,
                muted: false,
            },
            ChatSummary {
                id: 4,
                title: "Rust Systems Builders".into(),
                username: Some("rust_builders".into()),
                kind: ChatKind::Group,
                forum: false,
                created_by_me: true,
                archived: false,
                unread_count: 2,
                muted: true,
            },
            ChatSummary {
                id: 5,
                title: "Algorithms Lecture Vault".into(),
                username: Some("algo_vault".into()),
                kind: ChatKind::Channel,
                forum: false,
                created_by_me: false,
                archived: false,
                unread_count: 28,
                muted: false,
            },
            ChatSummary {
                id: 6,
                title: "Unigram & Windows Design".into(),
                username: Some("win11_design".into()),
                kind: ChatKind::Group,
                forum: true,
                created_by_me: false,
                archived: false,
                unread_count: 0,
                muted: false,
            },
        ];
        self.snapshot.selected_chat = Some(2);
        self.snapshot.folders = vec![
            ChatFolder {
                id: 10,
                title: "Courses".into(),
                chat_ids: vec![3, 5],
                icon: FolderIconKind::Study,
                unread_count: 42,
                has_unmuted_unread: true,
            },
            ChatFolder {
                id: 11,
                title: "My Courses".into(),
                chat_ids: vec![2, 4],
                icon: FolderIconKind::Work,
                unread_count: 5,
                has_unmuted_unread: true,
            },
            ChatFolder {
                id: 12,
                title: "Data Courses".into(),
                chat_ids: vec![3, 5, 6],
                icon: FolderIconKind::Channels,
                unread_count: 42,
                has_unmuted_unread: false,
            },
            ChatFolder {
                id: 13,
                title: "Unread".into(),
                chat_ids: vec![2, 3, 4, 5],
                icon: FolderIconKind::Unread,
                unread_count: 47,
                has_unmuted_unread: true,
            },
        ];
        self.snapshot.contacts = vec![
            ContactSummary {
                id: 1001,
                name: "Ada Lovelace".into(),
                username: Some("ada_dev".into()),
                phone: None,
                is_mutual: true,
                is_bot: false,
                online: true,
                status_text: "Online".into(),
            },
            ContactSummary {
                id: 1002,
                name: "Grace Hopper".into(),
                username: Some("grace_c".into()),
                phone: None,
                is_mutual: true,
                is_bot: false,
                online: false,
                status_text: "Last seen recently".into(),
            },
        ];

        if std::env::var_os("AMARGRAM_QA_PREVIEW_SAMPLES").is_some() {
            use std::collections::HashMap;
            use uploader_engine::{MediaKind, now_unix};
            let dl_dir = self.snapshot.download_dir.clone();
            let saved_video = dl_dir.join("01_Course_Intro.mp4");
            let mut saved_map = HashMap::new();
            saved_map.insert((2, 101), saved_video.clone());
            self.snapshot.saved_files = Arc::new(saved_map);

            self.snapshot.chat_files_chat = Some(2);
            self.snapshot.chat_files = vec![
                RemoteFileSummary {
                    chat_id: 2,
                    chat_title: "Amar Gram Releases".into(),
                    message_id: 101,
                    file_name: "01_Course_Intro.mp4".into(),
                    size: 185 * 1024 * 1024,
                    mime: "video/mp4".into(),
                    kind: MediaKind::Video,
                    date_unix: (now_unix() as i64 - 7200) as i32,
                    caption: "Introduction & setup".into(),
                },
                RemoteFileSummary {
                    chat_id: 2,
                    chat_title: "Amar Gram Releases".into(),
                    message_id: 102,
                    file_name: "02_Distributed_Storage_Deep_Dive.mp4".into(),
                    size: 512 * 1024 * 1024,
                    mime: "video/mp4".into(),
                    kind: MediaKind::Video,
                    date_unix: (now_unix() as i64 - 3600) as i32,
                    caption: "Resumable chunks walkthrough".into(),
                },
                RemoteFileSummary {
                    chat_id: 2,
                    chat_title: "Amar Gram Releases".into(),
                    message_id: 103,
                    file_name: "03_Notes_And_Diagrams.pdf".into(),
                    size: 24 * 1024 * 1024,
                    mime: "application/pdf".into(),
                    kind: MediaKind::Document,
                    date_unix: (now_unix() as i64 - 1800) as i32,
                    caption: String::new(),
                },
            ];

            self.snapshot.downloads = vec![
                DownloadItem {
                    id: 1,
                    chat_id: 2,
                    message_id: 101,
                    file_name: "01_Course_Intro.mp4".into(),
                    dest_path: saved_video,
                    part_path: None,
                    size: 185 * 1024 * 1024,
                    kind: MediaKind::Video,
                    status: DownloadStatus::Completed,
                    downloaded: 185 * 1024 * 1024,
                    speed_bps: 0.0,
                    error: None,
                },
                DownloadItem {
                    id: 2,
                    chat_id: 2,
                    message_id: 102,
                    file_name: "02_Distributed_Storage_Deep_Dive.mp4".into(),
                    dest_path: dl_dir.join("02_Distributed_Storage_Deep_Dive.mp4"),
                    part_path: None,
                    size: 512 * 1024 * 1024,
                    kind: MediaKind::Video,
                    status: DownloadStatus::Downloading,
                    downloaded: 196 * 1024 * 1024,
                    speed_bps: 8.4 * 1024.0 * 1024.0,
                    error: None,
                },
                DownloadItem {
                    id: 3,
                    chat_id: 2,
                    message_id: 104,
                    file_name: "04_Interrupted_Session.mp4".into(),
                    dest_path: dl_dir.join("04_Interrupted_Session.mp4"),
                    part_path: None,
                    size: 320 * 1024 * 1024,
                    kind: MediaKind::Video,
                    status: DownloadStatus::Waiting,
                    downloaded: 112 * 1024 * 1024,
                    speed_bps: 0.0,
                    error: None,
                },
            ];

            self.snapshot.queue_running = true;
            self.snapshot.aggregate_speed = 6.2 * 1024.0 * 1024.0;
            self.snapshot.total_bytes = 640 * 1024 * 1024;
            self.snapshot.uploaded_bytes = 244 * 1024 * 1024;
            self.snapshot.queue = vec![
                UploadItem::qa_preview(
                    1,
                    "Lecture_01_Overview.mp4",
                    dl_dir.join("Lecture_01_Overview.mp4"),
                    512 * 1024 * 1024,
                    "video/mp4",
                    MediaKind::Video,
                    ItemStatus::Uploading,
                    180 * 1024 * 1024,
                    6.2 * 1024.0 * 1024.0,
                ),
                UploadItem::qa_preview(
                    2,
                    "Lecture_02_PartResume.mp4",
                    dl_dir.join("Lecture_02_PartResume.mp4"),
                    128 * 1024 * 1024,
                    "video/mp4",
                    MediaKind::Video,
                    ItemStatus::Paused,
                    64 * 1024 * 1024,
                    0.0,
                ),
            ];
        }

        if let Some(tab) = std::env::var("AMARGRAM_QA_TAB").ok().as_deref() {
            let next_tab = match tab {
                "chat_files" => WorkspaceTab::ChatFiles,
                _ => WorkspaceTab::Upload,
            };
            self.workspace_tab = next_tab;
            self.last_workspace_tab = next_tab;
            self.anim.last_workspace_tab = next_tab;
        }
        if std::env::var("AMARGRAM_QA_DOWNLOAD_POPUP").ok().as_deref() == Some("0") {
            self.snapshot
                .downloads
                .retain(|d| d.status == DownloadStatus::Completed);
        }
        if let Some(stab) = std::env::var("AMARGRAM_QA_SIDEBAR_TAB").ok().as_deref() {
            self.sidebar_tab = match stab {
                "contacts" => SidebarTab::Contacts,
                "settings" => SidebarTab::Settings,
                "profile" => SidebarTab::Profile,
                _ => SidebarTab::Messages,
            };
            self.anim.last_sidebar_tab = self.sidebar_tab;
        }
    }

    fn sync(&mut self, ctx: &egui::Context) {
        #[cfg(debug_assertions)]
        if std::env::var_os("AMARGRAM_QA_PREVIEW").is_some() {
            return;
        }
        let next = self.engine.snapshot();
        let next_account_id = next.account.as_ref().map(|a| a.id);
        let account_changed = next_account_id != self.last_account_id;
        if Some(&next.auth) != self.last_auth.as_ref() || account_changed {
            if next.auth.is_authenticated() {
                self.password_input.clear();
                self.code_input.clear();
                self.api_hash_input.clear();
                self.phone_input.clear();
                self.submitted_phone.clear();
                self.form_error = None;
                self.show_credentials = false;
                clear_text_edit_state(ctx, Id::unique("login-api-hash"));
                clear_text_edit_state(ctx, Id::unique("login-2fa-password"));
            }
            if matches!(next.auth, AuthState::AwaitingCode) {
                self.code_input.clear();
            }
            if matches!(next.auth, AuthState::AwaitingPassword { .. }) {
                self.password_input.clear();
                self.show_password = false;
                clear_text_edit_state(ctx, Id::unique("login-2fa-password"));
            }
            if matches!(next.auth, AuthState::NeedsCredentials)
                && self.api_id_input.is_empty()
                && next.api_id > 0
            {
                self.api_id_input = next.api_id.to_string();
            }
            if !next.auth.is_authenticated() || account_changed {
                self.caption_draft = if next.auth.is_authenticated() {
                    next.settings.caption.clone()
                } else {
                    String::new()
                };
                self.caption_dirty_at = None;
                self.editing_caption = None;
                self.caption_item_draft.clear();
                self.confirm_clear = false;
                self.confirm_logout = false;
                self.help_open = false;
                self.search.clear();
                self.file_search.clear();
                self.global_search_sent.clear();
                self.global_search_dispatched = true;
                self.last_dir = None;
                self.last_loaded_files_key = None;
                self.editing_username = false;
                self.username_draft.clear();
                self.username_local_error = None;
                self.username_submit_pending = false;
                if !next.auth.is_authenticated() {
                    self.avatar_texture = None;
                    self.sidebar_tab = SidebarTab::Messages;
                    self.anim.last_sidebar_tab = SidebarTab::Messages;
                    self.anim.outgoing_sidebar_tab = None;
                    self.download_popup = DownloadPopupState::default();
                }
            }
            self.form_error = None;
            self.last_auth = Some(next.auth.clone());
            self.last_account_id = next_account_id;
        }
        if self.username_submit_pending && !next.profile_updating {
            self.username_submit_pending = false;
            if next.profile_error.is_none() {
                self.editing_username = false;
            }
        }
        if let Some(folder_id) = self.selected_folder
            && !next.folders.iter().any(|f| f.id == folder_id)
        {
            self.selected_folder = None;
        }
        if self.create_pending {
            if next.creating_chat {
                self.create_seen_running = true;
            }
            if next.create_chat_request != self.create_request_baseline {
                if let Some(error) = next.create_chat_error.clone() {
                    self.create_error = Some(error);
                    self.create_pending = false;
                } else if !next.creating_chat && (self.create_seen_running || next.create_chat_done)
                {
                    self.create_pending = false;
                    self.create_chat_open = false;
                    self.create_title.clear();
                    self.create_about.clear();
                    self.create_error = None;
                }
            }
        }
        if !next.auth.is_authenticated() {
            self.create_chat_open = false;
            self.create_pending = false;
            self.last_loaded_files_key = None;
        }
        if next.notice_seq != self.last_notice_seq {
            self.last_notice_seq = next.notice_seq;
            if let Some(notice) = next.notice.clone() {
                let kind = if next.notice_is_error {
                    ToastKind::Error
                } else {
                    ToastKind::Info
                };
                self.toast = Some(ToastState {
                    text: notice,
                    kind,
                    until: Instant::now() + Duration::from_secs(4),
                    dismissing_at: None,
                });
            }
        }
        self.snapshot = next;
    }

    fn update_theme_transition(&mut self, ctx: &egui::Context) {
        if let Some(mode) = self.theme_reveal.update(ctx) {
            self.palette = *mode.palette();
            self.last_theme_t = if mode == ThemeMode::Light { 1.0 } else { 0.0 };
            theme::apply(ctx, mode);
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context, origin: egui::Pos2) {
        self.theme = self.theme.toggle();
        self.theme_reveal.begin(ctx, self.theme, origin);
        self.save_prefs();
    }

    fn save_prefs(&self) {
        let prefs = UiPrefs {
            dark: self.theme == ThemeMode::Dark,
            sidebar_open: self.sidebar_open,
            sidebar_width: self.sidebar_width,
            inspector_open: self.inspector_open,
            show_joined: self.show_joined,
            backdrop: to_persisted_backdrop(self.backdrop),
        };
        let _ = write_json_atomic(&self.paths.ui_prefs, &prefs);
    }

    fn any_modal_open(&self) -> bool {
        self.help_open
            || self.create_chat_open
            || self.editing_caption.is_some()
            || self.confirm_logout
            || self.confirm_clear
    }

    fn send(&mut self, command: EngineCommand) {
        if !self.engine.send(command) {
            self.form_error = Some("The engine is no longer running".into());
        }
    }

    fn login_step(&self) -> LoginStep {
        match self.snapshot.auth {
            AuthState::Connecting => LoginStep::Connecting,
            AuthState::NeedsCredentials => LoginStep::Credentials,
            AuthState::LoggedOut => {
                if self.show_credentials || self.snapshot.api_id == 0 {
                    LoginStep::Credentials
                } else {
                    LoginStep::Phone
                }
            }
            AuthState::AwaitingCode => LoginStep::Code,
            AuthState::AwaitingPassword { .. } => LoginStep::Password,
            AuthState::Authenticated => LoginStep::Connecting,
        }
    }

    fn pick_files(&mut self, folder: bool) {
        let title = if folder {
            "Choose a folder to upload"
        } else {
            "Choose files to upload"
        };
        let mut dialog = rfd::FileDialog::new().set_title(title);
        if let Some(directory) = &self.last_dir {
            dialog = dialog.set_directory(directory);
        }
        let picked = if folder {
            dialog.pick_folder().map(|path| vec![path])
        } else {
            dialog.pick_files()
        };
        let Some(paths) = picked else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        if let Some(first) = paths.first() {
            self.last_dir = if first.is_dir() {
                Some(first.clone())
            } else {
                first.parent().map(PathBuf::from)
            };
        }
        self.send(EngineCommand::EnqueuePaths {
            paths,
            mode: self.snapshot.settings.mode,
        });
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn pick_download_folder(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title("Choose download folder");
        if self.snapshot.download_dir.exists() {
            dialog = dialog.set_directory(&self.snapshot.download_dir);
        }
        if let Some(path) = dialog.pick_folder() {
            self.send(EngineCommand::SetDownloadDir { path });
        }
    }

    fn pick_profile_photo(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Choose profile photo")
            .add_filter("Images", &["png", "jpg", "jpeg", "webp"]);
        if let Some(directory) = &self.last_dir {
            dialog = dialog.set_directory(directory);
        }
        if let Some(path) = dialog.pick_file() {
            if let Some(parent) = path.parent() {
                self.last_dir = Some(parent.to_path_buf());
            }
            self.send(EngineCommand::UploadProfilePhoto { path });
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    fn sync_avatar_texture(&mut self, ctx: &egui::Context) {
        let Some(avatar) = self.snapshot.account_avatar.as_ref() else {
            self.avatar_texture = None;
            return;
        };
        if self
            .avatar_texture
            .as_ref()
            .is_some_and(|(id, _)| *id == avatar.id)
        {
            return;
        }
        let w = usize::try_from(avatar.width).unwrap_or(0);
        let h = usize::try_from(avatar.height).unwrap_or(0);
        if w == 0 || h == 0 || avatar.rgba.len() != w * h * 4 {
            return;
        }
        let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &avatar.rgba);
        let handle = ctx.load_texture(
            format!("account-avatar-{}", avatar.id),
            img,
            egui::TextureOptions::LINEAR,
        );
        self.avatar_texture = Some((avatar.id, handle));
    }

    fn paint_account_avatar(
        &self,
        painter: &egui::Painter,
        p: &Palette,
        center: egui::Pos2,
        size: f32,
        name: &str,
    ) {
        if let Some((_, handle)) = &self.avatar_texture {
            widgets::paint_avatar_texture(painter, center, size, handle.id(), p.dark);
        } else {
            widgets::paint_avatar(painter, p, center, size, name);
        }
    }

    fn drop_files(&mut self, ctx: &egui::Context) {
        if !self.snapshot.auth.is_authenticated() {
            return;
        }
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| {
                    let path = file.path().to_path_buf();
                    // BUG-FIX: Reject empty and relative paths from drag-and-drop.
                    if path.as_os_str().is_empty() || !path.is_absolute() {
                        return None;
                    }
                    Some(path)
                })
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        self.send(EngineCommand::EnqueuePaths {
            paths: dropped,
            mode: self.snapshot.settings.mode,
        });
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn flush_pending_caption(&mut self) {
        if self.caption_dirty_at.take().is_some()
            && self.caption_draft != self.snapshot.settings.caption
        {
            self.send(EngineCommand::SetCaption {
                item_id: None,
                caption: self.caption_draft.clone(),
            });
        }
    }

    fn send_caption_if_due(&mut self) {
        let Some(changed_at) = self.caption_dirty_at else {
            return;
        };
        if changed_at.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.flush_pending_caption();
    }

    fn open_data_folder(&mut self) {
        open_safe_directory(self.paths.dir.clone());
    }

    fn open_download_folder(&mut self) {
        let dir = self.snapshot.download_dir.clone();
        std::thread::spawn(move || {
            if uploader_engine::ensure_safe_local_directory(&dir).is_ok() {
                let _ = open::that(dir);
            }
        });
    }

    fn ensure_chat_files_loaded(&mut self) {
        if self.workspace_tab != WorkspaceTab::ChatFiles {
            return;
        }
        let Some(chat_id) = self.snapshot.selected_chat else {
            return;
        };
        let key = (chat_id, self.snapshot.selected_topic);
        if self.last_loaded_files_key != Some(key) {
            self.last_loaded_files_key = Some(key);
            self.send(EngineCommand::LoadChatFiles {
                chat_id,
                topic_id: self.snapshot.selected_topic,
                filter: self.file_filter,
                query: self.file_search.clone(),
                reset: true,
            });
        }
    }

    /// Runs the cross-chat file search immediately (Enter in the search box)
    /// rather than waiting for the typing debounce.
    fn search_now(&mut self) {
        let query = uploader_engine::clean_display_text(&self.search);
        self.global_search_sent = query.clone();
        self.global_search_dispatched = true;
        self.global_search_at = Instant::now();
        if query.chars().count() < 2 {
            self.send(EngineCommand::SearchAllFiles {
                query: String::new(),
                filter: ChatFileFilter::All,
            });
            return;
        }
        self.send(EngineCommand::SearchAllFiles {
            query,
            filter: ChatFileFilter::All,
        });
    }

    /// Keeps the cross-chat file search in step with the sidebar query.
    ///
    /// Telegram bills a global search per media filter, so the box is debounced
    /// and only fires once typing pauses.
    fn sync_global_file_search(&mut self, ctx: &egui::Context) {
        let query = uploader_engine::clean_display_text(&self.search);
        if query != self.global_search_sent {
            self.global_search_sent = query.clone();
            self.global_search_at = Instant::now();
            if query.chars().count() < 2 {
                self.global_search_dispatched = true;
                self.send(EngineCommand::SearchAllFiles {
                    query: String::new(),
                    filter: ChatFileFilter::All,
                });
            } else {
                self.global_search_dispatched = false;
            }
            return;
        }
        if self.global_search_dispatched || query.chars().count() < 2 {
            return;
        }
        let debounce = Duration::from_millis(400);
        let elapsed = self.global_search_at.elapsed();
        if elapsed < debounce {
            // Make sure the debounce ends even while the user is idle: typing is
            // not guaranteed to schedule another repaint by itself.
            ctx.request_repaint_after(debounce - elapsed);
            return;
        }
        self.global_search_dispatched = true;
        self.send(EngineCommand::SearchAllFiles {
            query,
            filter: ChatFileFilter::All,
        });
        self.global_search_at = Instant::now();
    }

    /// Opens a file found by the cross-chat search: select its chat and ask for
    /// that chat's files with the same query.
    fn open_global_file(&mut self, item: &RemoteFileSummary) {
        if self.snapshot.queue_running || self.snapshot.active_count() > 0 {
            self.toast = Some(ToastState {
                text: "Pause uploads before switching destinations".into(),
                kind: ToastKind::Error,
                until: Instant::now() + Duration::from_secs(4),
                dismissing_at: None,
            });
            return;
        }
        let query = self.snapshot.global_files_query.clone();
        self.send(EngineCommand::SelectTarget {
            chat_id: item.chat_id,
        });
        self.workspace_tab = WorkspaceTab::ChatFiles;
        self.last_workspace_tab = WorkspaceTab::ChatFiles;
        self.tab_switched_at = Instant::now();
        self.file_filter = ChatFileFilter::All;
        self.file_search = query.clone();
        self.last_loaded_files_key = Some((item.chat_id, None));
        self.send(EngineCommand::LoadChatFiles {
            chat_id: item.chat_id,
            topic_id: None,
            filter: ChatFileFilter::All,
            query,
            reset: true,
        });
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Renders the cross-chat file hits under the sidebar search box and
    /// returns the chat to open when one is clicked.
    fn sidebar_file_hits(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let hits = self.snapshot.global_files.clone();
        let loading = self.snapshot.global_files_loading;
        let error = self.snapshot.global_files_error.clone();
        let query = if self.snapshot.global_files_query.trim().is_empty() {
            self.search.trim().to_string()
        } else {
            self.snapshot.global_files_query.trim().to_string()
        };
        let no_hits = hits.is_empty();
        if !loading && no_hits && error.is_none() {
            return;
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            widgets::section_label(ui, p, "Files in all chats");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if loading {
                    ui.add(egui::Spinner::new().size(10.0).color(p.accent));
                } else {
                    ui.label(
                        RichText::new(hits.len().to_string())
                            .font(theme::tabular(10.0))
                            .color(p.faint),
                    );
                }
            });
        });
        ui.add_space(3.0);

        if loading && no_hits {
            ui.label(
                RichText::new(format!("Searching every chat for “{query}”…"))
                    .size(10.5)
                    .color(p.muted),
            );
        } else if no_hits {
            ui.label(
                RichText::new(format!("No files match “{query}”"))
                    .size(10.5)
                    .color(p.muted),
            );
        }

        let mut opened: Option<RemoteFileSummary> = None;
        for item in hits.iter().take(8) {
            if file_hit_row(ui, p, item) {
                opened = Some(item.clone());
            }
        }
        if let Some(item) = opened {
            self.open_global_file(&item);
        }
        if hits.len() > 8 {
            ui.label(
                RichText::new(format!(
                    "and {} more — refine the search to narrow it down",
                    hits.len() - 8
                ))
                .size(10.0)
                .color(p.faint),
            );
        }
        if let Some(error) = error {
            ui.label(RichText::new(error).size(10.0).color(p.warning));
        }
        ui.add_space(8.0);
        widgets::divider(ui, p);
        ui.add_space(8.0);
    }
}

impl eframe::App for UploaderApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Reserve a paint slot below every panel before the interface is laid
        // out. The slot is filled once the layout is known: the sign-in glass
        // follows the card, while the signed-in workspace renders interactive
        // Liquid Glass panels, active lens capsules, and desktop Acrylic.
        let glass_slot = GlassBackdrop::reserve(&ctx);
        if self.last_sync.elapsed() > Duration::from_millis(120)
            || self.dirty.swap(false, Ordering::Relaxed)
        {
            self.sync(&ctx);
            self.last_sync = Instant::now();
        }

        self.update_theme_transition(&ctx);
        self.sync_avatar_texture(&ctx);
        let glass_authenticated = self.snapshot.auth.is_authenticated();
        let glass_theme = if self.palette.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        let glass_key = (self.palette.dark, self.backdrop);
        if self.last_applied_glass != Some(glass_key) {
            let _ = uploader_win_glass::apply_window_glass(frame, self.palette.dark, self.backdrop);
            self.last_applied_glass = Some(glass_key);
        }

        self.drop_files(&ctx);
        self.send_caption_if_due();

        if self.snapshot.auth.is_authenticated() {
            self.ensure_chat_files_loaded();
            self.download_popup
                .sync(&self.snapshot.downloads, Instant::now());
            self.workspace(ui);
        } else {
            self.login(ui);
        }

        // Painted only once the panels have been laid out, so the Liquid Glass
        // scene tracks this frame's exact sidebar, folder pill, search bar,
        // tab capsule, cards, and inspector rectangles underneath every widget.
        self.glass.paint(
            &ctx,
            glass_theme,
            self.backdrop,
            glass_authenticated,
            &self.login_layout,
            &self.workspace_glass,
            glass_slot,
        );

        self.help_modal(&ctx);
        self.create_chat_window(&ctx);
        self.caption_window(&ctx);
        self.confirm_windows(&ctx);
        self.toast(&ctx);
        self.drop_overlay(&ctx);
        self.theme_reveal.paint(&ctx);

        // Avoid burning idle CPU/GPU with an unconditional 150ms poll loop.
        // EngineHandle::set_repaint_callback wakes egui on engine events; only
        // schedule timed repaints while timers, debounces, or transfers are active.
        let needs_timer_tick = self.toast.is_some()
            || self.caption_dirty_at.is_some()
            || !self.global_search_dispatched
            || (self.snapshot.queue_running && self.snapshot.active_count() > 0)
            || self.snapshot.active_download_count() > 0
            || self.download_popup.is_ticking();
        if needs_timer_tick {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

impl UploaderApp {
    fn login(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default()
            .frame(Frame::new())
            .show(ui, |ui| {
                let rect = ui.max_rect();
                paint_subtle_ambient(ui, &p, rect);

                let available = ui.available_size();
                let card_w = 900.0_f32.min(available.x - 48.0).max(740.0);
                let card_h = 560.0_f32.min(available.y - 48.0).max(500.0);
                let top = ((available.y - card_h) / 2.0).max(16.0);
                ui.add_space(top);
                ui.horizontal(|ui| {
                    ui.add_space(((available.x - card_w) / 2.0).max(12.0));
                    ui.allocate_ui_with_layout(
                        vec2(card_w, card_h),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            let card_fill = if p.dark {
                                Color32::from_rgba_unmultiplied(0x18, 0x18, 0x18, 240)
                            } else {
                                Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 236)
                            };
                            let card_frame = Frame::new()
                                .fill(card_fill)
                                .stroke(Stroke::new(1.0, p.stroke_strong))
                                .corner_radius(CornerRadius::same(18))
                                .shadow(egui::Shadow {
                                    offset: [0, 22],
                                    blur: 56,
                                    spread: 0,
                                    color: p.shadow,
                                })
                                .show(ui, |ui| {
                                    ui.horizontal_top(|ui| {
                                        let hero_w = (card_w * 0.41).clamp(300.0, 368.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(hero_w, card_h),
                                            Layout::top_down(Align::LEFT),
                                            |ui| self.login_hero(ui, &p, card_h),
                                        );
                                        ui.allocate_ui_with_layout(
                                            vec2(card_w - hero_w, card_h),
                                            Layout::top_down(Align::LEFT),
                                            |ui| self.login_form(ui, &p, card_h),
                                        );
                                    });
                                });
                            self.login_layout.card = Some(card_frame.response.rect);
                            theme::paint_top_specular(
                                ui.painter(),
                                card_frame.response.rect,
                                18.0,
                                p.highlight,
                            );
                        },
                    );
                });

                egui::Area::new(Id::unique("login-theme"))
                    .fixed_pos(pos2(rect.right() - 56.0, rect.top() + 18.0))
                    .order(Order::Foreground)
                    .show(&ctx, |ui| {
                        let icon = match self.theme {
                            ThemeMode::Dark => Icon::Sun,
                            ThemeMode::Light => Icon::Moon,
                        };
                        let response = widgets::icon_button_sized(
                            ui,
                            &p,
                            icon,
                            "Toggle appearance",
                            34.0,
                            p.muted,
                        );
                        if response.clicked() {
                            self.toggle_theme(&ctx, response.rect.center());
                        }
                    });
            });
    }

    fn login_hero(&self, ui: &mut egui::Ui, p: &Palette, card_h: f32) {
        let rect = ui.max_rect();
        let radius = CornerRadius {
            nw: 18,
            ne: 0,
            sw: 18,
            se: 0,
        };
        let hero_bg = motion::lerp_color(
            Color32::from_rgb(0x21, 0x21, 0x24),
            Color32::from_rgb(0xF1, 0xF1, 0xF3),
            self.last_theme_t,
        );
        ui.painter().rect_filled(rect, radius, hero_bg);
        ui.painter().line_segment(
            [
                pos2(rect.right(), rect.top()),
                pos2(rect.right(), rect.bottom()),
            ],
            Stroke::new(1.0, p.stroke),
        );

        Frame::new()
            .inner_margin(Margin {
                left: 32,
                right: 28,
                top: 30,
                bottom: 26,
            })
            .show(ui, |ui| {
                ui.set_min_height(card_h - 56.0);
                ui.set_width(rect.width() - 60.0);
                ui.horizontal(|ui| {
                    logo(ui, p, 38.0);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("Amar Gram")
                                .font(theme::semibold(15.5))
                                .color(p.text),
                        );
                        ui.label(
                            RichText::new("Windows 11 Desktop")
                                .size(11.0)
                                .color(p.muted),
                        );
                    });
                });

                ui.add_space(40.0);
                ui.label(
                    RichText::new("Telegram transfers,\nbuilt with precision.")
                        .font(theme::semibold(26.0))
                        .color(p.text),
                );
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "Upload entire folders in deterministic numeric order, and browse or download chat files effortlessly.",
                    )
                    .size(13.0)
                    .color(p.muted),
                );
                ui.add_space(28.0);

                hero_feature(
                    ui,
                    p,
                    Icon::Layers,
                    "Deterministic ordering",
                    "1, 2, 10 — never lexicographical.",
                );
                ui.add_space(14.0);
                hero_feature(
                    ui,
                    p,
                    Icon::Download,
                    "Browse & download",
                    "Inspect folders, channels, and download files.",
                );
                ui.add_space(14.0);
                hero_feature(
                    ui,
                    p,
                    Icon::Lock,
                    "Local session",
                    "Direct MTProto connection, stored only on this PC.",
                );

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.label(
                        RichText::new("MTProto · Pure Rust · Hardware Accelerated")
                            .size(10.5)
                            .color(p.faint),
                    );
                });
            });
    }

    fn login_form(&mut self, ui: &mut egui::Ui, p: &Palette, card_h: f32) {
        Frame::new()
            .inner_margin(Margin {
                left: 40,
                right: 40,
                top: 34,
                bottom: 26,
            })
            .show(ui, |ui| {
                ui.set_min_height(card_h - 60.0);
                ui.set_width(ui.available_width().max(300.0));

                let step = self.login_step();
                let (eyebrow, title, subtitle) = match step {
                    LoginStep::Connecting => (
                        "CONNECTING",
                        "Preparing your session",
                        "Establishing encrypted MTProto transport.".to_string(),
                    ),
                    LoginStep::Credentials => (
                        "STEP 1 OF 3 · API SETUP",
                        "Connect your Telegram app",
                        "Enter the API credentials from your Telegram developer portal."
                            .to_string(),
                    ),
                    LoginStep::Phone => (
                        "STEP 2 OF 3 · ACCOUNT",
                        "Sign in with your phone",
                        "Telegram will deliver a verification code in-app.".to_string(),
                    ),
                    LoginStep::Code => (
                        "STEP 2 OF 3 · VERIFY",
                        "Enter the login code",
                        if self.submitted_phone.is_empty() {
                            "Check Telegram for the verification code we sent.".to_string()
                        } else {
                            format!("Verification code sent to {}.", self.submitted_phone)
                        },
                    ),
                    LoginStep::Password => (
                        "STEP 3 OF 3 · TWO-STEP",
                        "Two-step verification",
                        match &self.snapshot.auth {
                            AuthState::AwaitingPassword { hint: Some(hint) } => {
                                format!("Protected account · Hint: {hint}")
                            }
                            _ => "Enter your Telegram cloud password to continue.".to_string(),
                        },
                    ),
                };

                ui.label(
                    RichText::new(eyebrow)
                        .font(theme::semibold(10.0))
                        .color(p.accent),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(title)
                        .font(theme::semibold(22.0))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(subtitle).size(12.5).color(p.muted));
                ui.add_space(20.0);

                if let Some(error) = self
                    .form_error
                    .clone()
                    .or_else(|| self.snapshot.last_error.clone())
                {
                    if error_banner(ui, p, &error, true) {
                        self.form_error = None;
                        self.send(EngineCommand::DismissError);
                    }
                    ui.add_space(12.0);
                }

                match step {
                    LoginStep::Connecting => {
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Opening encrypted MTProto connection…")
                                    .size(13.0)
                                    .color(p.muted),
                            );
                        });
                    }
                    LoginStep::Credentials => {
                        widgets::field_label(ui, p, "API ID");
                        ui.add_space(4.0);
                        let id_response = widgets::text_field(
                            ui,
                            &mut self.api_id_input,
                            "e.g. 12345678",
                            false,
                            38.0,
                        );
                        ui.add_space(12.0);
                        widgets::field_label(ui, p, "API hash");
                        ui.add_space(4.0);
                        let hash_response = ui
                            .horizontal(|ui| {
                                let field_w = (ui.available_width() - 40.0).max(160.0);
                                let resp = ui
                                    .allocate_ui(vec2(field_w, 38.0), |ui| {
                                        widgets::text_field_id(
                                            ui,
                                            Id::unique("login-api-hash"),
                                            &mut self.api_hash_input,
                                            "32-character hex hash",
                                            !self.show_api_hash,
                                            38.0,
                                        )
                                    })
                                    .inner;
                                if widgets::icon_button_toggle(
                                    ui,
                                    p,
                                    if self.show_api_hash {
                                        Icon::EyeOff
                                    } else {
                                        Icon::Eye
                                    },
                                    if self.show_api_hash {
                                        "Hide API hash"
                                    } else {
                                        "Show API hash"
                                    },
                                    self.show_api_hash,
                                )
                                .clicked()
                                {
                                    self.show_api_hash = !self.show_api_hash;
                                }
                                resp
                            })
                            .inner;
                        if id_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            hash_response.request_focus();
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Obtain credentials at")
                                    .size(11.5)
                                    .color(p.muted),
                            );
                            if widgets::ghost_button(ui, p, "my.telegram.org/apps").clicked() {
                                let _ = open::that("https://my.telegram.org/apps");
                            }
                        });
                        ui.add_space(14.0);
                        let submit = widgets::wide_primary_button(ui, p, "Save and connect", true)
                            .clicked()
                            || (hash_response.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        if submit {
                            self.submit_credentials(&ui.ctx().clone());
                        }
                        if self.show_credentials && self.snapshot.api_hash_set {
                            ui.add_space(8.0);
                            if widgets::ghost_button(ui, p, "Back to phone sign in").clicked() {
                                self.show_credentials = false;
                                self.form_error = None;
                            }
                        }
                    }
                    LoginStep::Phone => {
                        widgets::field_label(ui, p, "Phone number");
                        ui.add_space(4.0);
                        let response = widgets::text_field(
                            ui,
                            &mut self.phone_input,
                            "+1 555 010 1234",
                            false,
                            38.0,
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Include country code. Code arrives inside Telegram.")
                                .size(11.5)
                                .color(p.muted),
                        );
                        ui.add_space(16.0);
                        if widgets::wide_primary_button(ui, p, "Send login code", true).clicked()
                            || (response.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.submit_phone();
                        }
                        ui.add_space(12.0);
                        if widgets::ghost_button(ui, p, "Use different API credentials").clicked() {
                            self.show_credentials = true;
                            self.api_hash_input.clear();
                            self.form_error = None;
                        }
                    }
                    LoginStep::Code => {
                        widgets::field_label(ui, p, "Login code");
                        ui.add_space(4.0);
                        let response =
                            widgets::text_field(ui, &mut self.code_input, "12345", false, 38.0);
                        ui.add_space(16.0);
                        if widgets::wide_primary_button(ui, p, "Verify code", true).clicked()
                            || (response.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.submit_code();
                        }
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if widgets::ghost_button(ui, p, "Resend code").clicked() {
                                let phone = if self.submitted_phone.is_empty() {
                                    self.phone_input.clone()
                                } else {
                                    self.submitted_phone.clone()
                                };
                                self.send(EngineCommand::RequestLoginCode { phone });
                            }
                            ui.label(RichText::new("·").size(12.0).color(p.faint));
                            if widgets::ghost_button(ui, p, "Start over").clicked() {
                                self.send(EngineCommand::Logout);
                                self.submitted_phone.clear();
                                self.code_input.clear();
                            }
                        });
                    }
                    LoginStep::Password => {
                        widgets::field_label(ui, p, "Cloud password");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let response = ui.add_sized(
                                [ui.available_width() - 38.0, 38.0],
                                TextEdit::singleline(&mut self.password_input)
                                    .id(Id::unique("login-2fa-password"))
                                    .hint_text("Your two-step verification password")
                                    .password(!self.show_password)
                                    .font(TextStyle::Body)
                                    .margin(Margin::symmetric(12, 10)),
                            );
                            let eye = if self.show_password {
                                Icon::EyeOff
                            } else {
                                Icon::Eye
                            };
                            if widgets::icon_button(ui, p, eye, "Toggle password visibility")
                                .clicked()
                            {
                                self.show_password = !self.show_password;
                            }
                            if response.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                self.submit_password(&ui.ctx().clone());
                            }
                        });
                        ui.add_space(16.0);
                        if widgets::wide_primary_button(ui, p, "Sign in", true).clicked() {
                            self.submit_password(&ui.ctx().clone());
                        }
                        ui.add_space(10.0);
                        if widgets::ghost_button(ui, p, "Use a different account").clicked() {
                            self.send(EngineCommand::Logout);
                        }
                    }
                }

                ui.add_space(16.0);
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                        icons::paint(ui.painter(), rect, Icon::Lock, p.faint, 1.3);
                        ui.label(
                            RichText::new("End-to-end MTProto transport · Session stored locally")
                                .size(10.5)
                                .color(p.faint),
                        );
                    });
                });
            });
    }

    fn submit_credentials(&mut self, ctx: &egui::Context) {
        let Ok(api_id) = self.api_id_input.trim().parse::<i32>() else {
            self.form_error = Some("API ID must be a number.".into());
            return;
        };
        let hash = self.api_hash_input.trim().to_string();
        if api_id <= 0 {
            self.form_error = Some("API ID must be greater than zero.".into());
            return;
        }
        if !(16..=128).contains(&hash.len()) {
            self.form_error = Some("Enter the full API hash from my.telegram.org.".into());
            return;
        }
        if !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
            self.form_error = Some("API hash must contain only hex characters (0-9, a-f).".into());
            return;
        }
        self.form_error = None;
        self.show_credentials = false;
        self.api_hash_input.clear();
        clear_text_edit_state(ctx, Id::unique("login-api-hash"));
        self.send(EngineCommand::ConfigureApi {
            api_id,
            api_hash: hash,
        });
    }

    fn submit_phone(&mut self) {
        let phone: String = self
            .phone_input
            .trim()
            .chars()
            .filter(|ch| !matches!(ch, ' ' | '-' | '(' | ')'))
            .collect();
        if !(8..=32).contains(&phone.len()) || !phone.starts_with('+') {
            self.form_error =
                Some("Enter your phone number with a country code, e.g. +15550101234.".into());
            return;
        }
        if !phone[1..].chars().all(|ch| ch.is_ascii_digit()) {
            self.form_error =
                Some("Phone number must contain only digits after the country code.".into());
            return;
        }
        self.form_error = None;
        self.submitted_phone = phone.clone();
        self.send(EngineCommand::RequestLoginCode { phone });
    }

    fn submit_code(&mut self) {
        let code = self.code_input.trim().to_string();
        if code.is_empty() || code.len() > 32 {
            self.form_error = Some("Enter the code Telegram sent you.".into());
            return;
        }
        if !code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        {
            self.form_error =
                Some("Login code may only contain letters, digits and hyphens.".into());
            return;
        }
        self.form_error = None;
        self.send(EngineCommand::SubmitLoginCode { code });
    }

    fn submit_password(&mut self, ctx: &egui::Context) {
        if self.password_input.is_empty() || self.password_input.len() > 1024 {
            self.form_error = Some("Enter your two-step verification password.".into());
            return;
        }
        self.form_error = None;
        let password = std::mem::take(&mut self.password_input);
        clear_text_edit_state(ctx, Id::unique("login-2fa-password"));
        self.send(EngineCommand::SubmitTwoFactorPassword { password });
    }

    fn toast(&mut self, ctx: &egui::Context) {
        let Some(state) = self.toast.as_mut() else {
            return;
        };
        let now = Instant::now();
        let toast_id = Id::unique("sonner-toast");
        let hovering = ctx.pointer_hover_pos().is_some_and(|pos| {
            ctx.data(|d| d.get_temp::<egui::Rect>(toast_id.with("rect")))
                .is_some_and(|r| r.contains(pos))
        });

        if hovering && state.dismissing_at.is_none() {
            state.until = now + Duration::from_millis(1800);
        } else if state.dismissing_at.is_none() && now >= state.until {
            state.dismissing_at = Some(now);
        }

        if let Some(dismissed_at) = state.dismissing_at
            && dismissed_at.elapsed() >= Duration::from_millis(180)
        {
            self.toast = None;
            motion::reset(ctx, toast_id.with("enter"));
            return;
        }

        let is_exiting = state.dismissing_at.is_some();
        let target = if is_exiting { 0.0 } else { 1.0 };
        let dur = if is_exiting { 0.16 } else { 0.22 };
        let anim_t = motion::transition_enter(
            ctx,
            toast_id.with("enter"),
            target,
            0.0,
            dur,
            Curve::EaseOutStrong,
        );

        if anim_t <= 0.01 && is_exiting {
            self.toast = None;
            motion::reset(ctx, toast_id.with("enter"));
            return;
        }

        let text = state.text.clone();
        let kind = state.kind;
        let p = self.palette;
        let (color, icon) = match kind {
            ToastKind::Info => (p.accent, Icon::CheckCircle),
            ToastKind::Error => (p.danger, Icon::Alert),
        };

        let y_offset = -22.0 + (1.0 - anim_t) * 14.0;
        let mut clicked_dismiss = false;

        let area_resp = egui::Area::new(toast_id)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, y_offset))
            .order(Order::Foreground)
            .show(ctx, |ui| {
                ui.multiply_opacity(anim_t);
                let frame = Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.stroke_strong))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(egui::Shadow {
                        offset: [0, 12],
                        blur: 30,
                        spread: 0,
                        color: p.shadow,
                    })
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_max_width(480.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 9.0;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(17.0), Sense::hover());
                            icons::paint(ui.painter(), rect, icon, color, 1.75);
                            ui.add(
                                egui::Label::new(RichText::new(text).size(12.5).color(p.text))
                                    .wrap(),
                            );
                            if widgets::icon_button_sized(ui, &p, Icon::X, "Dismiss", 20.0, p.faint)
                                .clicked()
                            {
                                clicked_dismiss = true;
                            }
                        });
                    });
                theme::paint_top_specular(ui.painter(), frame.response.rect, 12.0, p.highlight);
                frame.response.rect
            });

        ctx.data_mut(|d| d.insert_temp(toast_id.with("rect"), area_resp.inner));

        if clicked_dismiss && let Some(state) = self.toast.as_mut() {
            state.dismissing_at = Some(now);
        }
    }

    fn drop_overlay(&self, ctx: &egui::Context) {
        let active = self.snapshot.auth.is_authenticated()
            && ctx.input(|input| !input.raw.hovered_files.is_empty());
        let anim_t = motion::transition_bool(
            ctx,
            Id::unique("drop-overlay-anim"),
            active,
            0.16,
            Curve::EaseOutStrong,
        );
        if anim_t <= 0.01 {
            return;
        }
        let p = self.palette;
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Foreground,
            Id::unique("drop-overlay"),
        ));
        painter.rect_filled(rect, 0, Color32::from_black_alpha((145.0 * anim_t) as u8));
        let scale = motion::lerp(0.95, 1.0, anim_t);
        let card = egui::Rect::from_center_size(rect.center(), vec2(440.0, 210.0) * scale);
        painter.rect_filled(
            card,
            CornerRadius::same(18),
            motion::with_alpha(p.panel, anim_t),
        );
        painter.rect_stroke(
            card,
            CornerRadius::same(18),
            Stroke::new(1.5, motion::with_alpha(p.accent, 0.75 * anim_t)),
            StrokeKind::Inside,
        );
        theme::paint_top_specular(
            &painter,
            card,
            18.0,
            motion::with_alpha(p.highlight, anim_t),
        );

        let badge_center = card.center() - vec2(0.0, 40.0 * scale);
        painter.circle_filled(
            badge_center,
            26.0 * scale,
            motion::with_alpha(p.accent_soft, anim_t),
        );
        icons::paint_centered(
            &painter,
            badge_center,
            28.0 * scale,
            Icon::Upload,
            motion::with_alpha(p.accent, anim_t),
            2.0,
        );
        painter.text(
            card.center() + vec2(0.0, 18.0 * scale),
            Align2::CENTER_CENTER,
            "Drop to add to queue",
            theme::semibold(18.0),
            motion::with_alpha(p.text, anim_t),
        );
        painter.text(
            card.center() + vec2(0.0, 44.0 * scale),
            Align2::CENTER_CENTER,
            "Folders scan recursively in natural numeric order",
            TextStyle::Small.resolve(ctx.style_of(ctx.theme()).as_ref()),
            motion::with_alpha(p.muted, anim_t),
        );
    }
}

fn logo(ui: &mut egui::Ui, p: &Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let radius = CornerRadius::same((size * 0.28).round() as u8);
    ui.painter().rect_filled(rect, radius, p.accent);
    theme::paint_top_specular(
        ui.painter(),
        rect,
        size * 0.22,
        Color32::from_rgba_unmultiplied(255, 255, 255, 55),
    );
    icons::paint(
        ui.painter(),
        egui::Rect::from_center_size(rect.center(), Vec2::splat(size * 0.58)),
        Icon::Send,
        p.on_accent,
        size * 0.048,
    );
}

fn hero_feature(ui: &mut egui::Ui, p: &Palette, icon: Icon, title: &str, body: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 11.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.card);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(1.0, p.stroke),
            StrokeKind::Inside,
        );
        icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
            icon,
            p.accent,
            1.6,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(
                RichText::new(title)
                    .font(theme::semibold(12.5))
                    .color(p.text),
            );
            ui.label(RichText::new(body).size(11.0).color(p.muted));
        });
    });
}

fn paint_subtle_ambient(ui: &egui::Ui, p: &Palette, rect: egui::Rect) {
    if p.dark {
        return;
    }
    let painter = ui.painter();
    painter.circle_filled(
        pos2(rect.center().x - 180.0, rect.center().y - 140.0),
        280.0,
        Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 7),
    );
}

fn error_banner(ui: &mut egui::Ui, p: &Palette, message: &str, dismissible: bool) -> bool {
    let mut dismissed = false;
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            p.danger.r(),
            p.danger.g(),
            p.danger.b(),
            22,
        ))
        .stroke(Stroke::new(1.0, p.danger.gamma_multiply(0.4)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                icons::paint(ui.painter(), rect, Icon::Alert, p.danger, 1.6);
                ui.add(egui::Label::new(RichText::new(message).size(12.0).color(p.text)).wrap());
                if dismissible {
                    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                        if widgets::icon_button_sized(ui, p, Icon::X, "Dismiss", 22.0, p.muted)
                            .clicked()
                        {
                            dismissed = true;
                        }
                    });
                }
            });
        });
    dismissed
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Pause,
    Resume,
    Retry,
    Remove,
    Up,
    Down,
    Reveal,
    EditCaption,
}

fn workspace_frame(_p: &Palette, horizontal_padding: i8) -> Frame {
    Frame::new()
        .fill(Color32::TRANSPARENT)
        .inner_margin(Margin::symmetric(horizontal_padding, 12))
}

impl UploaderApp {
    fn selected_destination(&self) -> Option<ChatSummary> {
        let id = self.snapshot.selected_chat?;
        if let Some(chat) = self.snapshot.chats.iter().find(|chat| chat.id == id) {
            return Some(chat.clone());
        }
        if let Some(contact) = self.snapshot.contacts.iter().find(|c| c.id == id) {
            return Some(ChatSummary {
                id: contact.id,
                title: contact.name.clone(),
                username: contact.username.clone(),
                kind: ChatKind::User,
                forum: false,
                created_by_me: false,
                archived: false,
                unread_count: 0,
                muted: false,
            });
        }
        None
    }

    fn toggle_inspector_responsive(&mut self, available_w: f32, show_inspector: bool) {
        resolve_responsive_toggle(
            true,
            show_inspector,
            &mut self.sidebar_open,
            &mut self.inspector_open,
            self.sidebar_width,
            available_w,
        );
        self.save_prefs();
    }

    fn open_sidebar_responsive(&mut self, available_w: f32) {
        resolve_responsive_toggle(
            false,
            false,
            &mut self.sidebar_open,
            &mut self.inspector_open,
            self.sidebar_width,
            available_w,
        );
    }

    fn workspace(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;

        // Keep a usable centre pane at every window size. The inspector steps
        // aside first, then the sidebar is capped behind the fixed folder rail.
        let win_w = ui.ctx().content_rect().width();
        let available_w = (ui.available_width() - FOLDER_RAIL_WIDTH).max(320.0);

        if !self.any_modal_open() {
            if ui
                .ctx()
                .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::B))
            {
                if self.sidebar_open {
                    self.sidebar_open = false;
                } else {
                    self.open_sidebar_responsive(available_w);
                }
                self.save_prefs();
            }
            if ui
                .ctx()
                .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O))
            {
                self.pick_files(false);
            }
            if !ui.ctx().egui_wants_keyboard_input()
                && !self.snapshot.queue.is_empty()
                && ui
                    .ctx()
                    .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
            {
                if self.snapshot.queue_running {
                    self.send(EngineCommand::PauseAll);
                } else {
                    self.send(EngineCommand::StartQueue);
                }
            }
        }

        let sidebar_w = if self.sidebar_open {
            self.sidebar_width
        } else {
            0.0
        };
        let sidebar_max = sidebar_max_width(available_w, win_w);
        let show_inspector =
            self.inspector_open && available_w >= sidebar_w + INSPECTOR_WIDTH + 460.0;

        self.sync_global_file_search(ui.ctx());
        self.workspace_glass = WorkspaceGlassLayout::default();

        let filter_anchor = self.folder_rail(ui, &p, available_w);
        self.sidebar(ui, &p, sidebar_max);
        if show_inspector {
            self.inspector(ui, &p);
        }
        self.center(ui, &p, available_w, show_inspector);
        if self.filter_popover_open
            && let Some(anchor) = filter_anchor
        {
            self.folder_filter_popover(ui.ctx(), &p, anchor);
        } else {
            motion::reset(ui.ctx(), Id::unique("filter-popover-anim"));
        }
    }

    /// Far-left vertical Telegram folder rail (`All Chats` + user folders + bottom filter sliders).
    fn folder_rail(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        available_w: f32,
    ) -> Option<egui::Rect> {
        let mut filter_anchor = None;
        let rail_frame = Frame::new()
            .fill(if p.dark {
                Color32::from_rgba_unmultiplied(0x00, 0x00, 0x00, 240)
            } else {
                Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 224)
            })
            .inner_margin(Margin::symmetric(6, 12));

        egui::Panel::left("folder-rail")
            .exact_size(FOLDER_RAIL_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(rail_frame)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let scroll_h = (ui.available_height() - 52.0).max(80.0);
                    let total_unread: u32 = self
                        .snapshot
                        .chats
                        .iter()
                        .filter(|c| {
                            !c.archived && chat_matches(c, self.filter, self.show_joined, None, "")
                        })
                        .fold(0u32, |acc, c| acc.saturating_add(c.unread_count));
                    let all_active =
                        self.sidebar_tab == SidebarTab::Messages && self.selected_folder.is_none();

                    let folders = self.snapshot.folders.clone();
                    egui::ScrollArea::vertical()
                        .id_salt("folder-rail-scroll")
                        .max_height(scroll_h)
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            let all_rect = folder_rail_item(
                                ui,
                                p,
                                Id::unique("folder-all-chats"),
                                Icon::Chats,
                                "All Chats",
                                total_unread,
                                false,
                                all_active,
                            );
                            if let Some(active_r) = all_rect {
                                if all_active {
                                    self.workspace_glass.folder_active_pill = Some(active_r);
                                } else {
                                    self.selected_folder = None;
                                    self.sidebar_tab = SidebarTab::Messages;
                                    self.open_sidebar_responsive(available_w);
                                    self.save_prefs();
                                }
                            }

                            for folder in &folders {
                                let is_active = self.sidebar_tab == SidebarTab::Messages
                                    && self.selected_folder == Some(folder.id);
                                let muted = folder.unread_count > 0 && !folder.has_unmuted_unread;
                                if let Some(rect_or_clicked) = folder_rail_item(
                                    ui,
                                    p,
                                    Id::unique(("folder-item", folder.id)),
                                    icons::icon_for_folder(folder.icon),
                                    &folder.title,
                                    folder.unread_count,
                                    muted,
                                    is_active,
                                ) {
                                    if is_active {
                                        self.workspace_glass.folder_active_pill =
                                            Some(rect_or_clicked);
                                    } else {
                                        self.selected_folder = Some(folder.id);
                                        self.sidebar_tab = SidebarTab::Messages;
                                        self.open_sidebar_responsive(available_w);
                                        self.save_prefs();
                                    }
                                }
                            }
                        });

                    // Bottom sliders button (Filter & Glass settings popover)
                    let bottom_gap = (ui.available_height() - 44.0).max(4.0);
                    ui.add_space(bottom_gap);
                    let (btn_rect, btn_resp) =
                        ui.allocate_exact_size(Vec2::splat(40.0), Sense::click());
                    filter_anchor = Some(btn_rect);
                    let hover_t = motion::transition_bool(
                        ui.ctx(),
                        btn_resp.id.with("hover"),
                        btn_resp.hovered(),
                        0.12,
                        Curve::EaseOutStrong,
                    );
                    let active_t = motion::transition_bool(
                        ui.ctx(),
                        btn_resp.id.with("open"),
                        self.filter_popover_open,
                        0.14,
                        Curve::EaseOutStrong,
                    );
                    let fill = motion::lerp_color(
                        motion::lerp_color(
                            if p.dark {
                                Color32::from_rgb(0x21, 0x21, 0x24)
                            } else {
                                Color32::from_rgb(0xF1, 0xF1, 0xF3)
                            },
                            p.card_hover,
                            hover_t,
                        ),
                        p.accent_soft,
                        active_t,
                    );
                    ui.painter().circle_filled(btn_rect.center(), 19.0, fill);
                    ui.painter().circle_stroke(
                        btn_rect.center(),
                        19.0,
                        Stroke::new(
                            1.0,
                            motion::lerp_color(
                                p.stroke,
                                motion::with_alpha(p.accent, 0.7),
                                active_t,
                            ),
                        ),
                    );
                    icons::paint(
                        ui.painter(),
                        egui::Rect::from_center_size(btn_rect.center(), Vec2::splat(18.0)),
                        Icon::Sliders,
                        motion::lerp_color(p.muted, p.accent, active_t.max(hover_t * 0.5)),
                        1.7,
                    );
                    if btn_resp.on_hover_text("Filter chats").clicked() {
                        self.filter_popover_open = !self.filter_popover_open;
                    }
                });
            });
        filter_anchor
    }

    fn folder_filter_popover(&mut self, ctx: &egui::Context, p: &Palette, anchor: egui::Rect) {
        let enter_t = motion::transition_enter(
            ctx,
            Id::unique("filter-popover-anim"),
            1.0,
            0.0,
            0.16,
            Curve::EaseOutStrong,
        );
        let y_shift = (1.0 - enter_t) * 10.0;
        let area_resp = egui::Area::new(Id::unique("folder-filter-popover"))
            .order(Order::Foreground)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(pos2(anchor.right() + 10.0, anchor.bottom() + y_shift))
            .show(ctx, |ui| {
                ui.multiply_opacity(enter_t);
                theme::modal_frame(p)
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(256.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Filters")
                                    .font(theme::semibold(13.5))
                                    .color(p.text),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::icon_button(ui, p, Icon::X, "Close").clicked() {
                                    self.filter_popover_open = false;
                                }
                            });
                        });
                        ui.add_space(8.0);
                        widgets::section_label(ui, p, "Destination type");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if widgets::chip(ui, p, "All", self.filter == ChatFilter::All).clicked()
                            {
                                self.filter = ChatFilter::All;
                            }
                            if widgets::chip(ui, p, "Groups", self.filter == ChatFilter::Groups)
                                .clicked()
                            {
                                self.filter = ChatFilter::Groups;
                            }
                            if widgets::chip(ui, p, "Channels", self.filter == ChatFilter::Channels)
                                .clicked()
                            {
                                self.filter = ChatFilter::Channels;
                            }
                        });
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.label(
                                    RichText::new("Include joined chats")
                                        .font(theme::semibold(12.0))
                                        .color(p.text),
                                );
                                ui.label(
                                    RichText::new("Show non-owner groups & channels")
                                        .size(10.5)
                                        .color(p.muted),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut show = self.show_joined;
                                if widgets::toggle_switch(ui, p, &mut show).changed() {
                                    self.show_joined = show;
                                    self.save_prefs();
                                }
                            });
                        });
                        ui.add_space(10.0);
                        widgets::divider(ui, p);
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if widgets::secondary_button(
                                ui,
                                p,
                                "Refresh",
                                Some(Icon::Refresh),
                                true,
                            )
                            .clicked()
                            {
                                self.send(EngineCommand::RefreshDialogs);
                                self.filter_popover_open = false;
                            }
                            let theme_label = if self.theme == ThemeMode::Dark {
                                "Light mode"
                            } else {
                                "Dark mode"
                            };
                            let theme_icon = if self.theme == ThemeMode::Dark {
                                Icon::Sun
                            } else {
                                Icon::Moon
                            };
                            let btn = widgets::secondary_button(
                                ui,
                                p,
                                theme_label,
                                Some(theme_icon),
                                true,
                            );
                            if btn.clicked() {
                                self.toggle_theme(ctx, btn.rect.center());
                                self.filter_popover_open = false;
                            }
                        });
                    });
            });
        let clicked_outside = ctx.input(|i| {
            i.pointer.primary_clicked()
                && i.pointer.interact_pos().is_some_and(|pos| {
                    !area_resp.response.rect.contains(pos) && !anchor.contains(pos)
                })
        });
        if clicked_outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.filter_popover_open = false;
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, p: &Palette, max_width: f32) {
        let drawer_t = motion::transition_bool(
            ui.ctx(),
            Id::unique("sidebar-drawer-anim"),
            self.sidebar_open,
            0.22,
            Curve::Drawer,
        );
        if drawer_t <= 0.01 && !self.sidebar_open {
            if self.anim.sidebar_resize_dirty {
                self.anim.sidebar_resize_dirty = false;
                self.save_prefs();
            }
            return;
        }

        let max_width = max_width.max(304.0);
        // Tight 2px right margin places the visible card border directly inside
        // egui's 7px resize grab band so dragging the right edge responds reliably.
        let outer_frame = Frame::new()
            .fill(Color32::TRANSPARENT)
            .inner_margin(Margin {
                left: 4,
                right: 2,
                top: 10,
                bottom: 10,
            });
        let animating = !self.sidebar_open || drawer_t < 0.995;
        let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());

        if animating {
            let anim_w = (self.sidebar_width.clamp(304.0, max_width) * drawer_t).max(28.0);
            egui::Panel::left("destinations-anim")
                .resizable(false)
                .exact_size(anim_w)
                .show_separator_line(false)
                .frame(outer_frame)
                .show(ui, |ui| {
                    ui.multiply_opacity(drawer_t);
                    self.sidebar_panel_contents(ui, p, false);
                });
            return;
        }

        let panel_resp = egui::Panel::left("destinations")
            .resizable(true)
            .default_size(self.sidebar_width.clamp(304.0, max_width))
            .min_size(304.0)
            .max_size(max_width)
            .show_separator_line(false)
            .frame(outer_frame)
            .show(ui, |ui| {
                self.sidebar_panel_contents(ui, p, true);
            });

        let new_w = panel_resp.response.rect.width().clamp(304.0, max_width);
        if (new_w - self.sidebar_width).abs() > 0.5 {
            self.sidebar_width = new_w;
            self.anim.sidebar_resize_dirty = true;
        }
        if self.anim.sidebar_resize_dirty && !pointer_down {
            self.anim.sidebar_resize_dirty = false;
            self.save_prefs();
        }
    }

    fn sidebar_panel_contents(&mut self, ui: &mut egui::Ui, p: &Palette, interactive_edge: bool) {
        let card_rect = ui.max_rect();
        ui.expand_to_include_rect(card_rect);
        self.workspace_glass.sidebar_panel = Some(card_rect);

        let glass_fill = if p.dark {
            Color32::from_rgba_unmultiplied(0x18, 0x18, 0x18, 240)
        } else {
            Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 232)
        };
        ui.painter()
            .rect_filled(card_rect, CornerRadius::same(18), glass_fill);
        ui.painter().rect_stroke(
            card_rect,
            CornerRadius::same(18),
            Stroke::new(1.0, p.stroke_strong),
            StrokeKind::Inside,
        );
        theme::paint_top_specular(ui.painter(), card_rect, 18.0, p.highlight);

        if interactive_edge {
            let edge_hovered = ui.ctx().input(|i| {
                i.pointer.hover_pos().is_some_and(|pos| {
                    pos.y >= card_rect.top() + 18.0
                        && pos.y <= card_rect.bottom() - 18.0
                        && (pos.x - card_rect.right()).abs() <= 7.0
                })
            });
            let handle_t = motion::transition_bool(
                ui.ctx(),
                Id::unique("sidebar-edge-grab-hint"),
                edge_hovered,
                0.14,
                Curve::EaseOutStrong,
            );
            if handle_t > 0.02 {
                let pill_rect = egui::Rect::from_center_size(
                    pos2(card_rect.right() - 1.5, card_rect.center().y),
                    vec2(3.0, 28.0 + 18.0 * handle_t),
                );
                ui.painter().rect_filled(
                    pill_rect,
                    CornerRadius::same(2),
                    motion::with_alpha(p.accent, 0.72 * handle_t),
                );
            }
        }

        let inner_rect = card_rect.shrink2(vec2(12.0, 12.0));
        let mut inner_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::top_down(Align::LEFT)),
        );

        if self.sidebar_tab != self.anim.last_sidebar_tab {
            let prev_tab = self.anim.last_sidebar_tab;
            self.anim.outgoing_sidebar_tab = Some(prev_tab);
            self.anim.sidebar_tab_dir = if self.sidebar_tab.index() > prev_tab.index() {
                1.0
            } else {
                -1.0
            };
            self.anim.last_sidebar_tab = self.sidebar_tab;
            motion::reset(inner_ui.ctx(), Id::unique("sidebar-tab-transition"));
            inner_ui.ctx().request_repaint();
        }

        if self.selected_folder != self.anim.last_folder {
            self.anim.last_folder = self.selected_folder;
            motion::reset(inner_ui.ctx(), Id::unique("sidebar-folder-transition"));
        }

        let tab_t = motion::transition(
            inner_ui.ctx(),
            Id::unique("sidebar-tab-transition"),
            1.0,
            0.0,
            0.26,
            Curve::EaseOutStrong,
        );
        let folder_enter = motion::transition_enter(
            inner_ui.ctx(),
            Id::unique("sidebar-folder-transition"),
            1.0,
            0.0,
            0.18,
            Curve::EaseOutStrong,
        );

        self.sidebar_top_header(&mut inner_ui, p, tab_t);

        // Fixed top and bottom geometry across all four tabs ensures left<->right
        // tab switches never jump or wobble vertically.
        let scroll_top = inner_ui.cursor().top();
        let scroll_h = (card_rect.bottom() - 12.0 - scroll_top).max(96.0);
        let content_rect = egui::Rect::from_min_max(
            pos2(inner_rect.left(), scroll_top),
            pos2(inner_rect.right(), card_rect.bottom() - 12.0),
        );
        let slide_clip_rect = egui::Rect::from_min_max(
            pos2(card_rect.left() + 4.0, scroll_top),
            pos2(card_rect.right() - 4.0, card_rect.bottom() - 12.0),
        )
        .intersect(inner_ui.clip_rect());

        let travel = content_rect.width() + 12.0;
        if tab_t < 0.995
            && let Some(out_tab) = self.anim.outgoing_sidebar_tab
        {
            let out_offset = -travel * tab_t * self.anim.sidebar_tab_dir;
            let out_alpha = (1.0 - tab_t * 0.65).clamp(0.0, 1.0);
            let mut out_ui = inner_ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("sidebar-tab-layer", out_tab.index()))
                    .max_rect(content_rect.translate(vec2(out_offset, 0.0)))
                    .layout(Layout::top_down(Align::LEFT)),
            );
            out_ui.set_clip_rect(slide_clip_rect);
            out_ui.multiply_opacity(out_alpha);
            self.render_sidebar_tab_view(&mut out_ui, p, out_tab, scroll_h, false);
        } else {
            self.anim.outgoing_sidebar_tab = None;
        }

        let in_offset = travel * (1.0 - tab_t) * self.anim.sidebar_tab_dir;
        let folder_shift = (1.0 - folder_enter) * 6.0;
        let in_alpha = (0.35 + 0.65 * tab_t) * (0.60 + 0.40 * folder_enter);
        let mut view_ui = inner_ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("sidebar-tab-layer", self.sidebar_tab.index()))
                .max_rect(content_rect.translate(vec2(in_offset, folder_shift)))
                .layout(Layout::top_down(Align::LEFT)),
        );
        view_ui.set_clip_rect(slide_clip_rect);
        view_ui.multiply_opacity(in_alpha);
        self.render_sidebar_tab_view(&mut view_ui, p, self.sidebar_tab, scroll_h, tab_t >= 0.88);

        let dock_rect = egui::Rect::from_min_max(
            pos2(card_rect.left() + 10.0, card_rect.bottom() - 64.0),
            pos2(card_rect.right() - 10.0, card_rect.bottom() - 10.0),
        );
        self.sidebar_bottom_dock(inner_ui.ctx(), p, dock_rect);
        if self.sidebar_tab != self.anim.last_sidebar_tab {
            inner_ui.ctx().request_repaint();
        }
    }

    fn render_sidebar_tab_view(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        tab: SidebarTab,
        scroll_h: f32,
        settled: bool,
    ) {
        let mut draw_search = |ui: &mut egui::Ui, id_salt: &str, hint: &str, is_messages: bool| {
            let (search_response, search_rect) =
                widgets::pill_search_input_id(ui, p, id_salt, &mut self.search, hint);
            if settled {
                self.workspace_glass.search_pill = Some(search_rect);
            }
            if is_messages
                && search_response.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                self.search_now();
            }
            ui.add_space(10.0);
        };

        match tab {
            SidebarTab::Contacts => {
                draw_search(ui, "sidebar_search_contacts", "Search contacts", false);
                let list_h = (scroll_h - 48.0).max(60.0);
                self.sidebar_contacts_view(ui, p, list_h);
            }
            SidebarTab::Messages => {
                draw_search(ui, "sidebar_search_messages", "Search", true);
                let list_h = (scroll_h - 48.0).max(60.0);
                self.sidebar_messages_view(ui, p, list_h);
            }
            SidebarTab::Settings => {
                if settled {
                    self.workspace_glass.search_pill = None;
                }
                self.sidebar_settings_view(ui, p, scroll_h);
            }
            SidebarTab::Profile => {
                if settled {
                    self.workspace_glass.search_pill = None;
                }
                self.sidebar_profile_view(ui, p, scroll_h);
            }
        }
    }

    fn sidebar_tab_title(&self, tab: SidebarTab) -> String {
        match tab {
            SidebarTab::Messages => self
                .selected_folder
                .and_then(|fid| self.snapshot.folders.iter().find(|f| f.id == fid))
                .map(|f| f.title.clone())
                .unwrap_or_else(|| "Chats".into()),
            SidebarTab::Contacts => "Contacts".into(),
            SidebarTab::Settings => "Settings".into(),
            SidebarTab::Profile => "Profile".into(),
        }
    }

    fn sidebar_top_header(&mut self, ui: &mut egui::Ui, p: &Palette, tab_t: f32) {
        let title = self.sidebar_tab_title(self.sidebar_tab);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let right_reserved = match self.sidebar_tab {
                SidebarTab::Messages => 70.0,
                SidebarTab::Contacts => 36.0,
                SidebarTab::Settings | SidebarTab::Profile => 4.0,
            };
            let title_bounds = ui.available_rect_before_wrap();
            let title_clip = egui::Rect::from_min_max(
                title_bounds.min,
                pos2(
                    (title_bounds.right() - right_reserved).max(title_bounds.left() + 60.0),
                    title_bounds.bottom(),
                ),
            );
            let title_shift_range = 24.0;
            let show_outgoing_title = tab_t < 0.995 && self.anim.outgoing_sidebar_tab.is_some();
            if show_outgoing_title && let Some(out_tab) = self.anim.outgoing_sidebar_tab {
                let out_title = self.sidebar_tab_title(out_tab);
                let out_shift = -title_shift_range * tab_t * self.anim.sidebar_tab_dir;
                let out_alpha = (1.0 - tab_t * 2.2).clamp(0.0, 1.0);
                if out_alpha > 0.01 {
                    let mut out_title_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(title_clip.translate(vec2(out_shift, 0.0)))
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    out_title_ui.set_clip_rect(title_clip.intersect(ui.clip_rect()));
                    out_title_ui.multiply_opacity(out_alpha);
                    out_title_ui.add(
                        egui::Label::new(
                            RichText::new(out_title)
                                .font(theme::semibold(18.0))
                                .color(p.text),
                        )
                        .truncate(),
                    );
                }
            }
            let title_shift = (1.0 - tab_t) * title_shift_range * self.anim.sidebar_tab_dir;
            let in_alpha = if show_outgoing_title {
                ((tab_t - 0.28) / 0.72).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let mut title_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(title_clip.translate(vec2(title_shift, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
            );
            title_ui.set_clip_rect(title_clip.intersect(ui.clip_rect()));
            title_ui.multiply_opacity(in_alpha);
            title_ui.add(
                egui::Label::new(
                    RichText::new(title)
                        .font(theme::semibold(18.0))
                        .color(p.text),
                )
                .truncate(),
            );
            ui.advance_cursor_after_rect(title_ui.min_rect().intersect(title_clip));
            if self.sidebar_tab == SidebarTab::Messages && self.filter != ChatFilter::All {
                let chip_label = match self.filter {
                    ChatFilter::Groups => "Groups ×",
                    ChatFilter::Channels => "Channels ×",
                    ChatFilter::All => "",
                };
                if widgets::chip(ui, p, chip_label, true).clicked() {
                    self.filter = ChatFilter::All;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                match self.sidebar_tab {
                    SidebarTab::Messages => {
                        let create_enabled =
                            !self.snapshot.creating_chat && !self.snapshot.queue_running;
                        if widgets::icon_button_enabled(
                            ui,
                            p,
                            Icon::Compose,
                            "New group or channel",
                            create_enabled,
                            p.text,
                        )
                        .clicked()
                        {
                            self.open_create_chat();
                        }
                        if widgets::icon_button(ui, p, Icon::Refresh, "Refresh chats & folders")
                            .clicked()
                        {
                            self.send(EngineCommand::RefreshDialogs);
                        }
                    }
                    SidebarTab::Contacts => {
                        if widgets::icon_button(ui, p, Icon::Refresh, "Refresh contacts").clicked()
                        {
                            self.send(EngineCommand::RefreshContacts);
                        }
                    }
                    SidebarTab::Settings | SidebarTab::Profile => {}
                }
            });
        });
        ui.add_space(8.0);
    }

    fn sidebar_messages_view(&mut self, ui: &mut egui::Ui, p: &Palette, scroll_h: f32) {
        let folder_chat_ids: Option<Vec<i64>> = self.selected_folder.and_then(|fid| {
            self.snapshot
                .folders
                .iter()
                .find(|f| f.id == fid)
                .map(|f| f.chat_ids.clone())
        });
        let filtered: Vec<usize> = self
            .snapshot
            .chats
            .iter()
            .enumerate()
            .filter(|(_, chat)| {
                chat_matches(
                    chat,
                    self.filter,
                    self.show_joined,
                    folder_chat_ids.as_deref(),
                    &self.search,
                )
            })
            .map(|(index, _)| index)
            .collect();

        let searching = self.search.trim().chars().count() >= 2;
        if self.snapshot.chats_loading && self.snapshot.chats.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(20.0).color(p.accent));
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Loading your chats & folders…")
                        .size(12.5)
                        .color(p.muted),
                );
            });
        }
        if let Some(error) = self.snapshot.chats_error.clone() {
            ui.add_space(6.0);
            error_banner(ui, p, &error, true);
        }

        let mut clicked_chat = None;
        egui::ScrollArea::vertical()
            .id_salt("chat-list")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if searching {
                    self.sidebar_file_hits(ui, p);
                    ui.horizontal(|ui| {
                        widgets::section_label(ui, p, "Chats");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(filtered.len().to_string())
                                    .font(theme::tabular(10.5))
                                    .color(p.faint),
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
                if filtered.is_empty() {
                    let hidden_joined_exist = !self.show_joined
                        && self.snapshot.chats.iter().any(|chat| {
                            chat_matches(
                                chat,
                                self.filter,
                                true,
                                folder_chat_ids.as_deref(),
                                &self.search,
                            )
                        });
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        widgets::icon(ui, p, Icon::Search, 28.0, p.faint);
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(if self.snapshot.chats.is_empty() {
                                "No chats loaded yet"
                            } else if hidden_joined_exist {
                                "Only joined chats in this view"
                            } else {
                                "No chats match this filter"
                            })
                            .size(13.0)
                            .color(p.muted),
                        );
                        if self.snapshot.chats.is_empty() {
                            ui.add_space(6.0);
                            if widgets::ghost_button(ui, p, "Load chats").clicked() {
                                self.send(EngineCommand::RefreshDialogs);
                            }
                        } else if hidden_joined_exist {
                            ui.add_space(8.0);
                            if widgets::secondary_button(ui, p, "Show joined chats", None, true)
                                .clicked()
                            {
                                self.show_joined = true;
                                self.save_prefs();
                            }
                        }
                    });
                }
                let total_rows = filtered.len();
                for (row_pos, index) in filtered.into_iter().enumerate() {
                    let chat = &self.snapshot.chats[index];
                    let is_selected = self.snapshot.selected_chat == Some(chat.id);
                    if chat_row(ui, p, chat, is_selected, row_pos + 1 < total_rows) {
                        clicked_chat = Some(chat.id);
                    }
                }
                ui.add_space(74.0);
            });

        if let Some(chat_id) = clicked_chat {
            self.send(EngineCommand::SelectTarget { chat_id });
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    fn sidebar_contacts_view(&mut self, ui: &mut egui::Ui, p: &Palette, scroll_h: f32) {
        let query = self.search.trim().to_lowercase();
        let contacts: Vec<ContactSummary> = self
            .snapshot
            .contacts
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.username
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();

        if self.snapshot.contacts_loading && self.snapshot.contacts.is_empty() {
            ui.add_space(28.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(20.0).color(p.accent));
                ui.add_space(6.0);
                ui.label(RichText::new("Loading contacts…").size(12.5).color(p.muted));
            });
            return;
        }
        if let Some(error) = self.snapshot.contacts_error.clone() {
            error_banner(ui, p, &error, true);
        }

        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt("contacts-list")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if contacts.is_empty() {
                    ui.add_space(44.0);
                    ui.vertical_centered(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
                        ui.painter().circle_filled(
                            icon_rect.center(),
                            32.0,
                            if p.dark {
                                p.accent_soft
                            } else {
                                Color32::from_rgb(0xEB, 0xF5, 0xFE)
                            },
                        );
                        icons::paint_centered(
                            ui.painter(),
                            icon_rect.center(),
                            28.0,
                            Icon::Contact,
                            p.accent,
                            1.8,
                        );
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(if query.is_empty() {
                                "No contacts on Telegram yet"
                            } else {
                                "No contacts match search"
                            })
                            .font(theme::semibold(14.5))
                            .color(p.text),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(if query.is_empty() {
                                "Your synced Telegram contacts will appear here."
                            } else {
                                "Try a different name or @username."
                            })
                            .size(11.5)
                            .color(p.muted),
                        );
                        if query.is_empty() {
                            ui.add_space(12.0);
                            if widgets::primary_button(
                                ui,
                                p,
                                "Refresh contacts",
                                Some(Icon::Refresh),
                                true,
                            )
                            .clicked()
                            {
                                self.send(EngineCommand::RefreshContacts);
                            }
                        }
                    });
                } else {
                    let count = contacts.len();
                    for (idx, contact) in contacts.iter().enumerate() {
                        let sel = self.snapshot.selected_chat == Some(contact.id);
                        if contact_row_liquid(ui, p, contact, sel, idx + 1 < count) {
                            clicked = Some(contact.id);
                        }
                    }
                }
                ui.add_space(74.0);
            });
        if let Some(chat_id) = clicked {
            self.send(EngineCommand::SelectTarget { chat_id });
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    fn sidebar_settings_view(&mut self, ui: &mut egui::Ui, p: &Palette, scroll_h: f32) {
        let ctx = ui.ctx().clone();
        egui::ScrollArea::vertical()
            .id_salt("settings-sidebar-scroll")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;

                if p.dark {
                    // Telegram Dark Settings layout: centered avatar with camera badge +
                    // centered identity header, followed by #212124 grouped card sections.
                    if let Some(account) = self.snapshot.account.clone() {
                        ui.add_space(4.0);
                        ui.vertical_centered(|ui| {
                            let updating = self.snapshot.profile_updating;
                            let sense = if updating {
                                Sense::hover()
                            } else {
                                Sense::click()
                            };
                            let (av_rect, av_resp) =
                                ui.allocate_exact_size(Vec2::splat(76.0), sense);
                            let av_hover = motion::transition_bool(
                                ui.ctx(),
                                av_resp.id.with("hover"),
                                av_resp.hovered() && !updating,
                                0.12,
                                Curve::EaseOutStrong,
                            );
                            if av_hover > 0.01 {
                                ui.painter().circle_stroke(
                                    av_rect.center(),
                                    38.5,
                                    Stroke::new(2.0, motion::with_alpha(p.accent, 0.75 * av_hover)),
                                );
                            }
                            self.paint_account_avatar(
                                ui.painter(),
                                p,
                                av_rect.center(),
                                72.0,
                                &account.name,
                            );
                            let badge_center = av_rect.right_bottom() - vec2(12.0, 12.0);
                            ui.painter().circle_filled(
                                badge_center,
                                12.5,
                                Color32::from_rgb(0x18, 0x18, 0x18),
                            );
                            ui.painter().circle_filled(badge_center, 10.5, p.accent);
                            icons::paint_centered(
                                ui.painter(),
                                badge_center,
                                12.0,
                                Icon::Camera,
                                Color32::WHITE,
                                1.6,
                            );
                            if av_resp.on_hover_text("Set profile photo").clicked() && !updating {
                                self.pick_profile_photo();
                            }

                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&account.name)
                                        .font(theme::semibold(17.0))
                                        .color(p.text),
                                )
                                .truncate(),
                            );
                            let detail =
                                match (account.phone.as_deref(), account.username.as_deref()) {
                                    (Some(ph), Some(u)) => format!("{ph} · @{u}"),
                                    (Some(ph), None) => ph.to_string(),
                                    (None, Some(u)) => format!("@{u}"),
                                    (None, None) => "Telegram account".to_string(),
                                };
                            ui.add(
                                egui::Label::new(RichText::new(detail).size(11.5).color(p.muted))
                                    .truncate(),
                            );
                        });
                        ui.add_space(4.0);
                    }

                    // Primary grouped dark settings card
                    let g1 = theme::nested_card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if self.snapshot.account.is_some() {
                            if settings_action_row(
                                ui,
                                p,
                                Icon::User,
                                Color32::from_rgb(0x2B, 0x95, 0xEC),
                                "Account",
                                "Number, Username, Photo",
                            ) {
                                self.sidebar_tab = SidebarTab::Profile;
                            }
                            ui.add_space(7.0);
                            widgets::divider(ui, p);
                            ui.add_space(7.0);
                        }

                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut dark = self.theme == ThemeMode::Dark;
                                let sw = widgets::toggle_switch(ui, p, &mut dark);
                                if sw.changed() {
                                    self.toggle_theme(&ctx, sw.rect.center());
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    settings_icon_chip_round(
                                        ui,
                                        Icon::Sun,
                                        Color32::from_rgb(0xF5, 0x9E, 0x0B),
                                    );
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Dark appearance")
                                                    .font(theme::semibold(13.0))
                                                    .color(p.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Toggle light / dark")
                                                    .size(11.0)
                                                    .color(p.muted),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                            });
                        });
                        ui.add_space(7.0);
                        widgets::divider(ui, p);
                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut open = self.inspector_open;
                                if widgets::toggle_switch(ui, p, &mut open).changed() {
                                    self.inspector_open = open;
                                    self.save_prefs();
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    settings_icon_chip_round(
                                        ui,
                                        Icon::Sliders,
                                        Color32::from_rgb(0x5E, 0x6A, 0xDF),
                                    );
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Upload settings drawer")
                                                    .font(theme::semibold(13.0))
                                                    .color(p.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Delivery & caption inspector")
                                                    .size(11.0)
                                                    .color(p.muted),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                            });
                        });
                        ui.add_space(7.0);
                        widgets::divider(ui, p);
                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut show = self.show_joined;
                                if widgets::toggle_switch(ui, p, &mut show).changed() {
                                    self.show_joined = show;
                                    self.save_prefs();
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    settings_icon_chip_round(
                                        ui,
                                        Icon::Chats,
                                        Color32::from_rgb(0x25, 0xA6, 0xD9),
                                    );
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Include joined chats")
                                                    .font(theme::semibold(13.0))
                                                    .color(p.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("Non-owner groups & channels")
                                                    .size(11.0)
                                                    .color(p.muted),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                            });
                        });
                        ui.add_space(7.0);
                        widgets::divider(ui, p);
                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            settings_icon_chip_round(
                                ui,
                                Icon::Folder,
                                Color32::from_rgb(0x36, 0xB5, 0xC2),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(
                                    RichText::new("Data and Storage")
                                        .font(theme::semibold(13.0))
                                        .color(p.text),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            self.snapshot.download_dir.display().to_string(),
                                        )
                                        .size(10.8)
                                        .color(p.muted),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(self.snapshot.download_dir.display().to_string());
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if widgets::secondary_button(
                                ui,
                                p,
                                "Change folder",
                                Some(Icon::Folder),
                                true,
                            )
                            .clicked()
                            {
                                self.pick_download_folder();
                            }
                            if widgets::ghost_button(ui, p, "Data folder").clicked() {
                                self.open_data_folder();
                            }
                        });
                    });
                    theme::paint_top_specular(ui.painter(), g1.response.rect, 12.0, p.highlight);

                    // Secondary grouped card: About + Sign out
                    let g2 = theme::nested_card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if settings_action_row(
                            ui,
                            p,
                            Icon::Info,
                            Color32::from_rgb(0x8B, 0x6C, 0xE8),
                            "About Amar Gram",
                            "Version & local storage details",
                        ) {
                            self.help_open = true;
                        }
                        ui.add_space(7.0);
                        widgets::divider(ui, p);
                        ui.add_space(7.0);
                        ui.horizontal(|ui| {
                            settings_icon_chip_round(ui, Icon::Logout, p.danger);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.label(
                                    RichText::new("Session")
                                        .font(theme::semibold(13.0))
                                        .color(p.text),
                                );
                                ui.label(
                                    RichText::new("Sign out of this account")
                                        .size(11.0)
                                        .color(p.muted),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::danger_button(ui, p, "Sign out", true).clicked() {
                                    self.confirm_logout = true;
                                }
                            });
                        });
                    });
                    theme::paint_top_specular(ui.painter(), g2.response.rect, 12.0, p.highlight);

                    ui.add_space(74.0);
                    return;
                }

                if let Some(account) = self.snapshot.account.clone() {
                    let id_card = theme::nested_card_frame(p)
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if widgets::ghost_button(ui, p, "Profile").clicked() {
                                        self.sidebar_tab = SidebarTab::Profile;
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        let (av_rect, _) = ui
                                            .allocate_exact_size(Vec2::splat(42.0), Sense::hover());
                                        self.paint_account_avatar(
                                            ui.painter(),
                                            p,
                                            av_rect.center(),
                                            42.0,
                                            &account.name,
                                        );
                                        ui.add_space(4.0);
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 1.0;
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&account.name)
                                                        .font(theme::semibold(14.5))
                                                        .color(p.text),
                                                )
                                                .truncate(),
                                            );
                                            let detail = match (
                                                account.phone.as_deref(),
                                                account.username.as_deref(),
                                            ) {
                                                (Some(ph), Some(u)) => format!("{ph} · @{u}"),
                                                (Some(ph), None) => ph.to_string(),
                                                (None, Some(u)) => format!("@{u}"),
                                                (None, None) => "Telegram account".to_string(),
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(detail).size(11.0).color(p.muted),
                                                )
                                                .truncate(),
                                            );
                                        });
                                    });
                                });
                            });
                        });
                    theme::paint_top_specular(
                        ui.painter(),
                        id_card.response.rect,
                        12.0,
                        p.highlight,
                    );
                }

                // Group 1: Appearance
                theme::nested_card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut dark = self.theme == ThemeMode::Dark;
                            let sw = widgets::toggle_switch(ui, p, &mut dark);
                            if sw.changed() {
                                self.toggle_theme(&ctx, sw.rect.center());
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                settings_icon_chip(
                                    ui,
                                    Icon::Sun,
                                    Color32::from_rgb(0xF5, 0x9E, 0x0B),
                                );
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Dark appearance")
                                                .font(theme::semibold(13.0))
                                                .color(p.text),
                                        )
                                        .truncate(),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Toggle light / dark")
                                                .size(11.0)
                                                .color(p.muted),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                        });
                    });
                });

                // Group 2: Workspace preferences & Storage
                theme::nested_card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut open = self.inspector_open;
                            if widgets::toggle_switch(ui, p, &mut open).changed() {
                                self.inspector_open = open;
                                self.save_prefs();
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                settings_icon_chip(
                                    ui,
                                    Icon::Sliders,
                                    Color32::from_rgb(0x5E, 0x6A, 0xDF),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("Upload settings drawer")
                                            .font(theme::semibold(12.5))
                                            .color(p.text),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                    ui.add_space(7.0);
                    widgets::divider(ui, p);
                    ui.add_space(7.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut show = self.show_joined;
                            if widgets::toggle_switch(ui, p, &mut show).changed() {
                                self.show_joined = show;
                                self.save_prefs();
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                settings_icon_chip(
                                    ui,
                                    Icon::Chats,
                                    Color32::from_rgb(0x1F, 0x9C, 0xD6),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("Include joined chats")
                                            .font(theme::semibold(12.5))
                                            .color(p.text),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                    ui.add_space(7.0);
                    widgets::divider(ui, p);
                    ui.add_space(7.0);
                    ui.horizontal(|ui| {
                        settings_icon_chip(ui, Icon::Folder, Color32::from_rgb(0x2B, 0x95, 0xEC));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                RichText::new("Download folder")
                                    .font(theme::semibold(12.5))
                                    .color(p.text),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.snapshot.download_dir.display().to_string())
                                        .size(10.5)
                                        .color(p.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(self.snapshot.download_dir.display().to_string());
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if widgets::secondary_button(
                            ui,
                            p,
                            "Change folder",
                            Some(Icon::Folder),
                            true,
                        )
                        .clicked()
                        {
                            self.pick_download_folder();
                        }
                        if widgets::ghost_button(ui, p, "Data folder").clicked() {
                            self.open_data_folder();
                        }
                    });
                });

                // Group 3: App info & Sign out
                theme::nested_card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        settings_icon_chip(ui, Icon::Info, Color32::from_rgb(0x6C, 0x73, 0x80));
                        if widgets::ghost_button(ui, p, "About Amar Gram").clicked() {
                            self.help_open = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::danger_button(ui, p, "Sign out", true).clicked() {
                                self.confirm_logout = true;
                            }
                        });
                    });
                });
                ui.add_space(74.0);
            });
    }

    fn sidebar_profile_view(&mut self, ui: &mut egui::Ui, p: &Palette, scroll_h: f32) {
        egui::ScrollArea::vertical()
            .id_salt("profile-sidebar-scroll")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                let Some(account) = self.snapshot.account.clone() else {
                    ui.add_space(36.0);
                    ui.vertical_centered(|ui| {
                        widgets::icon(ui, p, Icon::User, 34.0, p.faint);
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("No active account")
                                .font(theme::semibold(14.0))
                                .color(p.text),
                        );
                    });
                    ui.add_space(74.0);
                    return;
                };

                ui.add_space(4.0);
                ui.vertical_centered(|ui| {
                    let updating = self.snapshot.profile_updating;
                    let sense = if updating {
                        Sense::hover()
                    } else {
                        Sense::click()
                    };
                    let (av_rect, av_resp) = ui.allocate_exact_size(Vec2::splat(76.0), sense);
                    let av_hover = motion::transition_bool(
                        ui.ctx(),
                        av_resp.id.with("hover"),
                        av_resp.hovered() && !updating,
                        0.12,
                        Curve::EaseOutStrong,
                    );
                    if av_hover > 0.01 {
                        ui.painter().circle_stroke(
                            av_rect.center(),
                            38.5,
                            Stroke::new(2.0, motion::with_alpha(p.accent, 0.75 * av_hover)),
                        );
                    }
                    self.paint_account_avatar(
                        ui.painter(),
                        p,
                        av_rect.center(),
                        72.0,
                        &account.name,
                    );
                    if av_resp.on_hover_text("Set profile photo").clicked() && !updating {
                        self.pick_profile_photo();
                    }

                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&account.name)
                                .font(theme::semibold(17.5))
                                .color(p.text),
                        )
                        .truncate(),
                    );
                    let (status_text, status_color) = if updating {
                        ("updating profile…", p.accent)
                    } else if !self.snapshot.network_online {
                        ("offline", p.danger)
                    } else if self.snapshot.auto_paused {
                        ("reconnecting…", p.warning)
                    } else {
                        ("online", if p.dark { p.muted } else { p.accent })
                    };
                    ui.label(RichText::new(status_text).size(12.0).color(status_color));
                });

                // 3 minimalist action tiles: Set Photo | Settings | Sign out
                ui.horizontal(|ui| {
                    let avail = ui.available_width();
                    let spacing = 6.0;
                    let tile_w = ((avail - spacing * 2.0) / 3.0).max(60.0);
                    ui.spacing_mut().item_spacing.x = spacing;

                    if profile_action_tile(
                        ui,
                        p,
                        tile_w,
                        Icon::Camera,
                        "Set Photo",
                        !self.snapshot.profile_updating,
                        p.text,
                    ) {
                        self.pick_profile_photo();
                    }
                    if profile_action_tile(ui, p, tile_w, Icon::Settings, "Settings", true, p.text)
                    {
                        self.sidebar_tab = SidebarTab::Settings;
                    }
                    if profile_action_tile(ui, p, tile_w, Icon::Logout, "Sign out", true, p.danger)
                    {
                        self.confirm_logout = true;
                    }
                });

                // Clean grouped card: only Mobile & editable Username (no Session ID/API or Download folder)
                let info_card = theme::nested_card_frame(p)
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        profile_detail_row(
                            ui,
                            p,
                            account.phone.as_deref().unwrap_or("Hidden"),
                            "Mobile",
                        );
                        ui.add_space(7.0);
                        widgets::divider(ui, p);
                        ui.add_space(7.0);
                        let username_val = account
                            .username
                            .as_deref()
                            .map(|u| format!("@{u}"))
                            .unwrap_or_else(|| "Not set".to_string());
                        if self.editing_username {
                            ui.label(
                                RichText::new("Username")
                                    .font(theme::semibold(11.5))
                                    .color(p.muted),
                            );
                            ui.add_space(4.0);
                            let mut save_clicked = false;
                            let mut cancel_clicked = false;
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("@")
                                        .font(theme::semibold(13.0))
                                        .color(p.muted),
                                );
                                let edit_w = (ui.available_width() - 4.0).max(120.0);
                                let resp = ui.add_enabled(
                                    !self.snapshot.profile_updating,
                                    TextEdit::singleline(&mut self.username_draft)
                                        .id(Id::unique("profile-username-edit"))
                                        .desired_width(edit_w)
                                        .hint_text("username (5-32 chars)")
                                        .char_limit(32)
                                        .font(TextStyle::Body)
                                        .margin(Margin::symmetric(8, 6)),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    && !self.snapshot.profile_updating
                                {
                                    save_clicked = true;
                                }
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if widgets::primary_button(
                                    ui,
                                    p,
                                    if self.snapshot.profile_updating {
                                        "Saving…"
                                    } else {
                                        "Save"
                                    },
                                    Some(Icon::Check),
                                    !self.snapshot.profile_updating,
                                )
                                .clicked()
                                {
                                    save_clicked = true;
                                }
                                if widgets::ghost_button(ui, p, "Cancel").clicked()
                                    && !self.snapshot.profile_updating
                                {
                                    cancel_clicked = true;
                                }
                            });
                            if ui.input(|i| i.key_pressed(egui::Key::Escape))
                                && !self.snapshot.profile_updating
                            {
                                cancel_clicked = true;
                            }
                            if let Some(err) = self
                                .username_local_error
                                .as_deref()
                                .or(self.snapshot.profile_error.as_deref())
                            {
                                ui.add_space(4.0);
                                ui.label(RichText::new(err).size(11.0).color(p.danger));
                            }
                            if cancel_clicked {
                                self.editing_username = false;
                                self.username_local_error = None;
                                self.username_submit_pending = false;
                            } else if save_clicked {
                                match uploader_engine::normalize_and_validate_username(
                                    &self.username_draft,
                                ) {
                                    Ok(normalized) => {
                                        self.username_local_error = None;
                                        self.username_submit_pending = true;
                                        self.send(EngineCommand::UpdateUsername {
                                            username: normalized,
                                        });
                                        self.dirty.store(true, Ordering::Relaxed);
                                    }
                                    Err(msg) => {
                                        self.username_local_error = Some(msg.to_string());
                                    }
                                }
                            }
                        } else {
                            ui.horizontal(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if widgets::icon_button_sized(
                                        ui,
                                        p,
                                        Icon::Edit,
                                        "Edit username",
                                        26.0,
                                        p.accent,
                                    )
                                    .clicked()
                                    {
                                        self.editing_username = true;
                                        self.username_draft =
                                            account.username.clone().unwrap_or_default();
                                        self.username_local_error = None;
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        profile_detail_row(ui, p, &username_val, "Username");
                                    });
                                });
                            });
                            if let Some(err) = self.snapshot.profile_error.as_deref() {
                                ui.add_space(4.0);
                                ui.label(RichText::new(err).size(11.0).color(p.danger));
                            }
                        }
                    });
                theme::paint_top_specular(ui.painter(), info_card.response.rect, 12.0, p.highlight);
                ui.add_space(74.0);
            });
    }

    /// Floating bottom Liquid Glass dock (`Contacts · Messages · Settings · Profile`).
    fn sidebar_bottom_dock(&mut self, ctx: &egui::Context, p: &Palette, dock_rect: egui::Rect) {
        self.workspace_glass.tab_capsule = Some(dock_rect);
        let account_name = self
            .snapshot
            .account
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "Amar Gram".into());
        let unread_total: u32 = self
            .snapshot
            .chats
            .iter()
            .filter(|c| !c.archived && chat_matches(c, self.filter, self.show_joined, None, ""))
            .fold(0u32, |acc, c| acc.saturating_add(c.unread_count));

        egui::Area::new(Id::unique("sidebar-bottom-dock"))
            .order(Order::Middle)
            .fixed_pos(dock_rect.min)
            .show(ctx, |ui| {
                ui.set_min_size(dock_rect.size());
                ui.set_max_size(dock_rect.size());
                // Capture hover inside the whole floating dock capsule so list rows
                // scrolling beneath it never react to pointer moves inside dock margins.
                let _dock_blocker = ui.allocate_rect(dock_rect, Sense::hover());

                let dock_fill = if p.dark {
                    Color32::from_rgba_unmultiplied(0x18, 0x18, 0x18, 242)
                } else {
                    Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 236)
                };
                let painter = ui.painter();
                painter.rect_filled(dock_rect, CornerRadius::same(27), dock_fill);
                painter.rect_stroke(
                    dock_rect,
                    CornerRadius::same(27),
                    Stroke::new(1.0, p.stroke_strong),
                    StrokeKind::Inside,
                );
                theme::paint_top_specular(painter, dock_rect, 25.0, p.highlight);

                let inner = dock_rect.shrink(4.0);
                let tab_w = (inner.width() / SidebarTab::ALL.len() as f32).max(40.0);
                let selected_idx = SidebarTab::ALL
                    .iter()
                    .position(|t| *t == self.sidebar_tab)
                    .unwrap_or(1) as f32;
                let pill_pos = motion::spring(
                    ui.ctx(),
                    Id::unique("sidebar-dock-pill"),
                    selected_idx,
                    selected_idx,
                    motion::SpringConfig::SNAPPY,
                );
                let active_pill_rect = egui::Rect::from_min_max(
                    pos2(inner.left() + pill_pos * tab_w, inner.top()),
                    pos2(inner.left() + (pill_pos + 1.0) * tab_w, inner.bottom()),
                );
                self.workspace_glass.tab_active_pill = Some(active_pill_rect);
                ui.painter()
                    .rect_filled(active_pill_rect, CornerRadius::same(23), p.accent_soft);
                if p.dark {
                    ui.painter().rect_stroke(
                        active_pill_rect,
                        CornerRadius::same(23),
                        Stroke::new(1.0, motion::with_alpha(p.accent, 0.35)),
                        StrokeKind::Inside,
                    );
                }

                for (idx, tab) in SidebarTab::ALL.into_iter().enumerate() {
                    let item_rect = egui::Rect::from_min_max(
                        pos2(inner.left() + idx as f32 * tab_w, inner.top()),
                        pos2(inner.left() + (idx + 1) as f32 * tab_w, inner.bottom()),
                    );
                    let active = self.sidebar_tab == tab;

                    let resp = ui.interact(
                        item_rect,
                        Id::unique(("sidebar-tab-dock", idx)),
                        Sense::click(),
                    );
                    let sel_t = motion::transition_bool(
                        ui.ctx(),
                        resp.id.with("sel"),
                        active,
                        0.16,
                        Curve::EaseOutStrong,
                    );
                    let hover_t = motion::transition_bool(
                        ui.ctx(),
                        resp.id.with("hover"),
                        resp.hovered(),
                        0.12,
                        Curve::EaseOutStrong,
                    );

                    // Subtle hover tint on inactive tabs without interrupting the gliding active pill.
                    if hover_t > 0.02 && !active {
                        ui.painter().rect_filled(
                            item_rect,
                            CornerRadius::same(23),
                            motion::with_alpha(p.card_hover, hover_t * 0.85),
                        );
                    }

                    let rest_fg = if p.dark { p.muted } else { p.text };
                    let hover_fg = if p.dark { p.text } else { p.accent };
                    let fg = motion::lerp_color(
                        motion::lerp_color(rest_fg, hover_fg, hover_t * 0.75),
                        p.accent,
                        sel_t,
                    );
                    let icon_center =
                        pos2(item_rect.center().x, item_rect.top() + 15.5 - sel_t * 1.0);
                    if tab == SidebarTab::Profile {
                        let badge_r = 9.5;
                        let badge_fill = if p.dark { p.info } else { p.accent };
                        if sel_t > 0.04 {
                            ui.painter().circle_stroke(
                                icon_center,
                                badge_r + 1.8,
                                Stroke::new(1.3, motion::with_alpha(p.accent, 0.55 * sel_t)),
                            );
                        }
                        if let Some((_, handle)) = &self.avatar_texture {
                            widgets::paint_avatar_texture(
                                ui.painter(),
                                icon_center,
                                badge_r * 2.0,
                                handle.id(),
                                p.dark,
                            );
                        } else {
                            ui.painter().circle_filled(icon_center, badge_r, badge_fill);
                            let letters = widgets::initials(&account_name);
                            let init_galley = ui.painter().layout_no_wrap(
                                letters,
                                theme::semibold(8.2),
                                Color32::WHITE,
                            );
                            ui.painter().galley(
                                icon_center - init_galley.size() / 2.0,
                                init_galley,
                                Color32::WHITE,
                            );
                        }
                    } else {
                        icons::paint_centered_weighted(
                            ui.painter(),
                            icon_center,
                            17.0,
                            tab.icon(),
                            fg,
                            active || sel_t > 0.5,
                        );
                    }
                    if tab == SidebarTab::Messages && unread_total > 0 {
                        widgets::paint_unread_badge_cutout(
                            ui.painter(),
                            p,
                            pos2(icon_center.x + 13.5, icon_center.y - 7.5),
                            unread_total,
                            false,
                            14.0,
                            None,
                        );
                    }

                    let label_galley = ui.painter().layout_no_wrap(
                        tab.label().to_owned(),
                        theme::semibold(9.5),
                        fg,
                    );
                    ui.painter().galley(
                        pos2(
                            item_rect.center().x - label_galley.size().x / 2.0,
                            item_rect.bottom() - label_galley.size().y - 5.0,
                        ),
                        label_galley,
                        fg,
                    );

                    if resp.clicked() && self.sidebar_tab != tab {
                        self.sidebar_tab = tab;
                        ui.ctx().request_repaint();
                        if tab == SidebarTab::Contacts
                            && self.snapshot.contacts.is_empty()
                            && !self.snapshot.contacts_loading
                        {
                            self.send(EngineCommand::RefreshContacts);
                        }
                    }
                }
            });
    }

    fn center(&mut self, ui: &mut egui::Ui, p: &Palette, available_w: f32, show_inspector: bool) {
        let frame = workspace_frame(p, 18);
        let _ = egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let center_rect = ui.max_rect();
            let destination = self.selected_destination();

            // Header row: Full destination name + subtitle + quick inspector & theme controls.
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let title_text = match &destination {
                    Some(chat) => chat.title.clone(),
                    None => match self.workspace_tab {
                        WorkspaceTab::Upload => "Upload queue".to_string(),
                        WorkspaceTab::ChatFiles => "Chat files".to_string(),
                    },
                };
                let subtitle = match &destination {
                    Some(chat) => {
                        let topic = self
                            .snapshot
                            .selected_topic
                            .and_then(|id| self.snapshot.topics.iter().find(|topic| topic.id == id))
                            .map(|topic| format!(" · # {}", topic.title))
                            .unwrap_or_default();
                        format!("{}{}", chat.subtitle(), topic)
                    }
                    None => "Select a group, channel, or contact on the left to begin".to_string(),
                };
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 48.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if widgets::icon_button_toggle(
                                ui,
                                p,
                                Icon::Settings,
                                if show_inspector {
                                    "Hide upload settings"
                                } else {
                                    "Show upload settings"
                                },
                                show_inspector,
                            )
                            .clicked()
                            {
                                self.toggle_inspector_responsive(available_w, show_inspector);
                            }
                            let theme_icon = match self.theme {
                                ThemeMode::Dark => Icon::Sun,
                                ThemeMode::Light => Icon::Moon,
                            };
                            let theme_btn = widgets::icon_button(
                                ui,
                                p,
                                theme_icon,
                                if self.theme == ThemeMode::Dark {
                                    "Switch to light mode"
                                } else {
                                    "Switch to dark mode"
                                },
                            );
                            if theme_btn.clicked() {
                                self.toggle_theme(ui.ctx(), theme_btn.rect.center());
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                if widgets::icon_button_sized(
                                    ui,
                                    p,
                                    Icon::Sidebar,
                                    if self.sidebar_open {
                                        "Collapse chats  (Ctrl+B)"
                                    } else {
                                        "Expand chats  (Ctrl+B)"
                                    },
                                    30.0,
                                    p.muted,
                                )
                                .clicked()
                                {
                                    if self.sidebar_open {
                                        self.sidebar_open = false;
                                    } else {
                                        self.open_sidebar_responsive(available_w);
                                    }
                                    self.save_prefs();
                                }
                                ui.add_space(2.0);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(title_text)
                                                .font(theme::semibold(19.5))
                                                .color(p.text),
                                        )
                                        .truncate(),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(subtitle).size(12.0).color(p.muted),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                        });
                    },
                );
            });

            ui.add_space(10.0);

            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 36.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let seg_w = 236.0_f32.min(ui.available_width());
                    ui.allocate_ui_with_layout(
                        vec2(seg_w, 36.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            if let Some(tab) = widgets::segmented(
                                ui,
                                p,
                                "workspace-tab",
                                self.workspace_tab,
                                &[
                                    ("Upload", WorkspaceTab::Upload),
                                    ("Chat Files", WorkspaceTab::ChatFiles),
                                ],
                            ) && tab != self.workspace_tab
                            {
                                self.anim.workspace_tab_dir =
                                    if tab.index() >= self.workspace_tab.index() {
                                        1.0
                                    } else {
                                        -1.0
                                    };
                                self.workspace_tab = tab;
                                self.tab_switched_at = Instant::now();
                            }
                        },
                    );
                },
            );

            if self.workspace_tab != self.last_workspace_tab {
                self.anim.workspace_tab_dir =
                    if self.workspace_tab.index() >= self.last_workspace_tab.index() {
                        1.0
                    } else {
                        -1.0
                    };
                self.last_workspace_tab = self.workspace_tab;
                self.anim.last_workspace_tab = self.workspace_tab;
                motion::reset(ui.ctx(), Id::unique("workspace-tab-fade"));
            }

            let tab_enter = motion::transition_enter(
                ui.ctx(),
                Id::unique("workspace-tab-fade"),
                1.0,
                0.0,
                0.20,
                Curve::EaseOutStrong,
            );
            ui.add_space(10.0);
            let body_rect = ui.available_rect_before_wrap();
            let slide = vec2((1.0 - tab_enter) * 18.0 * self.anim.workspace_tab_dir, 0.0);
            let mut tab_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(body_rect.translate(slide))
                    .layout(Layout::top_down(Align::LEFT)),
            );
            tab_ui.set_clip_rect(body_rect.intersect(ui.clip_rect()));
            tab_ui.multiply_opacity(0.40 + 0.60 * tab_enter);

            self.network_banner(&mut tab_ui, p);

            match self.workspace_tab {
                WorkspaceTab::Upload => self.upload_tab(&mut tab_ui, p, destination.as_ref()),
                WorkspaceTab::ChatFiles => {
                    self.chat_files_tab(&mut tab_ui, p, destination.as_ref())
                }
            }

            let ctx = ui.ctx().clone();
            self.download_popup(&ctx, p, center_rect);
        });
    }

    fn upload_tab(&mut self, ui: &mut egui::Ui, p: &Palette, destination: Option<&ChatSummary>) {
        self.overview_card(ui, p, destination);
        ui.add_space(10.0);

        let queue_len = self.snapshot.queue.len();
        if queue_len == 0 {
            self.empty_state(ui, p);
            self.status_bar(ui, p, destination);
            return;
        }

        let available = (ui.available_height() - 32.0).max(120.0);
        let mut actions: Vec<(u64, RowAction)> = Vec::new();
        egui::ScrollArea::vertical()
            .id_salt("queue-list")
            .auto_shrink([false, false])
            .max_height(available)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                for (index, item) in self.snapshot.queue.iter().enumerate() {
                    if let Some(action) = queue_row(
                        ui,
                        p,
                        index,
                        item,
                        index > 0,
                        index + 1 < self.snapshot.queue.len(),
                    ) {
                        actions.push((item.id, action));
                    }
                }
            });

        for (item_id, action) in actions {
            match action {
                RowAction::Pause => self.send(EngineCommand::PauseItem { item_id }),
                RowAction::Resume => {
                    self.flush_pending_caption();
                    self.send(EngineCommand::ResumeItem { item_id });
                }
                RowAction::Retry => {
                    self.flush_pending_caption();
                    self.send(EngineCommand::RetryItem { item_id });
                }
                RowAction::Remove => self.send(EngineCommand::RemoveItem { item_id }),
                RowAction::Up => self.send(EngineCommand::MoveItem { item_id, delta: -1 }),
                RowAction::Down => self.send(EngineCommand::MoveItem { item_id, delta: 1 }),
                RowAction::Reveal => {
                    if let Some(item) = self.snapshot.queue.iter().find(|item| item.id == item_id)
                        && let Some(parent) = item.path.parent()
                    {
                        open_safe_directory(parent.to_path_buf());
                    }
                }
                RowAction::EditCaption => {
                    if let Some(item) = self.snapshot.queue.iter().find(|item| item.id == item_id) {
                        self.caption_item_draft = item.caption.clone();
                        self.editing_caption = Some(item_id);
                    }
                }
            }
        }

        self.status_bar(ui, p, destination);
    }

    fn chat_files_tab(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        destination: Option<&ChatSummary>,
    ) {
        let Some(chat) = destination.cloned() else {
            let height = (ui.available_height() - 48.0).clamp(220.0, 420.0);
            let card = Frame::new()
                .fill(p.card)
                .stroke(Stroke::new(1.0, p.stroke))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(24))
                .show(ui, |ui| {
                    ui.set_min_height(height);
                    ui.vertical_centered(|ui| {
                        ui.add_space((height - 140.0).max(10.0) / 2.0);
                        widgets::icon(ui, p, Icon::Folder, 38.0, p.faint);
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("Select a group or channel")
                                .font(theme::semibold(17.0))
                                .color(p.text),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Browse shared files, media, and documents to download them locally.")
                                .size(12.0)
                                .color(p.muted),
                        );
                    });
                });
            theme::paint_top_specular(ui.painter(), card.response.rect, 14.0, p.highlight);
            self.workspace_glass
                .workspace_cards
                .push(card.response.rect);
            return;
        };

        // Toolbar card: Search + Filters + Download directory
        let toolbar = theme::card_frame(p)
            .inner_margin(Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let saved_map = &self.snapshot.saved_files;
                        let downloadable_count = self
                            .snapshot
                            .chat_files
                            .iter()
                            .filter(|file| {
                                !saved_map.contains_key(&(file.chat_id, file.message_id))
                                    && !self.snapshot.downloads.iter().any(|d| {
                                        d.chat_id == file.chat_id
                                            && d.message_id == file.message_id
                                            && matches!(
                                                d.status,
                                                DownloadStatus::Queued
                                                    | DownloadStatus::Downloading
                                                    | DownloadStatus::Waiting
                                            )
                                    })
                            })
                            .count();
                        let dl_all_btn = widgets::primary_button(
                            ui,
                            p,
                            "Download all",
                            Some(Icon::Download),
                            downloadable_count > 0,
                        );
                        if dl_all_btn.clicked() {
                            self.note_download_requested(None);
                            self.send(EngineCommand::DownloadAllVisibleFiles);
                        }
                        if !self.snapshot.chat_files.is_empty() && downloadable_count == 0 {
                            dl_all_btn.on_disabled_hover_text(
                                "All visible files are already downloaded or queued",
                            );
                        }
                        if widgets::icon_button(ui, p, Icon::Refresh, "Refresh chat files")
                            .clicked()
                        {
                            self.send(EngineCommand::LoadChatFiles {
                                chat_id: chat.id,
                                topic_id: self.snapshot.selected_topic,
                                filter: self.file_filter,
                                query: self.file_search.clone(),
                                reset: true,
                            });
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let search_w = ui.available_width();
                            ui.allocate_ui_with_layout(
                                vec2(search_w, 36.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    let resp = widgets::search_input_id(
                                        ui,
                                        p,
                                        "chat_files_search",
                                        &mut self.file_search,
                                        "Search files in chat…",
                                    );
                                    if resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    {
                                        self.send(EngineCommand::LoadChatFiles {
                                            chat_id: chat.id,
                                            topic_id: self.snapshot.selected_topic,
                                            filter: self.file_filter,
                                            query: self.file_search.clone(),
                                            reset: true,
                                        });
                                    }
                                },
                            );
                        });
                    });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    for filter in [
                        ChatFileFilter::All,
                        ChatFileFilter::Documents,
                        ChatFileFilter::Media,
                        ChatFileFilter::Audio,
                    ] {
                        if widgets::chip(ui, p, filter.label(), self.file_filter == filter)
                            .clicked()
                        {
                            self.file_filter = filter;
                            self.send(EngineCommand::LoadChatFiles {
                                chat_id: chat.id,
                                topic_id: self.snapshot.selected_topic,
                                filter,
                                query: self.file_search.clone(),
                                reset: true,
                            });
                        }
                    }
                });
                ui.add_space(8.0);
                widgets::divider(ui, p);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Save to").size(11.0).color(p.faint));
                    ui.add(
                        egui::Label::new(
                            RichText::new(self.snapshot.download_dir.display().to_string())
                                .size(11.0)
                                .color(p.muted),
                        )
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::ghost_button(ui, p, "Change folder").clicked() {
                            self.pick_download_folder();
                        }
                        if widgets::icon_button(ui, p, Icon::Folder, "Open downloads folder")
                            .clicked()
                        {
                            self.open_download_folder();
                        }
                    });
                });
            });
        theme::paint_top_specular(ui.painter(), toolbar.response.rect, 12.0, p.highlight);
        self.workspace_glass
            .workspace_cards
            .push(toolbar.response.rect);
        ui.add_space(10.0);

        if let Some(error) = self.snapshot.chat_files_error.clone() {
            error_banner(ui, p, &error, false);
            ui.add_space(8.0);
        }

        if self.snapshot.chat_files_loading && self.snapshot.chat_files.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(24.0).color(p.accent));
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("Loading files from {}…", chat.title))
                        .size(12.5)
                        .color(p.muted),
                );
            });
            return;
        }

        if self.snapshot.chat_files.is_empty() {
            ui.add_space(36.0);
            ui.vertical_centered(|ui| {
                widgets::icon(ui, p, Icon::File, 34.0, p.faint);
                ui.add_space(8.0);
                ui.label(
                    RichText::new("No files found in this chat")
                        .font(theme::semibold(15.0))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Try changing the file filter or refreshing.")
                        .size(12.0)
                        .color(p.muted),
                );
            });
            return;
        }

        let available = (ui.available_height() - 28.0).max(120.0);
        let files = self.snapshot.chat_files.clone();
        let downloads = self.snapshot.downloads.clone();
        let saved_files = Arc::clone(&self.snapshot.saved_files);
        let mut download_msg_id = None;
        let mut pause_dl_id = None;
        let mut resume_dl_id = None;
        let mut load_more = false;
        let mut reveal_path: Option<PathBuf> = None;

        egui::ScrollArea::vertical()
            .id_salt("chat-files-list")
            .auto_shrink([false, false])
            .max_height(available)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                for file in &files {
                    let dl = downloads
                        .iter()
                        .rev()
                        .find(|d| d.chat_id == file.chat_id && d.message_id == file.message_id);
                    let saved_path = saved_files
                        .get(&(file.chat_id, file.message_id))
                        .map(PathBuf::as_path);
                    match remote_file_row(ui, p, file, dl, saved_path) {
                        RemoteFileAction::None => {}
                        RemoteFileAction::Download => download_msg_id = Some(file.message_id),
                        RemoteFileAction::Pause(id) => pause_dl_id = Some(id),
                        RemoteFileAction::Resume(id) => resume_dl_id = Some(id),
                        RemoteFileAction::Reveal(path) => reveal_path = Some(path),
                    }
                }
                if self.snapshot.chat_files_has_more {
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        if self.snapshot.chat_files_loading {
                            ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                        } else if widgets::secondary_button(ui, p, "Load older files", None, true)
                            .clicked()
                        {
                            load_more = true;
                        }
                    });
                    ui.add_space(8.0);
                }
            });

        if let Some(message_id) = download_msg_id {
            self.note_download_requested(None);
            self.send(EngineCommand::DownloadFile {
                chat_id: chat.id,
                message_id,
            });
        }
        if let Some(download_id) = pause_dl_id {
            self.send(EngineCommand::PauseDownload { download_id });
        }
        if let Some(download_id) = resume_dl_id {
            self.note_download_requested(Some(download_id));
            self.send(EngineCommand::ResumeDownload { download_id });
        }
        if let Some(path) = reveal_path
            && let Some(parent) = path.parent()
        {
            open_safe_directory(parent.to_path_buf());
        }
        if load_more {
            self.send(EngineCommand::LoadChatFiles {
                chat_id: chat.id,
                topic_id: self.snapshot.selected_topic,
                filter: self.file_filter,
                query: self.file_search.clone(),
                reset: false,
            });
        }
    }

    fn note_download_requested(&mut self, resume_id: Option<u64>) {
        self.download_popup
            .note_requested(resume_id, &self.snapshot.downloads, Instant::now());
    }

    fn download_popup(&mut self, ctx: &egui::Context, p: &Palette, center_rect: egui::Rect) {
        let now = Instant::now();
        let should_show = self.download_popup.is_open(now);
        let anim_id = Id::unique("download-popup-anim");
        let popup_t = motion::transition(
            ctx,
            anim_id,
            if should_show { 1.0 } else { 0.0 },
            0.0,
            0.26,
            Curve::EaseOutStrong,
        );
        if popup_t <= 0.005 {
            if !should_show && !self.download_popup.tracked_ids.is_empty() {
                self.download_popup.settle_closed();
                motion::reset(ctx, anim_id);
            }
            return;
        }

        let tracked_items: Vec<DownloadItem> = self
            .download_popup
            .tracked_ids
            .iter()
            .filter_map(|id| {
                self.snapshot
                    .downloads
                    .iter()
                    .find(|d| d.id == *id)
                    .cloned()
            })
            .collect();
        if tracked_items.is_empty() && self.download_popup.awaiting_since.is_none() {
            if !should_show {
                self.download_popup.settle_closed();
                motion::reset(ctx, anim_id);
            }
            return;
        }

        let total = tracked_items.len();
        let active_downloading = tracked_items
            .iter()
            .filter(|d| d.status.is_active())
            .count();
        let queued = tracked_items
            .iter()
            .filter(|d| d.status == DownloadStatus::Queued)
            .count();
        let waiting = tracked_items
            .iter()
            .filter(|d| d.status == DownloadStatus::Waiting)
            .count();
        let paused = tracked_items
            .iter()
            .filter(|d| d.status == DownloadStatus::Paused)
            .count();
        let failed = tracked_items
            .iter()
            .filter(|d| d.status == DownloadStatus::Failed)
            .count();
        let completed = tracked_items
            .iter()
            .filter(|d| d.status == DownloadStatus::Completed)
            .count();
        let all_complete = total > 0 && completed == total;

        let downloaded_bytes: u64 = tracked_items
            .iter()
            .map(|d| {
                if d.status == DownloadStatus::Completed {
                    d.size.max(d.downloaded)
                } else {
                    d.downloaded.min(d.size.max(d.downloaded))
                }
            })
            .sum();
        let total_bytes: u64 = tracked_items
            .iter()
            .map(|d| {
                if d.status == DownloadStatus::Completed {
                    d.size.max(d.downloaded)
                } else {
                    d.size
                }
            })
            .sum();
        let speed: f64 = tracked_items
            .iter()
            .filter(|d| d.status.is_active())
            .map(|d| d.speed_bps)
            .sum();
        let progress = if all_complete {
            1.0
        } else if total_bytes > 0 {
            (downloaded_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let percent_label = format_percent_label(downloaded_bytes, total_bytes, all_complete);

        let any_active = active_downloading + queued > 0;
        let dot_color = if any_active {
            p.accent
        } else if waiting > 0 || paused > 0 {
            p.warning
        } else if failed > 0 {
            p.danger
        } else if all_complete {
            p.success
        } else {
            p.accent
        };
        let headline = if active_downloading > 0 {
            if queued > 0 {
                format!("Downloading {active_downloading} (+{queued})")
            } else {
                format!("Downloading {active_downloading}")
            }
        } else if queued > 0 {
            format!("{queued} queued")
        } else if waiting > 0 && !self.snapshot.network_online {
            "Offline · waiting".to_string()
        } else if waiting > 0 {
            format!("Reconnecting {waiting}…")
        } else if paused > 0 {
            format!("Paused ({paused})")
        } else if failed > 0 {
            format!("{failed} failed")
        } else if all_complete {
            format!("{completed} downloaded")
        } else {
            "Preparing…".to_string()
        };

        let target_w = 258.0_f32.min((center_rect.width() - 28.0).max(204.0));
        let scale_factor = 0.94 + 0.06 * popup_t;
        let popup_w = target_w * scale_factor;
        let y_shift = (1.0 - popup_t) * 16.0;
        let bottom_clearance = if self.workspace_tab == WorkspaceTab::Upload {
            54.0
        } else {
            16.0
        };
        let anchor_pos = pos2(
            center_rect.right() - 16.0,
            center_rect.bottom() - bottom_clearance + y_shift,
        );

        let mut toggle_expand = false;
        let mut open_folder = false;
        let mut close_popup = false;
        let mut dl_action = None;

        egui::Area::new(Id::unique("download-progress-popup"))
            .order(Order::Foreground)
            .pivot(Align2::RIGHT_BOTTOM)
            .fixed_pos(anchor_pos)
            .interactable(should_show)
            .show(ctx, |ui| {
                ui.multiply_opacity(popup_t);
                let frame_resp = theme::modal_frame(p)
                    .corner_radius(CornerRadius::same(13))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(popup_w);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.spacing_mut().interact_size.y = 18.0;

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                            ui.painter()
                                .circle_filled(dot_rect.center(), 3.0, dot_color);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(headline)
                                        .font(theme::semibold(11.5))
                                        .color(p.text),
                                )
                                .truncate(),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 1.0;
                                if widgets::icon_button_sized(
                                    ui,
                                    p,
                                    Icon::X,
                                    "Hide progress popup",
                                    20.0,
                                    p.muted,
                                )
                                .clicked()
                                {
                                    close_popup = true;
                                }
                                if widgets::icon_button_sized(
                                    ui,
                                    p,
                                    Icon::Folder,
                                    "Open downloads folder",
                                    20.0,
                                    p.muted,
                                )
                                .clicked()
                                {
                                    open_folder = true;
                                }
                                let expand_icon = if self.download_popup.expanded {
                                    Icon::ChevronDown
                                } else {
                                    Icon::ChevronUp
                                };
                                let expand_tip = if self.download_popup.expanded {
                                    "Collapse list"
                                } else {
                                    "Show files"
                                };
                                if widgets::icon_button_sized(
                                    ui,
                                    p,
                                    expand_icon,
                                    expand_tip,
                                    20.0,
                                    p.muted,
                                )
                                .clicked()
                                {
                                    toggle_expand = true;
                                }
                                ui.label(
                                    RichText::new(percent_label)
                                        .font(theme::tabular(12.0))
                                        .color(if all_complete { p.success } else { p.text }),
                                );
                            });
                        });

                        ui.add_space(4.0);
                        widgets::progress_smooth(
                            ui,
                            p,
                            Id::unique("download-popup-overview-prog"),
                            progress,
                            if all_complete { p.success } else { p.accent },
                            3.5,
                            any_active,
                        );
                        ui.add_space(4.0);

                        let mut meta = format!(
                            "{completed}/{total} saved · {} / {}",
                            format_bytes(downloaded_bytes),
                            format_bytes(total_bytes),
                        );
                        if speed > 1.0 {
                            meta.push_str(&format!(" · {}", format_speed(speed)));
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(meta).font(theme::tabular(9.8)).color(p.muted),
                            )
                            .truncate(),
                        );

                        let list_t = motion::transition_bool(
                            ui.ctx(),
                            Id::unique("download-popup-expand"),
                            self.download_popup.expanded,
                            0.18,
                            Curve::EaseOutStrong,
                        );
                        if list_t > 0.02 && !tracked_items.is_empty() {
                            ui.add_space(5.0 * list_t);
                            widgets::divider(ui, p);
                            ui.add_space(4.0 * list_t);
                            let max_h = 74.0 * list_t;
                            if tracked_items.len() <= 2 && list_t >= 0.99 {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    for item in &tracked_items {
                                        if let Some(act) = download_popup_row(ui, p, item) {
                                            dl_action =
                                                Some((item.id, item.dest_path.clone(), act));
                                        }
                                    }
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("download-popup-list")
                                    .auto_shrink([false, true])
                                    .min_scrolled_height(max_h)
                                    .max_height(max_h)
                                    .show(ui, |ui| {
                                        ui.multiply_opacity(list_t);
                                        ui.spacing_mut().item_spacing.y = 3.0;
                                        for item in &tracked_items {
                                            if let Some(act) = download_popup_row(ui, p, item) {
                                                dl_action =
                                                    Some((item.id, item.dest_path.clone(), act));
                                            }
                                        }
                                    });
                            }
                        }
                    });
                theme::paint_top_specular(
                    ui.painter(),
                    frame_resp.response.rect,
                    13.0,
                    p.highlight,
                );
            });

        if toggle_expand {
            self.download_popup.expanded = !self.download_popup.expanded;
        }
        if open_folder {
            self.open_download_folder();
        }
        if close_popup {
            self.download_popup.dismiss_now(now);
            ctx.request_repaint();
        }
        if let Some((download_id, path, act)) = dl_action {
            match act {
                DownloadRowAction::Pause => self.send(EngineCommand::PauseDownload { download_id }),
                DownloadRowAction::Resume => {
                    self.note_download_requested(Some(download_id));
                    self.send(EngineCommand::ResumeDownload { download_id });
                }
                DownloadRowAction::Remove => {
                    self.download_popup
                        .tracked_ids
                        .retain(|id| *id != download_id);
                    self.send(EngineCommand::RemoveDownload { download_id });
                }
                DownloadRowAction::Reveal => {
                    if let Some(parent) = path.parent() {
                        open_safe_directory(parent.to_path_buf());
                    }
                }
            }
        }
    }

    fn network_banner(&self, ui: &mut egui::Ui, p: &Palette) {
        if self.snapshot.network_online && !self.snapshot.auto_paused {
            return;
        }
        let color = if self.snapshot.network_online {
            p.accent
        } else {
            p.warning
        };
        let title = if self.snapshot.network_online {
            "Reconnecting uploads…"
        } else if self.snapshot.auto_paused {
            "Internet connection lost"
        } else {
            "You are offline"
        };
        let body = if self.snapshot.network_online {
            "The queue is resuming from the interrupted file."
        } else if self.snapshot.auto_paused {
            "Current transfer is preserved and retries automatically when connectivity returns."
        } else {
            "Chats and transfers require an internet connection. Your queue is saved locally."
        };
        Frame::new()
            .fill(color.gamma_multiply(0.08))
            .stroke(Stroke::new(1.0, color.gamma_multiply(0.32)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(13, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center(), 14.0, color.gamma_multiply(0.15));
                    icons::paint(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
                        Icon::Alert,
                        color,
                        1.7,
                    );
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(title)
                                .font(theme::semibold(12.5))
                                .color(color),
                        );
                        ui.label(RichText::new(body).size(11.0).color(p.muted));
                    });
                    if !self.snapshot.network_online {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            widgets::badge(
                                ui,
                                p,
                                "AUTO-RESUME ON",
                                p.warning,
                                p.warning.gamma_multiply(0.14),
                            );
                        });
                    }
                });
            });
        ui.add_space(10.0);
    }

    fn overview_card(&mut self, ui: &mut egui::Ui, p: &Palette, destination: Option<&ChatSummary>) {
        let snapshot = self.snapshot.clone();
        let total = snapshot.queue.len();
        let completed = snapshot.completed_count();
        let paused = snapshot.paused_count();
        let failed = snapshot.failed_count();
        let active = snapshot.active_count();
        let pending = snapshot
            .queue
            .iter()
            .filter(|item| item.status == ItemStatus::Pending)
            .count();
        let rate_limited = snapshot
            .queue
            .iter()
            .filter(|item| item.status == ItemStatus::RateLimited)
            .count();
        let has_work = pending + paused + failed + active + rate_limited > 0;
        let percent_label = format_percent_label(
            snapshot.uploaded_bytes,
            snapshot.total_bytes,
            total > 0 && completed == total,
        );
        let status_color = if active > 0 {
            p.accent
        } else if paused > 0 {
            p.warning
        } else if failed > 0 {
            p.danger
        } else if total > 0 && completed == total {
            p.success
        } else {
            p.muted
        };
        let headline = if snapshot.network_online && snapshot.auto_paused {
            "Reconnecting uploads…".to_string()
        } else if !snapshot.network_online && snapshot.auto_paused {
            "Offline · uploads held for auto-resume".to_string()
        } else if !snapshot.network_online {
            "Offline · waiting for connectivity".to_string()
        } else if snapshot.queue_running && active > 0 {
            format!("Uploading {}", files_word(active))
        } else if snapshot.queue_running && pending > 0 {
            "Preparing the next file…".to_string()
        } else if paused > 0 {
            format!("Paused · {} waiting", files_word(paused))
        } else if total > 0 && completed == total {
            "All files delivered".to_string()
        } else if failed > 0 {
            format!("{} need attention", files_word(failed))
        } else if total > 0 {
            "Ready to upload".to_string()
        } else {
            "Queue is empty".to_string()
        };

        let card_resp = theme::card_frame(p)
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, status_color);
                    ui.label(
                        RichText::new(headline)
                            .font(theme::semibold(14.0))
                            .color(p.text),
                    );
                    if snapshot.aggregate_speed > 1.0 {
                        ui.label(
                            RichText::new(format!("· {}", format_speed(snapshot.aggregate_speed)))
                                .font(theme::tabular(11.5))
                                .color(p.muted),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(percent_label)
                                .font(theme::tabular(17.0))
                                .color(if total == 0 { p.faint } else { p.text }),
                        );
                    });
                });
                ui.add_space(8.0);
                widgets::progress_smooth(
                    ui,
                    p,
                    Id::unique("overview-progress"),
                    snapshot.overall_progress(),
                    if total > 0 && completed == total {
                        p.success
                    } else {
                        p.accent
                    },
                    6.0,
                    snapshot.queue_running && active > 0,
                );
                ui.add_space(7.0);
                if total > 0 {
                    let detail = format!(
                        "{} of {} delivered · {} / {} · {} remaining",
                        completed,
                        files_word(total),
                        format_bytes(snapshot.uploaded_bytes),
                        format_bytes(snapshot.total_bytes),
                        snapshot.queued_count()
                    );
                    ui.label(RichText::new(detail).size(11.0).color(p.muted));
                    ui.add_space(5.0);
                }
                let action_caption = if total == 0 {
                    "No files queued yet"
                } else {
                    "Serial queue"
                };
                widgets::row_label_actions(
                    ui,
                    RichText::new(action_caption).size(11.0).color(p.faint),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if snapshot.queue_running {
                            if widgets::secondary_button(
                                ui,
                                p,
                                "Pause all",
                                Some(Icon::Pause),
                                true,
                            )
                            .clicked()
                            {
                                self.send(EngineCommand::PauseAll);
                            }
                        } else {
                            let offline = !snapshot.network_online;
                            let label = if offline {
                                "Waiting"
                            } else if paused > 0 {
                                "Resume upload"
                            } else {
                                "Start upload"
                            };
                            let icon = if offline { Icon::Alert } else { Icon::Play };
                            let enabled = has_work && destination.is_some() && !offline;
                            let response =
                                widgets::primary_button(ui, p, label, Some(icon), enabled);
                            if response.clicked() {
                                self.flush_pending_caption();
                                self.send(EngineCommand::StartQueue);
                            }
                            if offline {
                                response.on_disabled_hover_text(
                                    "Uploads start automatically when connectivity returns",
                                );
                            } else if destination.is_none() && has_work {
                                response.on_disabled_hover_text(
                                    "Select a destination chat on the left first",
                                );
                            }
                        }
                        if widgets::secondary_button(ui, p, "Add files", Some(Icon::Plus), true)
                            .clicked()
                        {
                            self.pick_files(false);
                        }
                        if widgets::secondary_button(ui, p, "Add folder", Some(Icon::Folder), true)
                            .clicked()
                        {
                            self.pick_files(true);
                        }
                        if total > 0 && widgets::ghost_button(ui, p, "Clear queue").clicked() {
                            self.confirm_clear = true;
                        }
                        if completed > 0 && widgets::ghost_button(ui, p, "Clear sent").clicked() {
                            self.send(EngineCommand::ClearCompleted);
                        }
                    },
                );
            });
        theme::paint_top_specular(ui.painter(), card_resp.response.rect, 12.0, p.highlight);
        self.workspace_glass
            .workspace_cards
            .push(card_resp.response.rect);
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let height = (ui.available_height() - 98.0).clamp(180.0, 420.0);
        let frame_resp = Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0, p.stroke))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_min_height(height);
                ui.vertical_centered(|ui| {
                    ui.add_space((height - 196.0).max(6.0) / 2.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(16), p.accent_soft);
                    ui.painter().rect_stroke(
                        rect,
                        CornerRadius::same(16),
                        Stroke::new(1.0, motion::with_alpha(p.accent, 0.35)),
                        StrokeKind::Inside,
                    );
                    icons::paint(
                        ui.painter(),
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(28.0)),
                        Icon::Upload,
                        p.accent,
                        1.8,
                    );
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("Drop files here, or choose a folder")
                            .font(theme::semibold(18.0))
                            .color(p.text),
                    );
                    ui.add_space(5.0);
                    ui.label(
                        RichText::new(
                            "Folders scan recursively and upload serially in natural numeric order.",
                        )
                        .size(12.0)
                        .color(p.muted),
                    );
                    ui.add_space(16.0);
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 34.0),
                        Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                if widgets::primary_button(
                                    ui,
                                    p,
                                    "Add files",
                                    Some(Icon::Plus),
                                    true,
                                )
                                .clicked()
                                {
                                    self.pick_files(false);
                                }
                                if widgets::secondary_button(
                                    ui,
                                    p,
                                    "Add a folder",
                                    Some(Icon::Folder),
                                    true,
                                )
                                .clicked()
                                {
                                    self.pick_files(true);
                                }
                            });
                        },
                    );
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("PDF · ZIP · MP4 · Any format up to 4 GB")
                            .size(10.5)
                            .color(p.faint),
                    );
                });
            });
        theme::paint_top_specular(ui.painter(), frame_resp.response.rect, 14.0, p.highlight);
        self.workspace_glass
            .workspace_cards
            .push(frame_resp.response.rect);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, p: &Palette, destination: Option<&ChatSummary>) {
        ui.add_space(6.0);
        let text = match destination {
            Some(chat) => format!("Destination · {}", chat.title),
            None => "No destination selected".to_string(),
        };
        let text_color = if destination.is_some() {
            p.muted
        } else {
            p.warning
        };
        let pill_fill = if p.dark {
            Color32::from_rgba_unmultiplied(0x18, 0x18, 0x18, 238)
        } else {
            Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 232)
        };
        let pill_resp = Frame::new()
            .fill(pill_fill)
            .stroke(Stroke::new(1.0, p.stroke))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::symmetric(14, 7))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} mode", self.snapshot.settings.mode.label()))
                                .size(11.0)
                                .color(p.muted),
                        );
                        ui.label(RichText::new("·").size(11.0).color(p.muted));
                        if self.snapshot.network_online {
                            ui.label(
                                RichText::new("Serial · 1 file at a time")
                                    .size(11.0)
                                    .color(p.muted),
                            );
                        } else {
                            ui.label(
                                RichText::new("Offline · auto-resume armed")
                                    .size(11.0)
                                    .color(p.warning),
                            );
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                            icons::paint(ui.painter(), rect, Icon::Send, p.muted, 1.4);
                            ui.add(
                                egui::Label::new(RichText::new(text).size(11.5).color(text_color))
                                    .truncate(),
                            );
                        });
                    });
                });
            });
        self.workspace_glass.status_pill = Some(pill_resp.response.rect);
    }

    fn inspector(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ctx = ui.ctx().clone();
        let drawer_t = motion::transition_bool(
            &ctx,
            Id::unique("inspector-drawer-anim"),
            self.inspector_open,
            0.22,
            Curve::Drawer,
        );
        if drawer_t <= 0.01 {
            return;
        }
        let target_w = INSPECTOR_WIDTH * drawer_t;
        let outer_frame = Frame::new()
            .fill(Color32::TRANSPARENT)
            .inner_margin(Margin {
                left: 4,
                right: 10,
                top: 10,
                bottom: 10,
            });
        let _ = egui::Panel::right("inspector")
            .exact_size(target_w)
            .resizable(false)
            .show_separator_line(false)
            .frame(outer_frame)
            .show(ui, |ui| {
                ui.multiply_opacity(drawer_t.clamp(0.0, 1.0));
                if target_w < 120.0 {
                    return;
                }
                let card_rect = ui.max_rect();
                if drawer_t > 0.7 {
                    self.workspace_glass.inspector_panel = Some(card_rect);
                }
                let glass_fill = if p.dark {
                    Color32::from_rgba_unmultiplied(0x18, 0x18, 0x18, 240)
                } else {
                    Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 232)
                };
                ui.painter()
                    .rect_filled(card_rect, CornerRadius::same(18), glass_fill);
                ui.painter().rect_stroke(
                    card_rect,
                    CornerRadius::same(18),
                    Stroke::new(1.0, p.stroke_strong),
                    StrokeKind::Inside,
                );
                theme::paint_top_specular(ui.painter(), card_rect, 18.0, p.highlight);

                let inner_rect = card_rect.shrink2(vec2(14.0, 12.0));
                let mut inner_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner_rect)
                        .layout(Layout::top_down(Align::LEFT)),
                );
                let inspector_selected = self.selected_destination();
                egui::ScrollArea::vertical()
                    .id_salt("inspector-scroll")
                    .auto_shrink([false, false])
                    .show(&mut inner_ui, |ui| {
                        ui.set_min_width(inner_rect.width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Upload settings")
                                    .font(theme::semibold(15.5))
                                    .color(p.text),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::icon_button(ui, p, Icon::X, "Hide settings").clicked() {
                                    self.inspector_open = false;
                                    self.save_prefs();
                                }
                            });
                        });
                        ui.add_space(6.0);

                        let selected = inspector_selected;
                        let dest_card = theme::nested_card_frame(p)
                            .inner_margin(Margin::same(9))
                            .show(ui, |ui| {
 ui.set_min_width(ui.available_width());
 match &selected {
                                Some(chat) => {
                                    ui.horizontal_top(|ui| {
                                        widgets::avatar(ui, p, &chat.title, 36.0);
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&chat.title)
                                                        .font(theme::semibold(13.0))
                                                        .color(p.text),
                                                )
                                                .wrap(),
                                            );
                                            ui.label(
                                                RichText::new(chat.subtitle())
                                                    .size(10.5)
                                                    .color(p.muted),
                                            );
                                        });
                                    });
                                    if chat.forum || chat.created_by_me {
                                        ui.add_space(7.0);
                                        ui.horizontal(|ui| {
                                            if chat.created_by_me {
                                                widgets::badge(
                                                    ui,
                                                    p,
                                                    "CREATED",
                                                    p.accent,
                                                    p.accent_soft,
                                                );
                                            }
                                            if chat.forum {
                                                widgets::badge(
                                                    ui,
                                                    p,
                                                    "FORUM",
                                                    p.accent,
                                                    p.accent.gamma_multiply(0.14),
                                                );
                                            }
                                        });
                                    }
                                }
                                None => {
                                    ui.horizontal(|ui| {
                                        widgets::icon(ui, p, Icon::Send, 24.0, p.faint);
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 1.0;
                                            ui.label(
                                                RichText::new("No destination")
                                                    .font(theme::semibold(12.5))
                                                    .color(p.text),
                                            );
                                            ui.label(
                                                RichText::new("Pick a group or channel first")
                                                    .size(10.5)
                                                    .color(p.muted),
                                            );
                                        });
                                    });
                                }
    }
    });
                        theme::paint_top_specular(
                            ui.painter(),
                            dest_card.response.rect,
                            12.0,
                            p.highlight,
                        );

                        if let Some(chat) = &selected
                            && chat.forum
                        {
                            ui.add_space(12.0);
                            widgets::section_label(ui, p, "Forum topic");
                            ui.add_space(4.0);
                            if self.snapshot.topics_loading {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                                    ui.label(
                                        RichText::new("Loading topics…")
                                            .size(11.0)
                                            .color(p.muted),
                                    );
                                });
                            } else {
                                let topics = self.snapshot.topics.clone();
                                let selected_topic = self.snapshot.selected_topic;
                                let mut clicked = None;
                                egui::ScrollArea::vertical()
                                    .id_salt("topic-list")
                                    .max_height(160.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        for topic in &topics {
                                            if topic_row(
                                                ui,
                                                p,
                                                topic,
                                                selected_topic == Some(topic.id),
                                            ) {
                                                clicked = Some(topic.id);
                                            }
                                        }
                                    });
                                if let Some(topic_id) = clicked {
                                    self.send(EngineCommand::SelectTopic {
                                        topic_id: Some(topic_id),
                                    });
                                }
                            }
                        }

                        ui.add_space(7.0);
                        widgets::section_label(ui, p, "Delivery mode");
                        ui.add_space(5.0);
                        let current_mode = self.snapshot.settings.mode;
                        if let Some(mode) = widgets::segmented(
                            ui,
                            p,
                            "upload-mode",
                            current_mode,
                            &[
                                ("Document", UploadMode::Document),
                                ("Auto", UploadMode::Auto),
                            ],
                        ) && mode != current_mode
                        {
                            self.send(EngineCommand::SetMode {
                                item_id: None,
                                mode,
                            });
                        }
                        ui.add_space(5.0);
                        ui.label(
                            RichText::new(match current_mode {
                                UploadMode::Document => {
                                    "Default for everything: all files upload uncompressed with original names & metadata."
                                }
                                UploadMode::Auto => {
                                    "Customize how Telegram treats each media type below. Non-media files always upload as documents."
                                }
                            })
                            .size(10.5)
                            .color(p.muted),
                        );

                        if current_mode == UploadMode::Auto {
                            ui.add_space(8.0);
                            let auto_card = theme::nested_card_frame(p)
                                .inner_margin(Margin::symmetric(12, 10))
                                .show(ui, |ui| {
                                    widgets::section_label(ui, p, "Telegram Auto Formats");
                                    ui.add_space(6.0);

                                    // Image format
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Images")
                                                .font(theme::semibold(11.5))
                                                .color(p.text),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let mut img_fmt = self.snapshot.settings.image_format;
                                            egui::ComboBox::from_id_salt("auto-image-fmt")
                                                .selected_text(img_fmt.label())
                                                .width(156.0)
                                                .show_ui(ui, |ui| {
                                                    for fmt in [
                                                        ImageFormat::Photo,
                                                        ImageFormat::Document,
                                                    ] {
                                                        ui.selectable_value(
                                                            &mut img_fmt,
                                                            fmt,
                                                            fmt.label(),
                                                        );
                                                    }
                                                });
                                            if img_fmt != self.snapshot.settings.image_format {
                                                self.send(EngineCommand::SetImageFormat {
                                                    format: img_fmt,
                                                });
                                            }
                                        });
                                    });

                                    ui.add_space(6.0);
                                    widgets::divider(ui, p);
                                    ui.add_space(6.0);

                                    // Video format
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Videos")
                                                .font(theme::semibold(11.5))
                                                .color(p.text),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let mut vid_fmt = self.snapshot.settings.video_format;
                                            egui::ComboBox::from_id_salt("auto-video-fmt")
                                                .selected_text(vid_fmt.label())
                                                .width(156.0)
                                                .show_ui(ui, |ui| {
                                                    for fmt in [
                                                        VideoFormat::Video,
                                                        VideoFormat::RoundNote,
                                                        VideoFormat::Document,
                                                    ] {
                                                        ui.selectable_value(
                                                            &mut vid_fmt,
                                                            fmt,
                                                            fmt.label(),
                                                        );
                                                    }
                                                });
                                            if vid_fmt != self.snapshot.settings.video_format {
                                                self.send(EngineCommand::SetVideoFormat {
                                                    format: vid_fmt,
                                                });
                                            }
                                        });
                                    });

                                    ui.add_space(6.0);
                                    widgets::divider(ui, p);
                                    ui.add_space(6.0);

                                    // Audio format
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Audio")
                                                .font(theme::semibold(11.5))
                                                .color(p.text),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let mut aud_fmt = self.snapshot.settings.audio_format;
                                            egui::ComboBox::from_id_salt("auto-audio-fmt")
                                                .selected_text(aud_fmt.label())
                                                .width(156.0)
                                                .show_ui(ui, |ui| {
                                                    for fmt in [
                                                        AudioFormat::Audio,
                                                        AudioFormat::VoiceNote,
                                                        AudioFormat::Document,
                                                    ] {
                                                        ui.selectable_value(
                                                            &mut aud_fmt,
                                                            fmt,
                                                            fmt.label(),
                                                        );
                                                    }
                                                });
                                            if aud_fmt != self.snapshot.settings.audio_format {
                                                self.send(EngineCommand::SetAudioFormat {
                                                    format: aud_fmt,
                                                });
                                            }
                                        });
                                    });

                                    ui.add_space(6.0);
                                    widgets::divider(ui, p);
                                    ui.add_space(5.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Archives & docs")
                                                .size(11.0)
                                                .color(p.muted),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new("Always Document")
                                                    .font(theme::semibold(10.5))
                                                    .color(p.faint),
                                            );
                                        });
                                    });
                                });
                            theme::paint_top_specular(
                                ui.painter(),
                                auto_card.response.rect,
                                12.0,
                                p.highlight,
                            );
                        }

                        ui.add_space(7.0);
                        widgets::section_label(ui, p, "Transfer preferences");
                        ui.add_space(3.0);
                        let prefs_card = theme::nested_card_frame(p)
                            .inner_margin(Margin::symmetric(11, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Upload order")
                                            .font(theme::semibold(12.0))
                                            .color(p.text),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        widgets::badge(
                                            ui,
                                            p,
                                            "SERIAL",
                                            p.accent,
                                            p.accent.gamma_multiply(0.14),
                                        );
                                    });
                                });
                                ui.label(
                                    RichText::new("Strict natural numeric order (1, 2, 10).")
                                        .size(10.5)
                                        .color(p.faint),
                                );

                                ui.add_space(5.0);
                                widgets::divider(ui, p);
                                ui.add_space(5.0);

                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.label(
                                            RichText::new("Silent delivery")
                                                .font(theme::semibold(12.0))
                                                .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new("No notification sound")
                                                .size(10.5)
                                                .color(p.faint),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let mut silent = self.snapshot.settings.silent;
                                        if widgets::toggle_switch(ui, p, &mut silent).changed() {
                                            self.send(EngineCommand::SetSilent { silent });
                                        }
                                    });
                                });

                                ui.add_space(5.0);
                                widgets::divider(ui, p);
                                ui.add_space(5.0);

                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Caption format")
                                            .font(theme::semibold(12.0))
                                            .color(p.text),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let mut parse_mode = self.snapshot.settings.parse_mode;
                                        egui::ComboBox::from_id_salt("parse-mode")
                                            .selected_text(parse_mode.label())
                                            .width(96.0)
                                            .show_ui(ui, |ui| {
                                                for mode in [
                                                    ParseMode::Plain,
                                                    ParseMode::Html,
                                                    ParseMode::Markdown,
                                                ] {
                                                    ui.selectable_value(
                                                        &mut parse_mode,
                                                        mode,
                                                        mode.label(),
                                                    );
                                                }
                                            });
                                        if parse_mode != self.snapshot.settings.parse_mode {
                                            self.send(EngineCommand::SetParseMode { parse_mode });
                                        }
                                    });
                                });
                            });
                        theme::paint_top_specular(
                            ui.painter(),
                            prefs_card.response.rect,
                            12.0,
                            p.highlight,
                        );

                        ui.add_space(7.0);
                        widgets::section_label(ui, p, "Default caption");
                        ui.add_space(3.0);
                        let caption_response =
                            widgets::caption_field(ui, &mut self.caption_draft, 50.0);
                        if caption_response.changed() {
                            self.caption_dirty_at = Some(Instant::now());
                        }
                        if caption_response.lost_focus() {
                            self.flush_pending_caption();
                        }
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Syncs to queued items.")
                                    .size(10.0)
                                    .color(p.faint),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{}/{}",
                                        self.caption_draft.chars().count(),
                                        MAX_CAPTION
                                    ))
                                    .font(theme::tabular(10.0))
                                    .color(p.faint),
                                );
                            });
                        });

                        ui.add_space(7.0);
                        widgets::section_label(ui, p, "Session");
                        ui.add_space(4.0);
                        if let Some(account) = self.snapshot.account.clone() {
                            ui.horizontal(|ui| {
                                let (av_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                                self.paint_account_avatar(
                                    ui.painter(),
                                    p,
                                    av_rect.center(),
                                    30.0,
                                    &account.name,
                                );
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&account.name)
                                                .font(theme::semibold(12.0))
                                                .color(p.text),
                                        )
                                        .truncate(),
                                    );
                                    let session_sub = account
                                        .username
                                        .as_deref()
                                        .map(|u| format!("@{u}"))
                                        .unwrap_or_else(|| self.snapshot.connection.clone());
                                    ui.label(
                                        RichText::new(session_sub)
                                            .font(theme::tabular(10.0))
                                            .color(p.muted),
                                    );
                                });
                            });
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if widgets::ghost_button(ui, p, "Open data folder").clicked() {
                                self.open_data_folder();
                            }
                            if widgets::ghost_button(ui, p, "Sign out").clicked() {
                                self.confirm_logout = true;
                            }
                        });
                    });
            });
    }

    fn help_modal(&mut self, ctx: &egui::Context) {
        let anim_id = Id::unique("help-modal-anim");
        if !self.help_open {
            motion::reset(ctx, anim_id);
            return;
        }
        let p = self.palette;
        let paths = self.paths.clone();
        let mut close = false;
        show_animated_modal(ctx, Id::unique("help-modal"), anim_id, &p, 480.0, |ui| {
            ui.horizontal(|ui| {
                logo(ui, &p, 40.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new("Amar Gram")
                            .font(theme::semibold(18.0))
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new("Version 0.1 · Windows 11 · Pure Rust")
                            .size(11.0)
                            .color(p.muted),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, &p, Icon::X, "Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(14.0);
            ui.label(
                RichText::new(
                    "Deliver folders to Telegram in natural numeric order, browse Telegram folders, and download files directly from your chats.",
                )
                .size(12.5)
                .color(p.muted),
            );
            ui.add_space(12.0);
            widgets::divider(ui, &p);
            ui.add_space(12.0);
            help_bullet(
                ui,
                &p,
                Icon::Send,
                "Files deliver as uncompressed documents by default.",
            );
            help_bullet(
                ui,
                &p,
                Icon::Download,
                "Browse Telegram chat folders and download shared files safely.",
            );
            help_bullet(
                ui,
                &p,
                Icon::Lock,
                "Telegram session and queue state remain strictly local.",
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("Data folder: {}", paths.dir.display()))
                    .size(10.5)
                    .color(p.faint),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if widgets::secondary_button(ui, &p, "Open data folder", Some(Icon::Folder), true)
                    .clicked()
                {
                    self.open_data_folder();
                }
                if widgets::secondary_button(ui, &p, "Telegram API", Some(Icon::External), true)
                    .clicked()
                {
                    let _ = open::that("https://my.telegram.org/apps");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, &p, "Done", None, true).clicked() {
                        close = true;
                    }
                });
            });
        });
        if close {
            self.help_open = false;
        }
    }

    fn open_create_chat(&mut self) {
        if !self.snapshot.auth.is_authenticated() {
            self.form_error = Some("Sign in to Telegram before creating a destination".into());
            return;
        }
        self.create_chat_open = true;
        self.create_kind = NewChatKind::Group;
        self.create_title.clear();
        self.create_about.clear();
        self.create_pending = false;
        self.create_seen_running = false;
        self.create_request_baseline = self.snapshot.create_chat_request;
        self.create_error = None;
    }

    fn create_chat_window(&mut self, ctx: &egui::Context) {
        let anim_id = Id::unique("create-chat-modal-anim");
        if !self.create_chat_open {
            motion::reset(ctx, anim_id);
            return;
        }
        let p = self.palette;
        let mut close = false;
        let mut submit = false;
        let can_dismiss = !self.create_pending;

        let should_close_scrim = show_animated_modal(
            ctx,
            Id::unique("create-chat-modal"),
            anim_id,
            &p,
            490.0,
            |ui| {
                ui.horizontal(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    ui.painter()
                        .rect_filled(icon_rect, CornerRadius::same(9), p.accent_soft);
                    icons::paint(
                        ui.painter(),
                        egui::Rect::from_center_size(icon_rect.center(), Vec2::splat(17.0)),
                        Icon::Plus,
                        p.accent,
                        1.8,
                    );
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("Create destination")
                                .font(theme::semibold(17.5))
                                .color(p.text),
                        );
                        ui.label(
                            RichText::new("A new group or channel owned by your account")
                                .size(11.5)
                                .color(p.muted),
                        );
                    });
                });
                ui.add_space(14.0);
                widgets::field_label(ui, &p, "Destination type");
                ui.add_space(5.0);
                ui.add_enabled_ui(!self.create_pending, |ui| {
                    if let Some(kind) = widgets::segmented(
                        ui,
                        &p,
                        "create-chat-kind",
                        self.create_kind,
                        &[
                            ("Group", NewChatKind::Group),
                            ("Channel", NewChatKind::Channel),
                        ],
                    ) {
                        self.create_kind = kind;
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(match self.create_kind {
                        NewChatKind::Group => "A supergroup for discussions and shared files.",
                        NewChatKind::Channel => {
                            "A broadcast channel for one-way document delivery."
                        }
                    })
                    .size(10.5)
                    .color(p.faint),
                );
                ui.add_space(12.0);
                ui.add_enabled_ui(!self.create_pending, |ui| {
                    widgets::field_label(ui, &p, "Name");
                    ui.add_space(4.0);
                    ui.add_sized(
                        [ui.available_width(), 38.0],
                        TextEdit::singleline(&mut self.create_title)
                            .hint_text(match self.create_kind {
                                NewChatKind::Group => "e.g. Project Archive",
                                NewChatKind::Channel => "e.g. Daily Deliveries",
                            })
                            .font(TextStyle::Body)
                            .char_limit(128)
                            .margin(Margin::symmetric(12, 9)),
                    );
                    ui.add_space(10.0);
                    widgets::field_label(ui, &p, "Description (optional)");
                    ui.add_space(4.0);
                    ui.add_sized(
                        [ui.available_width(), 82.0],
                        TextEdit::multiline(&mut self.create_about)
                            .hint_text("What will this destination be used for?")
                            .font(TextStyle::Body)
                            .char_limit(255)
                            .margin(Margin::symmetric(12, 10)),
                    );
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{}/128 name · {}/255 description",
                        self.create_title.chars().count(),
                        self.create_about.chars().count()
                    ))
                    .font(theme::tabular(10.0))
                    .color(p.faint),
                );
                if let Some(error) = self.create_error.clone() {
                    ui.add_space(10.0);
                    error_banner(ui, &p, &error, false);
                }
                if self.create_pending {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                        ui.label(
                            RichText::new("Creating on Telegram…")
                                .size(11.5)
                                .color(p.muted),
                        );
                    });
                }
                if !self.snapshot.network_online {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("You are offline. Reconnect before creating.")
                            .size(11.0)
                            .color(p.warning),
                    );
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let can_submit = !self.create_pending
                            && self.snapshot.network_online
                            && !self.create_title.trim().is_empty();
                        if widgets::primary_button(ui, &p, "Create", Some(Icon::Plus), can_submit)
                            .clicked()
                        {
                            submit = true;
                        }
                        if widgets::ghost_button(ui, &p, "Cancel").clicked() && !self.create_pending
                        {
                            close = true;
                        }
                    });
                });
            },
        );

        if submit {
            self.create_error = None;
            self.create_pending = true;
            self.create_seen_running = false;
            self.create_request_baseline = self.snapshot.create_chat_request;
            self.send(EngineCommand::CreateChat {
                kind: self.create_kind,
                title: self.create_title.trim().to_string(),
                about: self.create_about.trim().to_string(),
            });
            self.dirty.store(true, Ordering::Relaxed);
        } else if close || (should_close_scrim && can_dismiss) {
            self.create_chat_open = false;
            self.create_error = None;
        }
    }

    fn caption_window(&mut self, ctx: &egui::Context) {
        let anim_id = Id::unique("caption-modal-anim");
        let Some(item_id) = self.editing_caption else {
            motion::reset(ctx, anim_id);
            return;
        };
        let Some(item) = self
            .snapshot
            .queue
            .iter()
            .find(|item| item.id == item_id)
            .cloned()
        else {
            self.editing_caption = None;
            motion::reset(ctx, anim_id);
            return;
        };
        let p = self.palette;
        let mut close = false;
        let mut save = false;
        let should_close =
            show_animated_modal(ctx, Id::unique("caption-modal"), anim_id, &p, 470.0, |ui| {
                ui.label(
                    RichText::new("Edit caption")
                        .font(theme::semibold(17.5))
                        .color(p.text),
                );
                ui.add(
                    egui::Label::new(RichText::new(&item.file_name).size(11.5).color(p.muted))
                        .wrap(),
                );
                ui.add_space(10.0);
                ui.add_sized(
                    [ui.available_width(), 146.0],
                    TextEdit::multiline(&mut self.caption_item_draft)
                        .hint_text("Add a caption for this file")
                        .font(TextStyle::Body)
                        .char_limit(MAX_CAPTION)
                        .margin(Margin::symmetric(12, 10)),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}/{} · {} formatting",
                            self.caption_item_draft.chars().count(),
                            MAX_CAPTION,
                            self.snapshot.settings.parse_mode.label()
                        ))
                        .font(theme::tabular(10.5))
                        .color(p.faint),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if widgets::primary_button(ui, &p, "Save caption", None, true).clicked() {
                            save = true;
                        }
                        if widgets::ghost_button(ui, &p, "Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if save {
            self.send(EngineCommand::SetCaption {
                item_id: Some(item_id),
                caption: self.caption_item_draft.clone(),
            });
            self.editing_caption = None;
        } else if close || should_close {
            self.editing_caption = None;
        }
    }

    fn confirm_windows(&mut self, ctx: &egui::Context) {
        let p = self.palette;

        let logout_anim = Id::unique("logout-modal-anim");
        if self.confirm_logout {
            let mut cancel = false;
            let mut confirm = false;
            let should_close = show_animated_modal(
                ctx,
                Id::unique("logout-modal"),
                logout_anim,
                &p,
                400.0,
                |ui| {
                    ui.label(
                        RichText::new("Sign out of Telegram?")
                            .font(theme::semibold(17.5))
                            .color(p.text),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Active uploads stop and the queue is cleared. Your local session is deleted, so you will need a new login code to sign back in.",
                        )
                        .size(12.0)
                        .color(p.muted),
                    );
                    ui.add_space(18.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if widgets::danger_button(ui, &p, "Sign out", true).clicked() {
                            confirm = true;
                        }
                        if widgets::secondary_button(ui, &p, "Cancel", None, true).clicked() {
                            cancel = true;
                        }
                    });
                },
            );
            if confirm {
                self.send(EngineCommand::Logout);
                self.confirm_logout = false;
                self.inspector_open = false;
            } else if cancel || should_close {
                self.confirm_logout = false;
            }
        } else {
            motion::reset(ctx, logout_anim);
        }

        let clear_anim = Id::unique("clear-modal-anim");
        if self.confirm_clear {
            let mut cancel = false;
            let mut confirm = false;
            let count = self.snapshot.queue.len();
            let should_close = show_animated_modal(
                ctx,
                Id::unique("clear-modal"),
                clear_anim,
                &p,
                400.0,
                |ui| {
                    ui.label(
                        RichText::new("Clear the queue?")
                            .font(theme::semibold(17.5))
                            .color(p.text),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "This removes {count} entries from the upload queue. Original files on disk are never touched."
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                    ui.add_space(18.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if widgets::danger_button(ui, &p, "Clear queue", true).clicked() {
                            confirm = true;
                        }
                        if widgets::secondary_button(ui, &p, "Keep files", None, true).clicked() {
                            cancel = true;
                        }
                    });
                },
            );
            if confirm {
                self.send(EngineCommand::ClearQueue);
                self.confirm_clear = false;
            } else if cancel || should_close {
                self.confirm_clear = false;
            }
        } else {
            motion::reset(ctx, clear_anim);
        }
    }
}

/// Centered modal with smooth `scale(0.95 -> 1.0)` + opacity entrance,
/// subtle top specular highlight, and instant Escape key dismissal.
fn show_animated_modal(
    ctx: &egui::Context,
    modal_id: Id,
    anim_id: Id,
    p: &Palette,
    width: f32,
    content: impl FnOnce(&mut egui::Ui),
) -> bool {
    let enter_t = motion::transition_enter(ctx, anim_id, 1.0, 0.0, 0.18, Curve::EaseOutStrong);
    let mut should_close = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    let screen = ctx.content_rect();
    egui::Area::new(modal_id.with("scrim"))
        .fixed_pos(screen.min)
        .order(Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            let (_, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(
                screen,
                0,
                Color32::from_black_alpha((145.0 * enter_t) as u8),
            );
            if resp.clicked() {
                should_close = true;
            }
        });

    let y_shift = (1.0 - enter_t) * 10.0;
    egui::Area::new(modal_id.with("dialog"))
        .anchor(Align2::CENTER_CENTER, vec2(0.0, y_shift))
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.multiply_opacity(enter_t);
            let frame_resp = theme::modal_frame(p).show(ui, |ui| {
                ui.set_width(width);
                content(ui);
            });
            theme::paint_top_specular(ui.painter(), frame_resp.response.rect, 16.0, p.highlight);
        });

    should_close
}

fn chat_matches(
    chat: &ChatSummary,
    filter: ChatFilter,
    show_joined: bool,
    folder_chat_ids: Option<&[i64]>,
    search: &str,
) -> bool {
    // While a query is active, search every chat the account can see (created
    // and joined), so a group/channel is never hidden just because of the
    // current view. With an empty query the default view is still "created".
    let searching = !search.trim().is_empty();
    if !show_joined
        && !searching
        && chat.kind != ChatKind::Saved
        && (!chat.created_by_me
            || !matches!(
                chat.kind,
                ChatKind::Group | ChatKind::Community | ChatKind::Channel
            ))
    {
        return false;
    }
    if let Some(allowed) = folder_chat_ids
        && !allowed.contains(&chat.id)
    {
        return false;
    }
    let filter_ok = match filter {
        ChatFilter::All => true,
        ChatFilter::Groups => matches!(chat.kind, ChatKind::Group | ChatKind::Community),
        ChatFilter::Channels => matches!(chat.kind, ChatKind::Channel),
    };
    if !filter_ok {
        return false;
    }
    let query = search.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    chat.title.to_lowercase().contains(&query)
        || chat
            .username
            .as_deref()
            .is_some_and(|username| username.to_lowercase().contains(&query))
}

/// Renders a sidebar chat row with complete wrapped group/channel names (never truncated).
/// One cross-chat search hit in the sidebar: file icon, name and owning chat.
fn file_hit_row(ui: &mut egui::Ui, p: &Palette, item: &RemoteFileSummary) -> bool {
    let width = ui.available_width();
    let text_w = (width - 46.0).max(60.0);
    let name_galley = ui.painter().layout(
        item.file_name.clone(),
        theme::semibold(11.8),
        p.text,
        text_w,
    );
    let name_h = name_galley.size().y;
    let source = if item.chat_title.is_empty() {
        format_bytes(item.size)
    } else {
        format!("{} · {}", item.chat_title, format_bytes(item.size))
    };
    let source_galley = ui.painter().layout(
        source,
        TextStyle::Small.resolve(ui.style()),
        p.muted,
        text_w,
    );
    let content_h = name_h + 2.0 + source_galley.size().y;
    let row_h = (content_h + 14.0).max(42.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    let hover_t = motion::transition_bool(
        ui.ctx(),
        response.id.with("hover"),
        response.hovered(),
        0.12,
        Curve::EaseOutStrong,
    );
    let painter = ui.painter();
    if hover_t > 0.01 {
        painter.rect_filled(
            rect,
            CornerRadius::same(9),
            motion::with_alpha(p.card_hover, hover_t),
        );
    }
    icons::paint(
        painter,
        egui::Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(14.0)),
        kind_icon(item.kind),
        kind_color(item.kind, p),
        1.45,
    );
    let text_left = rect.left() + 32.0;
    let text_top = rect.center().y - content_h / 2.0;
    painter.galley(pos2(text_left, text_top), name_galley, p.text);
    painter.galley(
        pos2(text_left, text_top + name_h + 2.0),
        source_galley,
        p.muted,
    );
    response.clicked()
}

/// Renders one vertical folder button inside the far-left Liquid Glass folder rail.
/// Returns `Some(rect)` if selected or clicked so the caller can either glide
/// the glass pill or switch the active folder.
#[allow(clippy::too_many_arguments)]
fn folder_rail_item(
    ui: &mut egui::Ui,
    p: &Palette,
    id: Id,
    icon: Icon,
    label: &str,
    unread_count: u32,
    muted: bool,
    active: bool,
) -> Option<egui::Rect> {
    let width = 68.0;
    let label_galley = ui.painter().layout(
        label.to_owned(),
        theme::semibold(10.0),
        p.muted,
        width - 8.0,
    );
    let label_h = label_galley.size().y.min(26.0);
    let height = (40.0 + label_h).max(58.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let ctx = ui.ctx();

    let sel_t = motion::transition_bool(ctx, id.with("sel"), active, 0.16, Curve::EaseOutStrong);
    let hover_t = motion::transition_bool(
        ctx,
        id.with("hover"),
        response.hovered(),
        0.12,
        Curve::EaseOutStrong,
    );
    let press_t = motion::transition_bool(
        ctx,
        id.with("press"),
        response.is_pointer_button_down_on(),
        0.09,
        Curve::EaseOutStrong,
    );
    let draw_rect = motion::scale_rect(rect, 1.0 - 0.03 * press_t);
    let painter = ui.painter();

    let hover_bg = motion::lerp_color(Color32::TRANSPARENT, p.card_hover, hover_t);
    let active_bg = p.accent_soft;
    let bg = motion::lerp_color(hover_bg, active_bg, sel_t);
    if bg.a() > 0 {
        painter.rect_filled(draw_rect, CornerRadius::same(14), bg);
    }
    if sel_t > 0.04 {
        if p.dark {
            painter.rect_stroke(
                draw_rect,
                CornerRadius::same(14),
                Stroke::new(1.0, motion::with_alpha(p.accent, 0.35 * sel_t)),
                StrokeKind::Inside,
            );
        }
        // Fluent 2 / Unigram vertical indicator pill on the left edge
        let ind_rect = egui::Rect::from_center_size(
            pos2(draw_rect.left() + 3.0, draw_rect.center().y - 6.0),
            vec2(3.0, 18.0 * sel_t),
        );
        painter.rect_filled(ind_rect, CornerRadius::same(2), p.accent);
    }

    let fg = motion::lerp_color(
        motion::lerp_color(p.muted, p.text, hover_t * 0.7),
        p.accent,
        sel_t,
    );
    let icon_center = pos2(draw_rect.center().x, draw_rect.top() + 20.0);
    icons::paint_centered_weighted(painter, icon_center, 22.0, icon, fg, active || sel_t > 0.5);

    if unread_count > 0 {
        widgets::paint_unread_badge_cutout(
            painter,
            p,
            pos2(icon_center.x + 15.0, icon_center.y - 10.5),
            unread_count,
            muted,
            15.0,
            None,
        );
    }

    let text_pos = pos2(
        draw_rect.center().x - label_galley.size().x / 2.0,
        draw_rect.top() + 35.0,
    );
    painter.galley(text_pos, label_galley, fg);

    if response.clicked() || active {
        Some(rect)
    } else {
        None
    }
}

fn layout_single_line(
    painter: &egui::Painter,
    text: String,
    font_id: egui::FontId,
    color: Color32,
    max_width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text,
        egui::TextFormat {
            font_id,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(24.0));
    painter.layout_job(job)
}

fn chat_row(
    ui: &mut egui::Ui,
    p: &Palette,
    chat: &ChatSummary,
    selected: bool,
    show_divider: bool,
) -> bool {
    let width = ui.available_width();
    let has_owner = chat.created_by_me && chat.kind != ChatKind::Saved;
    let right_reserved = if has_owner || chat.unread_count > 0 || selected {
        48.0
    } else {
        10.0
    };
    let text_avail_w = (width - 58.0 - right_reserved).max(96.0);
    let title_galley = layout_single_line(
        ui.painter(),
        chat.title.clone(),
        theme::semibold(13.8),
        p.text,
        text_avail_w,
    );
    let mut subtitle = chat.subtitle();
    if chat.forum {
        subtitle = match chat.username.as_deref() {
            Some(username) => format!("@{username} · Forum"),
            None => "Forum group".to_string(),
        };
    } else if chat.kind == ChatKind::Saved {
        subtitle = "Cloud files & uploads".to_string();
    }
    let sub_galley = layout_single_line(
        ui.painter(),
        subtitle,
        egui::FontId::new(12.0, egui::FontFamily::Proportional),
        p.muted,
        text_avail_w,
    );

    let content_h = title_galley.size().y + 3.0 + sub_galley.size().y;
    let row_h = (content_h + 22.0).max(64.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    let ctx = ui.ctx();

    let sel_t = motion::transition_bool(
        ctx,
        response.id.with("sel"),
        selected,
        0.16,
        Curve::EaseOutStrong,
    );
    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        response.hovered(),
        0.13,
        Curve::EaseOutStrong,
    );

    let draw_rect = rect;
    let painter = ui.painter();

    let hover_bg = motion::lerp_color(Color32::TRANSPARENT, p.card_hover, hover_t);
    let bg = motion::lerp_color(hover_bg, p.accent_soft, sel_t);
    if bg.a() > 0 {
        painter.rect_filled(draw_rect, CornerRadius::same(14), bg);
    }
    if sel_t > 0.02 {
        painter.rect_stroke(
            draw_rect,
            CornerRadius::same(14),
            Stroke::new(
                1.0,
                motion::with_alpha(p.accent, (if p.dark { 0.48 } else { 0.22 }) * sel_t),
            ),
            StrokeKind::Inside,
        );
    } else if show_divider && hover_t < 0.05 {
        painter.line_segment(
            [
                pos2(draw_rect.left() + 58.0, rect.bottom() - 0.5),
                pos2(draw_rect.right() - 10.0, rect.bottom() - 0.5),
            ],
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(
                    if p.dark { 0xFF } else { 0x10 },
                    if p.dark { 0xFF } else { 0x14 },
                    if p.dark { 0xFF } else { 0x1E },
                    if p.dark { 14 } else { 16 },
                ),
            ),
        );
    }

    let avatar_center = pos2(draw_rect.left() + 28.0, draw_rect.center().y);
    if chat.kind == ChatKind::Saved {
        painter.circle_filled(avatar_center, 21.0, p.info);
        icons::paint_centered(
            painter,
            avatar_center,
            18.5,
            Icon::Bookmark,
            Color32::WHITE,
            1.8,
        );
    } else {
        widgets::paint_avatar(painter, p, avatar_center, 42.0, &chat.title);
    }

    let text_left = draw_rect.left() + 58.0;
    let text_top = draw_rect.center().y - content_h / 2.0;
    painter.galley(pos2(text_left, text_top), title_galley.clone(), p.text);
    painter.galley(
        pos2(text_left, text_top + title_galley.size().y + 3.0),
        sub_galley,
        p.muted,
    );

    if has_owner {
        let badge_text = "OWNER";
        let (badge_fg, badge_bg) = if p.dark {
            (p.accent, p.accent_soft)
        } else {
            (p.muted, Color32::from_rgb(0xF1, 0xF1, 0xF3))
        };
        let galley = painter.layout_no_wrap(badge_text.to_owned(), theme::semibold(8.2), badge_fg);
        let badge_rect = egui::Rect::from_min_size(
            pos2(
                draw_rect.right() - 10.0 - galley.size().x - 10.0,
                draw_rect.top() + 13.0,
            ),
            vec2(galley.size().x + 10.0, 16.0),
        );
        painter.rect_filled(badge_rect, CornerRadius::same(5), badge_bg);
        painter.galley(badge_rect.center() - galley.size() / 2.0, galley, badge_fg);
    }

    if chat.unread_count > 0 {
        let badge_y = if has_owner {
            draw_rect.bottom() - 18.0
        } else {
            draw_rect.center().y
        };
        widgets::paint_unread_badge(
            painter,
            p,
            pos2(draw_rect.right() - 24.0, badge_y),
            chat.unread_count,
            chat.muted,
            19.0,
        );
    } else if sel_t > 0.05 {
        let check_rect = egui::Rect::from_center_size(
            pos2(
                draw_rect.right() - 18.0,
                if has_owner {
                    draw_rect.bottom() - 17.0
                } else {
                    draw_rect.center().y
                },
            ),
            Vec2::splat(14.0 * (0.85 + 0.15 * sel_t)),
        );
        icons::paint(
            painter,
            check_rect,
            Icon::Check,
            motion::with_alpha(p.accent, sel_t),
            1.8,
        );
    }
    response.clicked()
}

fn contact_row_liquid(
    ui: &mut egui::Ui,
    p: &Palette,
    contact: &ContactSummary,
    selected: bool,
    show_divider: bool,
) -> bool {
    let width = ui.available_width();
    let text_avail_w = (width - 88.0).max(96.0);
    let title_galley = layout_single_line(
        ui.painter(),
        contact.name.clone(),
        theme::semibold(14.0),
        p.text,
        text_avail_w,
    );
    let sub_text = match contact.username.as_deref() {
        Some(u) => format!("{} · @{u}", contact.status_text),
        None => contact.status_text.clone(),
    };
    let sub_color = if contact.online { p.accent } else { p.muted };
    let sub_galley = layout_single_line(
        ui.painter(),
        sub_text,
        egui::FontId::new(12.2, egui::FontFamily::Proportional),
        sub_color,
        text_avail_w,
    );
    let content_h = title_galley.size().y + 3.0 + sub_galley.size().y;
    let row_h = (content_h + 22.0).max(62.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    let ctx = ui.ctx();

    let sel_t = motion::transition_bool(
        ctx,
        response.id.with("sel"),
        selected,
        0.16,
        Curve::EaseOutStrong,
    );
    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        response.hovered(),
        0.13,
        Curve::EaseOutStrong,
    );
    let draw_rect = rect;
    let painter = ui.painter();

    let hover_bg = motion::lerp_color(Color32::TRANSPARENT, p.card_hover, hover_t);
    let bg = motion::lerp_color(hover_bg, p.accent_soft, sel_t);
    if bg.a() > 0 {
        painter.rect_filled(draw_rect, CornerRadius::same(14), bg);
    }
    if sel_t > 0.02 {
        painter.rect_stroke(
            draw_rect,
            CornerRadius::same(14),
            Stroke::new(
                1.0,
                motion::with_alpha(p.accent, (if p.dark { 0.48 } else { 0.22 }) * sel_t),
            ),
            StrokeKind::Inside,
        );
    } else if show_divider && hover_t < 0.05 {
        painter.line_segment(
            [
                pos2(draw_rect.left() + 66.0, rect.bottom() - 0.5),
                pos2(draw_rect.right() - 10.0, rect.bottom() - 0.5),
            ],
            Stroke::new(
                1.0,
                if p.dark {
                    Color32::from_white_alpha(14)
                } else {
                    p.stroke
                },
            ),
        );
    }

    let avatar_center = pos2(draw_rect.left() + 30.0, draw_rect.center().y);
    widgets::paint_avatar(painter, p, avatar_center, 44.0, &contact.name);
    if contact.online {
        let dot_pos = pos2(avatar_center.x + 15.0, avatar_center.y + 15.0);
        painter.circle_filled(dot_pos, 5.5, p.panel);
        painter.circle_filled(dot_pos, 4.0, p.accent);
    }

    let text_left = draw_rect.left() + 64.0;
    let text_top = draw_rect.center().y - content_h / 2.0;
    painter.galley(pos2(text_left, text_top), title_galley.clone(), p.text);
    painter.galley(
        pos2(text_left, text_top + title_galley.size().y + 3.0),
        sub_galley,
        sub_color,
    );
    if sel_t > 0.05 {
        let check_rect = egui::Rect::from_center_size(
            pos2(draw_rect.right() - 18.0, draw_rect.center().y),
            Vec2::splat(14.0),
        );
        icons::paint(
            painter,
            check_rect,
            Icon::Check,
            motion::with_alpha(p.accent, sel_t),
            1.8,
        );
    }
    response.clicked()
}

fn settings_icon_chip(ui: &mut egui::Ui, icon: Icon, tint: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(7), tint);
    icons::paint_centered(
        ui.painter(),
        rect.center(),
        14.5,
        icon,
        Color32::WHITE,
        1.65,
    );
}

fn settings_icon_chip_round(ui: &mut egui::Ui, icon: Icon, tint: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 14.0, tint);
    icons::paint_centered(
        ui.painter(),
        rect.center(),
        14.5,
        icon,
        Color32::WHITE,
        1.65,
    );
}

fn settings_action_row(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: Icon,
    tint: Color32,
    title: &str,
    subtitle: &str,
) -> bool {
    let avail = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(avail, 40.0), Sense::click());
    let hover_t = motion::transition_bool(
        ui.ctx(),
        resp.id.with("hover"),
        resp.hovered(),
        0.12,
        Curve::EaseOutStrong,
    );
    if hover_t > 0.02 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(10),
            motion::with_alpha(p.card_hover, hover_t),
        );
    }
    let icon_center = pos2(rect.left() + 18.0, rect.center().y);
    ui.painter().circle_filled(icon_center, 14.0, tint);
    icons::paint_centered(ui.painter(), icon_center, 14.5, icon, Color32::WHITE, 1.65);

    let text_left = rect.left() + 40.0;
    let title_galley = ui
        .painter()
        .layout_no_wrap(title.to_owned(), theme::semibold(13.0), p.text);
    let sub_galley = ui.painter().layout_no_wrap(
        subtitle.to_owned(),
        egui::FontId::new(11.0, egui::FontFamily::Proportional),
        p.muted,
    );
    let total_h = title_galley.size().y + 1.0 + sub_galley.size().y;
    let top_y = rect.center().y - total_h * 0.5;
    ui.painter()
        .galley(pos2(text_left, top_y), title_galley.clone(), p.text);
    ui.painter().galley(
        pos2(text_left, top_y + title_galley.size().y + 1.0),
        sub_galley,
        p.muted,
    );
    icons::paint_centered(
        ui.painter(),
        pos2(rect.right() - 14.0, rect.center().y),
        13.0,
        Icon::ChevronRight,
        motion::lerp_color(p.faint, p.text, hover_t),
        1.6,
    );
    resp.clicked()
}

fn profile_action_tile(
    ui: &mut egui::Ui,
    p: &Palette,
    width: f32,
    icon: Icon,
    label: &str,
    enabled: bool,
    tint: Color32,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 54.0), sense);
    let hover_t = motion::transition_bool(
        ui.ctx(),
        resp.id.with("hover"),
        resp.hovered() && enabled,
        0.12,
        Curve::EaseOutStrong,
    );
    let rest_fill = if p.dark { p.input } else { Color32::WHITE };
    let fill = motion::lerp_color(rest_fill, p.card_hover, hover_t);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, p.stroke),
        StrokeKind::Inside,
    );
    let fg = if enabled { tint } else { p.faint };
    icons::paint_centered(
        painter,
        pos2(rect.center().x, rect.top() + 19.0),
        16.0,
        icon,
        fg,
        1.65,
    );
    let galley = painter.layout_no_wrap(label.to_owned(), theme::semibold(11.0), fg);
    painter.galley(
        pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.bottom() - galley.size().y - 8.0,
        ),
        galley,
        fg,
    );
    enabled && resp.clicked()
}

fn profile_detail_row(ui: &mut egui::Ui, p: &Palette, value: &str, label: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add(
            egui::Label::new(
                RichText::new(value)
                    .font(theme::semibold(13.0))
                    .color(p.text),
            )
            .truncate(),
        );
        ui.label(RichText::new(label).size(11.0).color(p.muted));
    });
}

fn format_percent_label(transferred: u64, total: u64, completed: bool) -> String {
    let ratio = if total == 0 {
        if completed { 1.0 } else { 0.0 }
    } else {
        (transferred as f64 / total as f64).clamp(0.0, 1.0)
    };
    let pct = (ratio * 100.0).clamp(0.0, 100.0);
    if transferred > 0 && pct < 0.05 {
        "<0.1%".into()
    } else if (0.05..1.0).contains(&pct) {
        format!("{pct:.1}%")
    } else {
        format!("{}%", pct.round() as i32)
    }
}

fn transfer_bytes_summary(transferred: u64, total: u64, completed: bool) -> String {
    let done = if completed {
        total.max(transferred)
    } else {
        transferred.min(total.max(transferred))
    };
    format!("{} / {}", format_bytes(done), format_bytes(total))
}

enum RemoteFileAction {
    None,
    Download,
    Pause(u64),
    Resume(u64),
    Reveal(PathBuf),
}

fn remote_file_row(
    ui: &mut egui::Ui,
    p: &Palette,
    file: &RemoteFileSummary,
    download: Option<&DownloadItem>,
    saved_path: Option<&std::path::Path>,
) -> RemoteFileAction {
    let mut action = RemoteFileAction::None;
    let ctx = ui.ctx().clone();
    let row_id = Id::unique(("remote-file", file.chat_id, file.message_id));
    let prev_hover = ctx
        .data(|d| d.get_temp::<bool>(row_id.with("hovered")))
        .unwrap_or(false);
    let hover_t = motion::transition_bool(
        &ctx,
        row_id.with("hover_t"),
        prev_hover,
        0.13,
        Curve::EaseOutStrong,
    );

    let is_active = download.is_some_and(|d| d.status.is_active());
    let is_waiting = download.is_some_and(|d| d.status == DownloadStatus::Waiting);
    let resolved_saved = download
        .filter(|d| d.status == DownloadStatus::Completed)
        .map(|d| d.dest_path.as_path())
        .or(saved_path);
    let has_in_flight_or_paused = download.is_some_and(|d| {
        matches!(
            d.status,
            DownloadStatus::Downloading
                | DownloadStatus::Queued
                | DownloadStatus::Waiting
                | DownloadStatus::Paused
                | DownloadStatus::Failed
        )
    });

    let fill = if is_active {
        motion::lerp_color(p.card, p.accent_soft, 0.72)
    } else {
        motion::lerp_color(p.card, p.card_hover, hover_t)
    };
    let border = if is_active {
        motion::with_alpha(p.accent, if p.dark { 0.45 } else { 0.30 })
    } else if is_waiting {
        motion::with_alpha(p.warning, 0.45)
    } else {
        motion::lerp_color(p.stroke, p.stroke_strong, hover_t * 0.6)
    };

    let frame_resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let color = kind_color(file.kind, p);
                let (icon_rect, _) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::hover());
                ui.painter().rect_filled(
                    icon_rect,
                    CornerRadius::same(9),
                    color.gamma_multiply(0.13),
                );
                ui.painter().rect_stroke(
                    icon_rect,
                    CornerRadius::same(9),
                    Stroke::new(1.0, color.gamma_multiply(0.24)),
                    StrokeKind::Inside,
                );
                icons::paint(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), Vec2::splat(19.0)),
                    kind_icon(file.kind),
                    color,
                    1.6,
                );

                let reserved_w = if !has_in_flight_or_paused && resolved_saved.is_some() {
                    245.0
                } else {
                    155.0
                };
                let text_w = (ui.available_width() - reserved_w).max(140.0);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(
                            RichText::new(&file.file_name)
                                .font(theme::semibold(13.0))
                                .color(p.text),
                        )
                        .wrap(),
                    );
                    let size_text = if let Some(dl) = download.filter(|d| {
                        matches!(
                            d.status,
                            DownloadStatus::Downloading
                                | DownloadStatus::Queued
                                | DownloadStatus::Waiting
                                | DownloadStatus::Paused
                                | DownloadStatus::Failed
                        ) && (d.downloaded > 0 || d.status == DownloadStatus::Downloading)
                    }) {
                        transfer_bytes_summary(dl.downloaded, dl.size.max(file.size), false)
                    } else {
                        format_bytes(file.size)
                    };
                    let mut meta = format!(
                        "{} · {} · {}",
                        size_text,
                        file.kind.label(),
                        format_date_short(file.date_unix),
                    );
                    if let Some(dl) = download
                        && dl.status.is_active()
                        && dl.speed_bps > 1.0
                    {
                        meta.push_str(&format!(" · {}", format_speed(dl.speed_bps)));
                    }
                    if !file.caption.is_empty() {
                        meta.push_str(&format!(" · {}", truncate(&file.caption, 42)));
                    }
                    ui.add(
                        egui::Label::new(RichText::new(meta).size(11.0).color(p.muted)).truncate(),
                    );

                    if let Some(dl) = download
                        && (matches!(
                            dl.status,
                            DownloadStatus::Downloading
                                | DownloadStatus::Queued
                                | DownloadStatus::Waiting
                        ) || (matches!(
                            dl.status,
                            DownloadStatus::Paused | DownloadStatus::Failed
                        ) && dl.downloaded > 0))
                    {
                        let bar_color = match dl.status {
                            DownloadStatus::Waiting | DownloadStatus::Paused => p.warning,
                            DownloadStatus::Failed => p.danger,
                            _ => p.accent,
                        };
                        ui.add_space(3.0);
                        widgets::progress_smooth(
                            ui,
                            p,
                            row_id.with("dl-prog"),
                            dl.progress(),
                            bar_color,
                            4.0,
                            dl.status == DownloadStatus::Downloading,
                        );
                    }
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    match download {
                        Some(dl)
                            if matches!(
                                dl.status,
                                DownloadStatus::Downloading
                                    | DownloadStatus::Queued
                                    | DownloadStatus::Waiting
                            ) =>
                        {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Pause,
                                "Pause download",
                                true,
                                if dl.status == DownloadStatus::Waiting {
                                    p.warning
                                } else {
                                    p.accent
                                },
                            )
                            .clicked()
                            {
                                action = RemoteFileAction::Pause(dl.id);
                            }
                            let pct = format_percent_label(dl.downloaded, dl.size, false);
                            let badge = if dl.status == DownloadStatus::Waiting {
                                format!("Waiting · {pct}")
                            } else {
                                pct
                            };
                            ui.label(RichText::new(badge).font(theme::tabular(11.5)).color(
                                if dl.status == DownloadStatus::Waiting {
                                    p.warning
                                } else {
                                    p.accent
                                },
                            ));
                        }
                        Some(dl)
                            if matches!(
                                dl.status,
                                DownloadStatus::Paused | DownloadStatus::Failed
                            ) =>
                        {
                            let icon = if dl.status == DownloadStatus::Paused {
                                Icon::Play
                            } else {
                                Icon::Retry
                            };
                            let tip = if dl.status == DownloadStatus::Paused {
                                "Resume download"
                            } else {
                                "Retry download"
                            };
                            if widgets::icon_button_enabled(ui, p, icon, tip, true, p.warning)
                                .clicked()
                            {
                                action = RemoteFileAction::Resume(dl.id);
                            }
                            if dl.downloaded > 0 {
                                let pct = format_percent_label(dl.downloaded, dl.size, false);
                                ui.label(
                                    RichText::new(pct)
                                        .font(theme::tabular(11.5))
                                        .color(p.warning),
                                );
                            }
                        }
                        _ if resolved_saved.is_some() => {
                            let path = resolved_saved.expect("checked above").to_path_buf();
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Download,
                                "Download again",
                                true,
                                p.muted,
                            )
                            .clicked()
                            {
                                action = RemoteFileAction::Download;
                            }
                            if widgets::secondary_button(
                                ui,
                                p,
                                "Show in folder",
                                Some(Icon::Folder),
                                true,
                            )
                            .clicked()
                            {
                                action = RemoteFileAction::Reveal(path);
                            }
                            ui.label(
                                RichText::new("Downloaded")
                                    .font(theme::semibold(10.5))
                                    .color(p.success),
                            );
                        }
                        _ => {
                            if widgets::secondary_button(
                                ui,
                                p,
                                "Download",
                                Some(Icon::Download),
                                true,
                            )
                            .clicked()
                            {
                                action = RemoteFileAction::Download;
                            }
                        }
                    }
                });
            });
        });

    let row_hovered = ui.rect_contains_pointer(frame_resp.response.rect);
    ctx.data_mut(|d| d.insert_temp(row_id.with("hovered"), row_hovered));
    action
}

enum DownloadRowAction {
    Pause,
    Resume,
    Reveal,
    Remove,
}

fn download_popup_row(
    ui: &mut egui::Ui,
    p: &Palette,
    item: &DownloadItem,
) -> Option<DownloadRowAction> {
    let mut action = None;
    let ctx = ui.ctx().clone();
    let row_id = Id::unique(("download-popup-row", item.id));
    let prev_hover = ctx
        .data(|d| d.get_temp::<bool>(row_id.with("hovered")))
        .unwrap_or(false);
    let hover_t = motion::transition_bool(
        &ctx,
        row_id.with("hover_t"),
        prev_hover,
        0.13,
        Curve::EaseOutStrong,
    );

    let fill = if item.status.is_active() {
        motion::lerp_color(p.card, p.accent_soft, 0.72)
    } else {
        motion::lerp_color(p.card, p.card_hover, hover_t)
    };
    let border = if item.status.is_active() {
        motion::with_alpha(p.accent, if p.dark { 0.42 } else { 0.28 })
    } else if item.status == DownloadStatus::Failed {
        motion::with_alpha(p.danger, 0.45)
    } else {
        motion::lerp_color(p.stroke, p.stroke_strong, hover_t * 0.6)
    };

    let status_color = match item.status {
        DownloadStatus::Queued => p.muted,
        DownloadStatus::Downloading => p.accent,
        DownloadStatus::Paused | DownloadStatus::Waiting => p.warning,
        DownloadStatus::Completed => p.success,
        DownloadStatus::Failed => p.danger,
    };

    let pct_text = format_percent_label(
        item.downloaded,
        item.size,
        item.status == DownloadStatus::Completed,
    );
    let secondary_tint = motion::lerp_color(p.faint, p.muted, hover_t);

    let frame_resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(7, 4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let color = kind_color(item.kind, p);
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                icons::paint(ui.painter(), icon_rect, kind_icon(item.kind), color, 1.4);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    if widgets::icon_button_sized(
                        ui,
                        p,
                        Icon::Trash,
                        "Remove",
                        18.0,
                        secondary_tint,
                    )
                    .clicked()
                    {
                        action = Some(DownloadRowAction::Remove);
                    }
                    match item.status {
                        DownloadStatus::Completed => {
                            if widgets::icon_button_sized(
                                ui,
                                p,
                                Icon::Folder,
                                "Show in folder",
                                18.0,
                                p.accent,
                            )
                            .clicked()
                            {
                                action = Some(DownloadRowAction::Reveal);
                            }
                        }
                        DownloadStatus::Downloading
                        | DownloadStatus::Queued
                        | DownloadStatus::Waiting => {
                            let tint = if item.status == DownloadStatus::Waiting {
                                p.warning
                            } else {
                                p.accent
                            };
                            if widgets::icon_button_sized(
                                ui,
                                p,
                                Icon::Pause,
                                "Pause download",
                                18.0,
                                tint,
                            )
                            .clicked()
                            {
                                action = Some(DownloadRowAction::Pause);
                            }
                        }
                        DownloadStatus::Paused | DownloadStatus::Failed => {
                            let icon = if item.status == DownloadStatus::Paused {
                                Icon::Play
                            } else {
                                Icon::Retry
                            };
                            let tip = if item.status == DownloadStatus::Paused {
                                "Resume download"
                            } else {
                                "Retry download"
                            };
                            if widgets::icon_button_sized(ui, p, icon, tip, 18.0, p.warning)
                                .clicked()
                            {
                                action = Some(DownloadRowAction::Resume);
                            }
                        }
                    }
                    ui.label(
                        RichText::new(&pct_text)
                            .font(theme::tabular(9.8))
                            .color(status_color),
                    );
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&item.file_name)
                                    .font(theme::semibold(10.8))
                                    .color(p.text),
                            )
                            .truncate(),
                        )
                        .on_hover_text(item.dest_path.display().to_string());
                    });
                });
            });
            widgets::progress_smooth(
                ui,
                p,
                row_id.with("prog"),
                item.progress(),
                status_color,
                2.5,
                item.status.is_active(),
            );
        });

    let row_hovered = ui.rect_contains_pointer(frame_resp.response.rect);
    ctx.data_mut(|d| d.insert_temp(row_id.with("hovered"), row_hovered));
    action
}

fn queue_row(
    ui: &mut egui::Ui,
    p: &Palette,
    index: usize,
    item: &UploadItem,
    can_up: bool,
    can_down: bool,
) -> Option<RowAction> {
    let mut action = None;
    let ctx = ui.ctx().clone();
    let row_id = Id::unique(("queue-row", item.id));
    let prev_hover = ctx
        .data(|d| d.get_temp::<bool>(row_id.with("hovered")))
        .unwrap_or(false);
    let hover_t = motion::transition_bool(
        &ctx,
        row_id.with("hover_t"),
        prev_hover,
        0.13,
        Curve::EaseOutStrong,
    );

    let base_fill = if item.status.is_active() {
        motion::lerp_color(p.card, p.accent_soft, 0.72)
    } else {
        p.card
    };
    let fill = motion::lerp_color(base_fill, p.card_hover, hover_t);
    let base_stroke = if item.status.is_active() {
        motion::with_alpha(p.accent, if p.dark { 0.45 } else { 0.30 })
    } else if item.status == ItemStatus::Failed {
        motion::with_alpha(p.danger, 0.45)
    } else {
        p.stroke
    };
    let stroke_color = motion::lerp_color(base_stroke, p.stroke_strong, hover_t * 0.6);

    let frame_resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.horizontal(|ui| {
                let (index_rect, _) = ui.allocate_exact_size(vec2(22.0, 42.0), Sense::hover());
                ui.painter().text(
                    index_rect.center(),
                    Align2::CENTER_CENTER,
                    format!("{:02}", index + 1),
                    theme::tabular(10.5),
                    if item.status.is_active() {
                        p.accent
                    } else {
                        p.faint
                    },
                );

                let color = kind_color(item.kind, p);
                let (icon_rect, icon_response) =
                    ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
                ui.painter().rect_filled(
                    icon_rect,
                    CornerRadius::same(9),
                    color.gamma_multiply(0.13),
                );
                ui.painter().rect_stroke(
                    icon_rect,
                    CornerRadius::same(9),
                    Stroke::new(1.0, color.gamma_multiply(0.24)),
                    StrokeKind::Inside,
                );
                icons::paint(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), Vec2::splat(19.0)),
                    kind_icon(item.kind),
                    color,
                    1.6,
                );
                if icon_response.clicked() {
                    action = Some(RowAction::Reveal);
                }
                icon_response.on_hover_text("Show in Explorer");

                let reserved_w = match item.status {
                    ItemStatus::Pending | ItemStatus::RateLimited => 182.0,
                    _ => 136.0,
                };
                let text_width = (ui.available_width() - reserved_w).max(120.0);
                ui.allocate_ui_with_layout(
                    vec2(text_width, 42.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        let name = ui.add(
                            egui::Label::new(
                                RichText::new(&item.file_name)
                                    .font(theme::semibold(13.0))
                                    .color(p.text),
                            )
                            .truncate(),
                        );
                        name.on_hover_text(item.path.display().to_string());

                        let status_color = status_color(item.status, p);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            ui.label(
                                RichText::new(item.status.label())
                                    .font(theme::semibold(10.5))
                                    .color(status_color),
                            );
                            ui.label(RichText::new("·").size(10.5).color(p.faint));
                            let mut details = format!(
                                "{} · {}",
                                transfer_bytes_summary(
                                    item.uploaded,
                                    item.size,
                                    item.status == ItemStatus::Completed,
                                ),
                                item.kind.label(),
                            );
                            if item.status.is_active() {
                                if item.speed_bps > 1.0 {
                                    details
                                        .push_str(&format!(" · {}", format_speed(item.speed_bps)));
                                }
                                if let Some(eta) = item.eta_seconds() {
                                    details.push_str(&format!(" · {}", format_eta(eta)));
                                }
                            } else if item.status == ItemStatus::RateLimited {
                                details.push_str(" · resumes automatically");
                            } else if item.status == ItemStatus::Waiting {
                                details.push_str(" · auto-resume armed");
                            } else if item.status == ItemStatus::Paused && item.uploaded > 0 {
                                details.push_str(" · resume saved");
                            } else if item.status == ItemStatus::Completed {
                                details.push_str(" · delivered");
                            }
                            ui.add(
                                egui::Label::new(RichText::new(details).size(10.5).color(p.muted))
                                    .truncate(),
                            );
                        });
                        widgets::progress_smooth(
                            ui,
                            p,
                            row_id.with("prog"),
                            item.progress(),
                            status_color,
                            4.0,
                            item.status.is_active(),
                        );
                    },
                );

                let secondary_tint = motion::lerp_color(p.faint, p.muted, hover_t);
                let pct_text = format_percent_label(
                    item.uploaded,
                    item.size,
                    item.status == ItemStatus::Completed,
                );
                let pct_color = status_color(item.status, p);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if widgets::icon_button_enabled(
                        ui,
                        p,
                        Icon::Trash,
                        "Remove from queue",
                        true,
                        secondary_tint,
                    )
                    .clicked()
                    {
                        action = Some(RowAction::Remove);
                    }
                    let can_edit_caption = !matches!(
                        item.status,
                        ItemStatus::Completed | ItemStatus::Uploading | ItemStatus::Sending
                    );
                    if widgets::icon_button_enabled(
                        ui,
                        p,
                        Icon::Edit,
                        if can_edit_caption {
                            "Edit caption"
                        } else {
                            "Caption cannot be edited while uploading or after delivery"
                        },
                        can_edit_caption,
                        secondary_tint,
                    )
                    .clicked()
                    {
                        action = Some(RowAction::EditCaption);
                    }
                    match item.status {
                        ItemStatus::Completed => {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Folder,
                                "Show in Explorer",
                                true,
                                secondary_tint,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Reveal);
                            }
                        }
                        ItemStatus::Paused => {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Play,
                                "Resume this file",
                                true,
                                p.success,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Resume);
                            }
                        }
                        ItemStatus::Waiting => {}
                        ItemStatus::Failed => {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Retry,
                                "Retry this file",
                                true,
                                p.warning,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Retry);
                            }
                        }
                        ItemStatus::Pending | ItemStatus::RateLimited => {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Pause,
                                "Hold this file",
                                true,
                                p.muted,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Pause);
                            }
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::ArrowDown,
                                "Move down",
                                can_down,
                                secondary_tint,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Down);
                            }
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::ArrowUp,
                                "Move up",
                                can_up,
                                secondary_tint,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Up);
                            }
                        }
                        ItemStatus::Uploading | ItemStatus::Sending => {
                            if widgets::icon_button_enabled(
                                ui,
                                p,
                                Icon::Pause,
                                "Pause after current chunk",
                                true,
                                p.accent,
                            )
                            .clicked()
                            {
                                action = Some(RowAction::Pause);
                            }
                        }
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(pct_text)
                            .font(theme::tabular(11.5))
                            .color(pct_color),
                    );
                });
            });
            if let Some(error) = &item.error {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    icons::paint(ui.painter(), rect, Icon::Alert, p.danger, 1.3);
                    ui.add(
                        egui::Label::new(
                            RichText::new(truncate(error, 110))
                                .size(10.5)
                                .color(p.danger),
                        )
                        .truncate(),
                    )
                    .on_hover_text(error);
                });
            }
        });

    let row_hovered = ui.rect_contains_pointer(frame_resp.response.rect);
    ctx.data_mut(|d| d.insert_temp(row_id.with("hovered"), row_hovered));
    action
}

fn topic_row(
    ui: &mut egui::Ui,
    p: &Palette,
    topic: &uploader_engine::TopicSummary,
    selected: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let ctx = ui.ctx();
    let sel_t = motion::transition_bool(
        ctx,
        response.id.with("sel"),
        selected,
        0.15,
        Curve::EaseOutStrong,
    );
    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        response.hovered(),
        0.12,
        Curve::EaseOutStrong,
    );
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.09,
        Curve::EaseOutStrong,
    );

    let draw_rect = motion::scale_rect(rect, 1.0 - 0.02 * press_t);
    let painter = ui.painter();
    let hover_bg = motion::lerp_color(Color32::TRANSPARENT, p.card_hover, hover_t);
    let bg = motion::lerp_color(hover_bg, p.accent_soft, sel_t);
    if bg.a() > 0 {
        painter.rect_filled(draw_rect, CornerRadius::same(7), bg);
    }
    let text_color = motion::lerp_color(p.text, p.accent, sel_t);
    painter.text(
        pos2(draw_rect.left() + 9.0, draw_rect.center().y),
        Align2::LEFT_CENTER,
        format!("#  {}", topic.title),
        TextStyle::Body.resolve(ui.style()),
        text_color,
    );
    if topic.closed {
        icons::paint(
            painter,
            egui::Rect::from_center_size(
                pos2(draw_rect.right() - 14.0, draw_rect.center().y),
                Vec2::splat(12.0),
            ),
            Icon::Lock,
            p.faint,
            1.2,
        );
    }
    response.clicked()
}

fn help_bullet(ui: &mut egui::Ui, p: &Palette, icon: Icon, text: &str) {
    ui.horizontal(|ui| {
        widgets::icon(ui, p, icon, 15.0, p.accent);
        ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.muted)).wrap());
    });
    ui.add_space(5.0);
}

fn format_date_short(unix_secs: i32) -> String {
    if unix_secs <= 0 {
        return "—".into();
    }
    let days = (unix_secs as i64).div_euclid(86_400);
    // Civil date from Unix days (Howard Hinnant algorithm)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}

fn files_word(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn kind_icon(kind: uploader_engine::MediaKind) -> Icon {
    use uploader_engine::MediaKind;
    match kind {
        MediaKind::Image => Icon::Image,
        MediaKind::Video => Icon::Video,
        MediaKind::Audio => Icon::Audio,
        MediaKind::Document => Icon::File,
    }
}

fn kind_color(kind: uploader_engine::MediaKind, p: &Palette) -> Color32 {
    use uploader_engine::MediaKind;
    match kind {
        MediaKind::Image => p.info,
        MediaKind::Video => Color32::from_rgb(0x8E, 0x82, 0xF0),
        MediaKind::Audio => {
            if p.dark {
                p.success
            } else {
                Color32::from_rgb(0x0E, 0x94, 0xB4)
            }
        }
        MediaKind::Document => p.muted,
    }
}

fn clear_text_edit_state(ctx: &egui::Context, id: Id) {
    egui::text_edit::TextEditState::default().store(ctx, id);
}

fn open_safe_directory(path: PathBuf) {
    std::thread::spawn(move || {
        if uploader_engine::is_safe_local_directory(&path) {
            let _ = open::that(path);
        }
    });
}

fn to_win_backdrop(_mode: PersistedBackdrop) -> WinBackdrop {
    WinBackdrop::AppGlass
}

fn to_persisted_backdrop(_mode: WinBackdrop) -> PersistedBackdrop {
    PersistedBackdrop::AppGlass
}

fn status_color(status: ItemStatus, p: &Palette) -> Color32 {
    match status {
        ItemStatus::Pending => p.muted,
        ItemStatus::Uploading | ItemStatus::Sending => p.accent,
        ItemStatus::Paused => p.warning,
        ItemStatus::Waiting => p.warning,
        ItemStatus::RateLimited => p.warning,
        ItemStatus::Completed => p.success,
        ItemStatus::Failed => p.danger,
    }
}

fn sidebar_max_width(available_w: f32, win_w: f32) -> f32 {
    if win_w < 500.0 {
        480.0
    } else {
        (available_w - MIN_CENTER_WIDTH).clamp(320.0, 560.0)
    }
}

fn resolve_responsive_toggle(
    opening_inspector: bool,
    inspector_currently_visible: bool,
    sidebar_open: &mut bool,
    inspector_open: &mut bool,
    sidebar_width: f32,
    available_w: f32,
) {
    let needs_single_drawer = available_w < sidebar_width + INSPECTOR_WIDTH + MIN_CENTER_WIDTH;
    if opening_inspector {
        let want_open = !inspector_currently_visible;
        *inspector_open = want_open;
        if want_open && *sidebar_open && needs_single_drawer {
            *sidebar_open = false;
        }
    } else {
        *sidebar_open = true;
        if *inspector_open && needs_single_drawer {
            *inspector_open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_backdrop_prefs_round_trip() {
        assert_eq!(WinBackdrop::default(), WinBackdrop::AppGlass);
        for mode in WinBackdrop::ALL {
            assert_eq!(to_win_backdrop(to_persisted_backdrop(mode)), mode);
        }
        assert_eq!(
            to_win_backdrop(PersistedBackdrop::Legacy),
            WinBackdrop::AppGlass
        );
    }

    #[test]
    fn sidebar_tabs_keep_requested_order_and_labels() {
        let labels: Vec<_> = SidebarTab::ALL.into_iter().map(SidebarTab::label).collect();
        assert_eq!(labels, vec!["Contacts", "Messages", "Settings", "Profile"]);
    }

    #[test]
    fn chat_matches_respects_folders_filters_and_search() {
        let chat = ChatSummary {
            id: 100,
            title: "Rust Builders".into(),
            username: Some("rust_builders".into()),
            kind: ChatKind::Group,
            forum: false,
            created_by_me: false,
            archived: false,
            unread_count: 3,
            muted: false,
        };
        assert!(!chat_matches(&chat, ChatFilter::All, false, None, ""));
        assert!(chat_matches(&chat, ChatFilter::All, true, None, ""));
        assert!(chat_matches(
            &chat,
            ChatFilter::Groups,
            true,
            Some(&[100]),
            ""
        ));
        assert!(!chat_matches(
            &chat,
            ChatFilter::Channels,
            true,
            Some(&[100]),
            ""
        ));
        assert!(!chat_matches(
            &chat,
            ChatFilter::All,
            true,
            Some(&[200]),
            ""
        ));
        assert!(chat_matches(&chat, ChatFilter::All, false, None, "rust"));

        let saved = ChatSummary {
            id: 1,
            title: "Saved Messages".into(),
            username: None,
            kind: ChatKind::Saved,
            forum: false,
            created_by_me: true,
            archived: false,
            unread_count: 0,
            muted: false,
        };
        assert!(chat_matches(&saved, ChatFilter::All, false, None, ""));
    }

    #[test]
    fn responsive_pane_toggle_swaps_only_on_narrow_widths() {
        // Even if `inspector_open` was saved `true` at wide width and is hidden
        // by narrowing, clicking the gear when `show_inspector == false` must
        // collapse the sidebar and surface the inspector instead of toggling it off.
        let mut sidebar_open = true;
        let mut inspector_open = true;
        let narrow_w = 1000.0 - 82.0;
        resolve_responsive_toggle(
            true,
            false,
            &mut sidebar_open,
            &mut inspector_open,
            334.0,
            narrow_w,
        );
        assert!(inspector_open);
        assert!(!sidebar_open);

        // Clicking gear while visible closes the inspector cleanly.
        resolve_responsive_toggle(
            true,
            true,
            &mut sidebar_open,
            &mut inspector_open,
            334.0,
            narrow_w,
        );
        assert!(!inspector_open);
        assert!(!sidebar_open);

        // Opening inspector again, then opening sidebar swaps cleanly.
        resolve_responsive_toggle(
            true,
            false,
            &mut sidebar_open,
            &mut inspector_open,
            334.0,
            narrow_w,
        );
        resolve_responsive_toggle(
            false,
            true,
            &mut sidebar_open,
            &mut inspector_open,
            334.0,
            narrow_w,
        );
        assert!(sidebar_open);
        assert!(!inspector_open);

        let wide_w = 1280.0 - 82.0;
        resolve_responsive_toggle(
            true,
            false,
            &mut sidebar_open,
            &mut inspector_open,
            334.0,
            wide_w,
        );
        assert!(sidebar_open);
        assert!(inspector_open);
    }

    #[test]
    fn progress_labels_format_bytes_and_percentages() {
        assert_eq!(format_percent_label(0, 0, false), "0%");
        assert_eq!(format_percent_label(0, 0, true), "100%");
        assert_eq!(format_percent_label(1, 1024 * 1024, false), "<0.1%");
        assert_eq!(format_percent_label(5 * 1024, 1024 * 1024, false), "0.5%");
        assert_eq!(format_percent_label(256 * 1024, 1024 * 1024, false), "25%");
        assert_eq!(
            format_percent_label(2 * 1024 * 1024, 1024 * 1024, false),
            "100%"
        );
        assert_eq!(
            transfer_bytes_summary(512 * 1024, 1024 * 1024, false),
            "512.00 KB / 1.00 MB"
        );
        assert_eq!(
            transfer_bytes_summary(512 * 1024, 1024 * 1024, true),
            "1.00 MB / 1.00 MB"
        );
    }

    #[test]
    fn sidebar_max_width_allows_expansion_even_at_medium_window_widths() {
        let max_w = sidebar_max_width(1100.0 - FOLDER_RAIL_WIDTH, 1100.0);
        assert!(
            max_w >= 500.0,
            "sidebar should be freely resizable wider, got max={max_w}"
        );
    }

    #[test]
    fn download_popup_tracks_active_batches_and_auto_dismisses_on_completion() {
        let now = Instant::now();
        let make_item = |id: u64, status: DownloadStatus| DownloadItem {
            id,
            chat_id: 1,
            message_id: id as i32,
            file_name: format!("file_{id}.mp4"),
            dest_path: PathBuf::from(format!("file_{id}.mp4")),
            part_path: None,
            size: 1024,
            kind: uploader_engine::MediaKind::Video,
            status,
            downloaded: if status == DownloadStatus::Completed {
                1024
            } else {
                256
            },
            speed_bps: 0.0,
            error: None,
        };

        // Historical completed downloads never pop up on startup.
        let mut popup = DownloadPopupState::default();
        let historical = vec![make_item(1, DownloadStatus::Completed)];
        popup.sync(&historical, now);
        assert!(!popup.is_open(now));

        // Clicking Download / adding a new Downloading item opens the popup.
        popup.note_requested(None, &historical, now);
        let batch = vec![
            make_item(1, DownloadStatus::Completed),
            make_item(2, DownloadStatus::Downloading),
            make_item(3, DownloadStatus::Queued),
        ];
        popup.sync(&batch, now + Duration::from_millis(50));
        assert!(popup.is_open(now + Duration::from_millis(50)));
        assert_eq!(popup.tracked_ids, vec![2, 3]);

        // Completing 1 of 2 items keeps the popup visible while the other finishes.
        let partial = vec![
            make_item(1, DownloadStatus::Completed),
            make_item(2, DownloadStatus::Completed),
            make_item(3, DownloadStatus::Downloading),
        ];
        popup.sync(&partial, now + Duration::from_millis(300));
        assert!(popup.is_open(now + Duration::from_millis(300)));
        assert!(popup.dismiss_at.is_none());

        // Once all tracked items finish, dismiss timer arms and auto-hides after linger.
        let done = vec![
            make_item(1, DownloadStatus::Completed),
            make_item(2, DownloadStatus::Completed),
            make_item(3, DownloadStatus::Completed),
        ];
        popup.sync(&done, now + Duration::from_millis(500));
        assert!(popup.is_open(now + Duration::from_millis(600)));
        assert!(!popup.is_open(now + Duration::from_millis(1600)));

        // Triggering a fresh download reopens cleanly.
        popup.settle_closed();
        popup.note_requested(None, &done, now + Duration::from_secs(2));
        let next_batch = vec![
            make_item(1, DownloadStatus::Completed),
            make_item(2, DownloadStatus::Completed),
            make_item(3, DownloadStatus::Completed),
            make_item(4, DownloadStatus::Downloading),
        ];
        popup.sync(&next_batch, now + Duration::from_secs(2));
        assert!(popup.is_open(now + Duration::from_secs(2)));
        assert_eq!(popup.tracked_ids, vec![4]);

        // Manual close preserves tracked_ids for smooth closing animation, and once
        // settled closed, active batch IDs stay suppressed until a new download starts.
        let t_close = now + Duration::from_secs(3);
        popup.dismiss_now(t_close);
        assert!(!popup.is_open(t_close));
        assert_eq!(popup.tracked_ids, vec![4]);
        popup.sync(&next_batch, t_close + Duration::from_millis(50));
        assert!(!popup.is_open(t_close + Duration::from_millis(50)));
        popup.settle_closed();
        popup.sync(&next_batch, t_close + Duration::from_millis(300));
        assert!(!popup.is_open(t_close + Duration::from_millis(300)));

        // Triggering a new download clears manual dismiss and reopens.
        popup.note_requested(None, &next_batch, t_close + Duration::from_millis(100));
        let batch_5 = vec![
            make_item(1, DownloadStatus::Completed),
            make_item(2, DownloadStatus::Completed),
            make_item(3, DownloadStatus::Completed),
            make_item(4, DownloadStatus::Downloading),
            make_item(5, DownloadStatus::Queued),
        ];
        popup.sync(&batch_5, t_close + Duration::from_millis(120));
        assert!(popup.is_open(t_close + Duration::from_millis(120)));
        assert_eq!(popup.tracked_ids, vec![4, 5]);
    }
}
