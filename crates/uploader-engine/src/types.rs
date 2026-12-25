use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use uploader_media::MediaKind;

/// How an item should be sent to Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UploadMode {
    /// Always send as an uncompressed document (the default).
    #[default]
    Document,
    /// Send images as photos and videos as streamable video, everything else as document.
    Auto,
}

impl UploadMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Document => "Document",
            Self::Auto => "Auto",
        }
    }
}

/// How image files are sent when Delivery Mode is `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ImageFormat {
    #[default]
    Photo,
    Document,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Photo => "Photo (Compressed)",
            Self::Document => "Document (Original)",
        }
    }
}

/// How video files are sent when Delivery Mode is `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoFormat {
    #[default]
    Video,
    RoundNote,
    Document,
}

impl VideoFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Streamable Video",
            Self::RoundNote => "Video Note (Round)",
            Self::Document => "Document (Original)",
        }
    }
}

/// How audio files are sent when Delivery Mode is `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioFormat {
    #[default]
    Audio,
    VoiceNote,
    Document,
}

impl AudioFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Audio => "Music / Audio",
            Self::VoiceNote => "Voice Note",
            Self::Document => "Document (Original)",
        }
    }
}

/// Caption formatting understood by Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ParseMode {
    #[default]
    Plain,
    Html,
    Markdown,
}

impl ParseMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Plain => "Plain",
            Self::Html => "HTML",
            Self::Markdown => "Markdown",
        }
    }
}

/// Stage of the login state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthState {
    Connecting,
    NeedsCredentials,
    LoggedOut,
    AwaitingCode,
    AwaitingPassword { hint: Option<String> },
    Authenticated,
}

impl AuthState {
    pub fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated)
    }
}

/// The signed-in account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInfo {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
    pub phone: Option<String>,
}

/// Decoded square RGBA profile picture for the signed-in user.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountAvatar {
    pub id: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl fmt::Debug for AccountAvatar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountAvatar")
            .field("id", &self.id)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// Trims whitespace and leading `@` then enforces Telegram username format.
/// Empty input clears the public username (`Ok(String::new())`).
pub fn normalize_and_validate_username(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !(5..=32).contains(&trimmed.len()) {
        return Err("Username must be 5 to 32 characters (or leave blank to remove)");
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return Err("Username must start with a letter");
    }
    if bytes[bytes.len() - 1] == b'_' {
        return Err("Username cannot end with an underscore");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err("Use only letters, numbers, and underscores");
    }
    if trimmed.contains("__") {
        return Err("Username cannot contain consecutive underscores");
    }
    Ok(trimmed.to_string())
}

/// Conversation family shown in the destination list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    Saved,
    User,
    Group,
    Channel,
    Community,
}

impl ChatKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Saved => "Saved",
            Self::User => "User",
            Self::Group => "Group",
            Self::Channel => "Channel",
            Self::Community => "Group",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Saved => "SAVED",
            Self::User => "USER",
            Self::Group => "GROUP",
            Self::Channel => "CHANNEL",
            Self::Community => "GROUP",
        }
    }
}

/// One destination in the sidebar.
#[derive(Debug, Clone)]
pub struct ChatSummary {
    /// Namespace-tagged peer key. It is not a bare Telegram ID and must not
    /// be sent to Telegram directly; select the matching peer from the
    /// engine's peer-ref map instead.
    pub id: i64,
    pub title: String,
    pub username: Option<String>,
    pub kind: ChatKind,
    pub forum: bool,
    pub created_by_me: bool,
    pub archived: bool,
    pub unread_count: u32,
    pub muted: bool,
}

impl ChatSummary {
    pub fn subtitle(&self) -> String {
        match self.username.as_deref() {
            Some(username) => format!("@{username} · {}", self.kind.label()),
            None => self.kind.label().to_string(),
        }
    }
}

/// Visual icon category derived from a Telegram dialog folder's filter/emoticon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FolderIconKind {
    #[default]
    Custom,
    All,
    Chats,
    Groups,
    Channels,
    Bots,
    Contacts,
    Unread,
    Unmuted,
    Work,
    Study,
    Star,
    Home,
    Music,
    Game,
}

/// A Telegram chat folder (dialog filter) configured on the user's account.
#[derive(Debug, Clone)]
pub struct ChatFolder {
    pub id: i32,
    pub title: String,
    pub chat_ids: Vec<i64>,
    pub icon: FolderIconKind,
    pub unread_count: u32,
    pub has_unmuted_unread: bool,
}

/// A Telegram contact shown in the Contacts sidebar tab.
#[derive(Debug, Clone)]
pub struct ContactSummary {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
    pub phone: Option<String>,
    pub is_mutual: bool,
    pub is_bot: bool,
    pub online: bool,
    pub status_text: String,
}

/// Direction/outcome of a Telegram voice or video call log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
    Missed,
}

/// One voice or video call entry shown in the Calls sidebar tab.
#[derive(Debug, Clone)]
pub struct CallSummary {
    pub message_id: i32,
    pub peer_id: i64,
    pub peer_name: String,
    pub username: Option<String>,
    pub video: bool,
    pub direction: CallDirection,
    pub duration_secs: Option<u32>,
    pub date_unix: i64,
}

/// A forum topic destination inside a supergroup.
#[derive(Debug, Clone)]
pub struct TopicSummary {
    pub id: i32,
    pub title: String,
    pub closed: bool,
}

/// Filter category for browsing files inside a Telegram chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatFileFilter {
    #[default]
    All,
    Documents,
    Media,
    Audio,
}

impl ChatFileFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Documents => "Documents",
            Self::Media => "Media",
            Self::Audio => "Audio",
        }
    }
}

/// One downloadable file/media item discovered in a Telegram chat.
#[derive(Debug, Clone)]
pub struct RemoteFileSummary {
    pub message_id: i32,
    pub chat_id: i64,
    /// Title of the chat the file was found in. Filled for global search hits,
    /// empty when the summary is already scoped to a single chat.
    pub chat_title: String,
    pub file_name: String,
    pub size: u64,
    pub mime: String,
    pub kind: MediaKind,
    pub caption: String,
    pub date_unix: i32,
}

/// Lifecycle of a queued or active download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    /// Paused automatically because the internet connection dropped.
    Waiting,
    Completed,
    Failed,
}

impl DownloadStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Downloading => "Downloading",
            Self::Paused => "Paused",
            Self::Waiting => "Waiting",
            Self::Completed => "Saved",
            Self::Failed => "Failed",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Downloading)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// One download task managed by the engine.
#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub id: u64,
    pub chat_id: i64,
    pub message_id: i32,
    pub file_name: String,
    pub dest_path: PathBuf,
    pub part_path: Option<PathBuf>,
    pub size: u64,
    pub kind: MediaKind,
    pub status: DownloadStatus,
    pub downloaded: u64,
    pub speed_bps: f64,
    pub error: Option<String>,
}

impl DownloadItem {
    pub fn progress(&self) -> f32 {
        if self.size == 0 {
            return if self.status == DownloadStatus::Completed {
                1.0
            } else {
                0.0
            };
        }
        (self.downloaded as f64 / self.size as f64).clamp(0.0, 1.0) as f32
    }

    pub fn remaining_bytes(&self) -> u64 {
        self.size.saturating_sub(self.downloaded)
    }

    pub fn eta_seconds(&self) -> Option<f64> {
        if self.speed_bps > 1.0 && self.remaining_bytes() > 0 {
            Some(self.remaining_bytes() as f64 / self.speed_bps)
        } else {
            None
        }
    }
}

/// Lifecycle of a queued upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    Pending,
    Uploading,
    Sending,
    Paused,
    /// Paused automatically because the internet connection dropped.
    Waiting,
    RateLimited,
    Completed,
    Failed,
}

impl ItemStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Queued",
            Self::Uploading => "Uploading",
            Self::Sending => "Sending",
            Self::Paused => "Paused",
            Self::Waiting => "Waiting",
            Self::RateLimited => "Flood wait",
            Self::Completed => "Sent",
            Self::Failed => "Failed",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Uploading | Self::Sending)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// Persisted chunk checkpoint for resumable Telegram uploads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadResumeState {
    pub file_id: i64,
    pub part_size: u32,
    pub total_parts: i32,
    pub completed_bitmap: Vec<u64>,
    pub is_big: bool,
    pub md5_hex: Option<String>,
    pub started_at: u64,
}

impl UploadResumeState {
    /// Conservative age limit (< Telegram's ~24h temp-part cache lifetime).
    pub const MAX_AGE_SECS: u64 = 20 * 60 * 60;

    pub fn new(
        file_id: i64,
        part_size: u32,
        total_parts: i32,
        is_big: bool,
        md5_hex: Option<String>,
        started_at: u64,
    ) -> Self {
        let words = (total_parts.max(0) as usize).div_ceil(64);
        Self {
            file_id,
            part_size,
            total_parts,
            completed_bitmap: vec![0; words],
            is_big,
            md5_hex,
            started_at,
        }
    }

    pub fn is_valid_for(&self, file_size: u64, part_size: u32, now: u64) -> bool {
        if self.file_id == 0 || self.part_size != part_size || self.total_parts <= 0 {
            return false;
        }
        let expected_parts = file_size.div_ceil(u64::from(part_size));
        if expected_parts != self.total_parts as u64 {
            return false;
        }
        let expected_words = (self.total_parts as usize).div_ceil(64);
        if self.completed_bitmap.len() != expected_words {
            return false;
        }
        if !self.is_big && self.md5_hex.as_ref().is_none_or(|h| h.len() != 32) {
            return false;
        }
        now.saturating_sub(self.started_at) < Self::MAX_AGE_SECS
    }

    pub fn is_part_done(&self, part: i32) -> bool {
        if part < 0 || part >= self.total_parts {
            return false;
        }
        let idx = part as usize;
        let word = idx / 64;
        let bit = idx % 64;
        self.completed_bitmap
            .get(word)
            .is_some_and(|w| (w & (1u64 << bit)) != 0)
    }

    pub fn mark_part_done(&mut self, part: i32) {
        if part < 0 || part >= self.total_parts {
            return;
        }
        let idx = part as usize;
        let word = idx / 64;
        let bit = idx % 64;
        if let Some(slot) = self.completed_bitmap.get_mut(word) {
            *slot |= 1u64 << bit;
        }
    }

    pub fn part_byte_len(&self, part: i32, file_size: u64) -> u64 {
        if part < 0 || part >= self.total_parts || file_size == 0 {
            return 0;
        }
        let p = part as u64;
        let ps = u64::from(self.part_size);
        let offset = p.saturating_mul(ps);
        file_size.saturating_sub(offset).min(ps)
    }

    pub fn uploaded_bytes(&self, file_size: u64) -> u64 {
        let mut total = 0u64;
        for part in 0..self.total_parts {
            if self.is_part_done(part) {
                total = total.saturating_add(self.part_byte_len(part, file_size));
            }
        }
        total.min(file_size)
    }
}

/// A single file waiting to be uploaded.
#[derive(Debug, Clone)]
pub struct UploadItem {
    pub id: u64,
    pub path: PathBuf,
    pub(crate) canonical_path: Option<PathBuf>,
    pub file_name: String,
    pub size: u64,
    pub mime: String,
    pub kind: MediaKind,
    pub mode: UploadMode,
    pub caption: String,
    pub status: ItemStatus,
    pub uploaded: u64,
    pub speed_bps: f64,
    pub error: Option<String>,
    pub retry_at: Option<u64>,
    pub message_id: Option<i32>,
    pub resume: Option<UploadResumeState>,
}

impl UploadItem {
    pub fn progress(&self) -> f32 {
        if self.size == 0 {
            return 0.0;
        }
        (self.uploaded as f64 / self.size as f64).clamp(0.0, 1.0) as f32
    }

    pub fn remaining_bytes(&self) -> u64 {
        self.size.saturating_sub(self.uploaded)
    }

    pub fn eta_seconds(&self) -> Option<f64> {
        if self.speed_bps > 1.0 && self.remaining_bytes() > 0 {
            Some(self.remaining_bytes() as f64 / self.speed_bps)
        } else {
            None
        }
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn qa_preview(
        id: u64,
        file_name: impl Into<String>,
        path: PathBuf,
        size: u64,
        mime: impl Into<String>,
        kind: MediaKind,
        status: ItemStatus,
        uploaded: u64,
        speed_bps: f64,
    ) -> Self {
        Self {
            id,
            path,
            canonical_path: None,
            file_name: file_name.into(),
            size,
            mime: mime.into(),
            kind,
            mode: UploadMode::Document,
            caption: String::new(),
            status,
            uploaded,
            speed_bps,
            error: None,
            retry_at: None,
            message_id: None,
            resume: None,
        }
    }
}

/// Upload-wide options edited in the right-hand inspector.
#[derive(Debug, Clone)]
pub struct UploadSettings {
    pub concurrency: usize,
    pub mode: UploadMode,
    pub image_format: ImageFormat,
    pub video_format: VideoFormat,
    pub audio_format: AudioFormat,
    pub caption: String,
    pub parse_mode: ParseMode,
    pub silent: bool,
}

impl Default for UploadSettings {
    fn default() -> Self {
        Self {
            concurrency: 1,
            mode: UploadMode::Document,
            image_format: ImageFormat::Photo,
            video_format: VideoFormat::Video,
            audio_format: AudioFormat::Audio,
            caption: String::new(),
            parse_mode: ParseMode::Plain,
            silent: false,
        }
    }
}

/// Immutable-ish view of the engine, read by the UI every frame.
#[derive(Debug, Clone)]
pub struct EngineSnapshot {
    pub auth: AuthState,
    pub connection: String,
    pub account: Option<AccountInfo>,
    pub account_avatar: Option<AccountAvatar>,
    pub profile_updating: bool,
    pub profile_error: Option<String>,
    pub api_id: i32,
    pub api_hash_set: bool,
    pub chats: Vec<ChatSummary>,
    pub folders: Vec<ChatFolder>,
    pub chats_loading: bool,
    pub chats_error: Option<String>,
    pub contacts: Vec<ContactSummary>,
    pub contacts_loading: bool,
    pub contacts_error: Option<String>,
    pub calls: Vec<CallSummary>,
    pub calls_loading: bool,
    pub calls_error: Option<String>,
    /// Namespace-tagged peer key of the selected destination.
    pub selected_chat: Option<i64>,
    pub topics: Vec<TopicSummary>,
    pub topics_loading: bool,
    pub selected_topic: Option<i32>,
    pub chat_files: Vec<RemoteFileSummary>,
    pub chat_files_chat: Option<i64>,
    pub chat_files_topic: Option<i32>,
    pub chat_files_filter: ChatFileFilter,
    pub chat_files_query: String,
    pub chat_files_loading: bool,
    pub chat_files_has_more: bool,
    pub chat_files_error: Option<String>,
    /// Files matching the sidebar search across every chat, group and channel.
    pub global_files: Vec<RemoteFileSummary>,
    pub global_files_query: String,
    pub global_files_loading: bool,
    pub global_files_error: Option<String>,
    pub downloads: Vec<DownloadItem>,
    pub download_dir: PathBuf,
    /// Verified on-disk paths for files already saved (`(chat_id, message_id) -> path`).
    pub saved_files: Arc<HashMap<(i64, i32), PathBuf>>,
    pub queue: Vec<UploadItem>,
    pub settings: UploadSettings,
    pub queue_running: bool,
    /// Whether the last connectivity probe reached the network.
    pub network_online: bool,
    /// Set when uploads were paused automatically after a connection loss.
    pub auto_paused: bool,
    pub auto_pause_reason: Option<String>,
    /// True while a group or channel is being created on Telegram.
    pub creating_chat: bool,
    pub create_chat_done: bool,
    /// Incremented for every create request so the UI can ignore stale results.
    pub create_chat_request: u64,
    pub create_chat_error: Option<String>,
    /// Identifier of the most recently created destination, when known.
    pub created_chat_id: Option<i64>,
    pub aggregate_speed: f64,
    pub uploaded_bytes: u64,
    pub total_bytes: u64,
    pub notice: Option<String>,
    pub notice_is_error: bool,
    pub notice_seq: u64,
    pub last_error: Option<String>,
}

impl Default for EngineSnapshot {
    fn default() -> Self {
        Self {
            auth: AuthState::Connecting,
            connection: "Starting".into(),
            account: None,
            account_avatar: None,
            profile_updating: false,
            profile_error: None,
            api_id: 0,
            api_hash_set: false,
            chats: Vec::new(),
            folders: Vec::new(),
            chats_loading: false,
            chats_error: None,
            contacts: Vec::new(),
            contacts_loading: false,
            contacts_error: None,
            calls: Vec::new(),
            calls_loading: false,
            calls_error: None,
            selected_chat: None,
            topics: Vec::new(),
            topics_loading: false,
            selected_topic: None,
            chat_files: Vec::new(),
            chat_files_chat: None,
            chat_files_topic: None,
            chat_files_filter: ChatFileFilter::All,
            chat_files_query: String::new(),
            chat_files_loading: false,
            chat_files_has_more: false,
            chat_files_error: None,
            global_files: Vec::new(),
            global_files_query: String::new(),
            global_files_loading: false,
            global_files_error: None,
            downloads: Vec::new(),
            download_dir: default_download_dir(),
            saved_files: Arc::new(HashMap::new()),
            queue: Vec::new(),
            settings: UploadSettings::default(),
            queue_running: false,
            network_online: true,
            auto_paused: false,
            auto_pause_reason: None,
            creating_chat: false,
            create_chat_done: false,
            create_chat_request: 0,
            create_chat_error: None,
            created_chat_id: None,
            aggregate_speed: 0.0,
            uploaded_bytes: 0,
            total_bytes: 0,
            notice: None,
            notice_is_error: false,
            notice_seq: 0,
            last_error: None,
        }
    }
}

impl EngineSnapshot {
    pub(crate) fn set_notice(&mut self, message: impl Into<String>, is_error: bool) {
        self.notice = Some(message.into());
        self.notice_is_error = is_error;
        self.notice_seq = self.notice_seq.wrapping_add(1);
    }

    pub(crate) fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_is_error = false;
    }
}

pub fn default_download_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(|p| p.join("Amar Gram")))
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join("Downloads").join("Amar Gram"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("AmarGramDownloads"))
}

impl EngineSnapshot {
    pub fn selected_chat(&self) -> Option<&ChatSummary> {
        let id = self.selected_chat?;
        self.chats.iter().find(|chat| chat.id == id)
    }

    pub fn queued_count(&self) -> usize {
        self.queue
            .iter()
            .filter(|item| !item.status.is_finished())
            .count()
    }

    pub fn completed_count(&self) -> usize {
        self.queue
            .iter()
            .filter(|item| item.status == ItemStatus::Completed)
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.queue
            .iter()
            .filter(|item| item.status == ItemStatus::Failed)
            .count()
    }

    pub fn paused_count(&self) -> usize {
        self.queue
            .iter()
            .filter(|item| matches!(item.status, ItemStatus::Paused | ItemStatus::Waiting))
            .count()
    }

    pub fn active_count(&self) -> usize {
        self.queue
            .iter()
            .filter(|item| item.status.is_active())
            .count()
    }

    pub fn overall_progress(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.uploaded_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }

    pub fn active_download_count(&self) -> usize {
        self.downloads
            .iter()
            .filter(|item| {
                item.status.is_active()
                    || matches!(
                        item.status,
                        DownloadStatus::Queued | DownloadStatus::Waiting
                    )
            })
            .count()
    }

    pub fn completed_download_count(&self) -> usize {
        self.downloads
            .iter()
            .filter(|item| item.status == DownloadStatus::Completed)
            .count()
    }

    pub fn downloaded_bytes(&self) -> u64 {
        self.downloads
            .iter()
            .map(|d| d.downloaded.min(d.size))
            .sum()
    }

    pub fn download_total_bytes(&self) -> u64 {
        self.downloads.iter().map(|d| d.size).sum()
    }

    pub fn download_speed(&self) -> f64 {
        self.downloads
            .iter()
            .filter(|item| item.status.is_active())
            .map(|item| item.speed_bps)
            .sum()
    }

    pub fn overall_download_progress(&self) -> f32 {
        let total = self.download_total_bytes();
        if total == 0 {
            return 0.0;
        }
        let done = self.downloaded_bytes();
        (done as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

/// The destination type requested from the create-chat dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewChatKind {
    Group,
    Channel,
}

impl NewChatKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Group => "Group",
            Self::Channel => "Channel",
        }
    }
}

/// Commands accepted by the headless engine.
#[derive(Clone)]
pub enum EngineCommand {
    ConfigureApi {
        api_id: i32,
        api_hash: String,
    },
    RequestLoginCode {
        phone: String,
    },
    SubmitLoginCode {
        code: String,
    },
    SubmitTwoFactorPassword {
        password: String,
    },
    Logout,
    UpdateUsername {
        username: String,
    },
    UploadProfilePhoto {
        path: PathBuf,
    },
    RefreshDialogs,
    RefreshContacts,
    RefreshCalls,
    CreateChat {
        kind: NewChatKind,
        title: String,
        about: String,
    },
    SelectTarget {
        /// Namespace-tagged peer key from ChatSummary.id.
        chat_id: i64,
    },
    SelectTopic {
        topic_id: Option<i32>,
    },
    LoadChatFiles {
        chat_id: i64,
        topic_id: Option<i32>,
        filter: ChatFileFilter,
        query: String,
        reset: bool,
    },
    /// Searches files in every chat, group and channel the account can see.
    SearchAllFiles {
        query: String,
        filter: ChatFileFilter,
    },
    DownloadFile {
        chat_id: i64,
        message_id: i32,
    },
    DownloadAllVisibleFiles,
    PauseDownload {
        download_id: u64,
    },
    ResumeDownload {
        download_id: u64,
    },
    RemoveDownload {
        download_id: u64,
    },
    ClearCompletedDownloads,
    SetDownloadDir {
        path: PathBuf,
    },
    EnqueuePaths {
        paths: Vec<PathBuf>,
        mode: UploadMode,
    },
    SetCaption {
        item_id: Option<u64>,
        caption: String,
    },
    SetParseMode {
        parse_mode: ParseMode,
    },
    SetMode {
        item_id: Option<u64>,
        mode: UploadMode,
    },
    SetImageFormat {
        format: ImageFormat,
    },
    SetVideoFormat {
        format: VideoFormat,
    },
    SetAudioFormat {
        format: AudioFormat,
    },
    SetSilent {
        silent: bool,
    },
    SetConcurrency {
        max_concurrent: usize,
    },
    StartQueue,
    PauseAll,
    PauseItem {
        item_id: u64,
    },
    ResumeItem {
        item_id: u64,
    },
    RetryItem {
        item_id: u64,
    },
    RemoveItem {
        item_id: u64,
    },
    ClearCompleted,
    ClearQueue,
    MoveItem {
        item_id: u64,
        delta: i32,
    },
    DismissError,
}

impl fmt::Debug for EngineCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigureApi { api_id, .. } => f
                .debug_struct("ConfigureApi")
                .field("api_id", api_id)
                .field("api_hash", &"<redacted>")
                .finish(),
            Self::RequestLoginCode { .. } => f
                .debug_struct("RequestLoginCode")
                .field("phone", &"<redacted>")
                .finish(),
            Self::SubmitLoginCode { .. } => f
                .debug_struct("SubmitLoginCode")
                .field("code", &"<redacted>")
                .finish(),
            Self::SubmitTwoFactorPassword { .. } => f
                .debug_struct("SubmitTwoFactorPassword")
                .field("password", &"<redacted>")
                .finish(),
            Self::Logout => f.write_str("Logout"),
            Self::UpdateUsername { username } => f
                .debug_struct("UpdateUsername")
                .field("username", username)
                .finish(),
            Self::UploadProfilePhoto { path } => f
                .debug_struct("UploadProfilePhoto")
                .field("path", path)
                .finish(),
            Self::RefreshDialogs => f.write_str("RefreshDialogs"),
            Self::RefreshContacts => f.write_str("RefreshContacts"),
            Self::RefreshCalls => f.write_str("RefreshCalls"),
            Self::CreateChat { kind, title, .. } => f
                .debug_struct("CreateChat")
                .field("kind", kind)
                .field("title", title)
                .finish(),
            Self::SelectTarget { chat_id } => f
                .debug_struct("SelectTarget")
                .field("chat_id", chat_id)
                .finish(),
            Self::SelectTopic { topic_id } => f
                .debug_struct("SelectTopic")
                .field("topic_id", topic_id)
                .finish(),
            Self::LoadChatFiles {
                chat_id,
                topic_id,
                filter,
                query,
                reset,
            } => f
                .debug_struct("LoadChatFiles")
                .field("chat_id", chat_id)
                .field("topic_id", topic_id)
                .field("filter", filter)
                .field("query", query)
                .field("reset", reset)
                .finish(),
            Self::SearchAllFiles { query, filter } => f
                .debug_struct("SearchAllFiles")
                .field("query", query)
                .field("filter", filter)
                .finish(),
            Self::DownloadFile {
                chat_id,
                message_id,
            } => f
                .debug_struct("DownloadFile")
                .field("chat_id", chat_id)
                .field("message_id", message_id)
                .finish(),
            Self::DownloadAllVisibleFiles => f.write_str("DownloadAllVisibleFiles"),
            Self::PauseDownload { download_id } => f
                .debug_struct("PauseDownload")
                .field("download_id", download_id)
                .finish(),
            Self::ResumeDownload { download_id } => f
                .debug_struct("ResumeDownload")
                .field("download_id", download_id)
                .finish(),
            Self::RemoveDownload { download_id } => f
                .debug_struct("RemoveDownload")
                .field("download_id", download_id)
                .finish(),
            Self::ClearCompletedDownloads => f.write_str("ClearCompletedDownloads"),
            Self::SetDownloadDir { path } => f
                .debug_struct("SetDownloadDir")
                .field("path", path)
                .finish(),
            Self::EnqueuePaths { paths, mode } => f
                .debug_struct("EnqueuePaths")
                .field("count", &paths.len())
                .field("mode", mode)
                .finish(),
            Self::SetCaption { item_id, .. } => f
                .debug_struct("SetCaption")
                .field("item_id", item_id)
                .finish(),
            Self::SetParseMode { parse_mode } => f
                .debug_struct("SetParseMode")
                .field("parse_mode", parse_mode)
                .finish(),
            Self::SetMode { item_id, mode } => f
                .debug_struct("SetMode")
                .field("item_id", item_id)
                .field("mode", mode)
                .finish(),
            Self::SetImageFormat { format } => f
                .debug_struct("SetImageFormat")
                .field("format", format)
                .finish(),
            Self::SetVideoFormat { format } => f
                .debug_struct("SetVideoFormat")
                .field("format", format)
                .finish(),
            Self::SetAudioFormat { format } => f
                .debug_struct("SetAudioFormat")
                .field("format", format)
                .finish(),
            Self::SetSilent { silent } => {
                f.debug_struct("SetSilent").field("silent", silent).finish()
            }
            Self::SetConcurrency { max_concurrent } => f
                .debug_struct("SetConcurrency")
                .field("max_concurrent", max_concurrent)
                .finish(),
            Self::StartQueue => f.write_str("StartQueue"),
            Self::PauseAll => f.write_str("PauseAll"),
            Self::PauseItem { item_id } => f
                .debug_struct("PauseItem")
                .field("item_id", item_id)
                .finish(),
            Self::ResumeItem { item_id } => f
                .debug_struct("ResumeItem")
                .field("item_id", item_id)
                .finish(),
            Self::RetryItem { item_id } => f
                .debug_struct("RetryItem")
                .field("item_id", item_id)
                .finish(),
            Self::RemoveItem { item_id } => f
                .debug_struct("RemoveItem")
                .field("item_id", item_id)
                .finish(),
            Self::ClearCompleted => f.write_str("ClearCompleted"),
            Self::ClearQueue => f.write_str("ClearQueue"),
            Self::MoveItem { item_id, delta } => f
                .debug_struct("MoveItem")
                .field("item_id", item_id)
                .field("delta", delta)
                .finish(),
            Self::DismissError => f.write_str("DismissError"),
        }
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub fn format_speed(bytes_per_second: f64) -> String {
    if bytes_per_second <= 1.0 {
        return "—".into();
    }
    format!("{}/s", format_bytes(bytes_per_second as u64))
}

pub fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "—".into();
    }
    let total = seconds.round() as u64;
    if total >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            total / 3600,
            (total % 3600) / 60,
            total % 60
        )
    } else {
        format!("{:02}:{:02}", total / 60, total % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_debug_redacts_credentials_and_secrets() {
        let cmds = [
            EngineCommand::ConfigureApi {
                api_id: 12345,
                api_hash: "super_secret_hash_value_01234567".into(),
            },
            EngineCommand::RequestLoginCode {
                phone: "+15551234567".into(),
            },
            EngineCommand::SubmitLoginCode {
                code: "98765".into(),
            },
            EngineCommand::SubmitTwoFactorPassword {
                password: "my-2fa-password".into(),
            },
        ];
        for cmd in cmds {
            let text = format!("{cmd:?}");
            assert!(!text.contains("super_secret_hash_value"));
            assert!(!text.contains("+15551234567"));
            assert!(!text.contains("98765"));
            assert!(!text.contains("my-2fa-password"));
            assert!(text.contains("<redacted>"));
        }
    }

    #[test]
    fn username_validation_normalizes_and_checks_rules() {
        assert_eq!(
            normalize_and_validate_username("  @alice_1  "),
            Ok("alice_1".into())
        );
        assert_eq!(normalize_and_validate_username("   "), Ok(String::new()));
        assert!(normalize_and_validate_username("@ab").is_err());
        assert!(normalize_and_validate_username("@1alice").is_err());
        assert!(normalize_and_validate_username("@alice_").is_err());
        assert!(normalize_and_validate_username("@al__ice").is_err());
        assert!(normalize_and_validate_username("@bad-name").is_err());
    }
}
