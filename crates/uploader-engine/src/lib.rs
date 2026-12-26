//! Headless Telegram uploader engine.
//!
//! The crate owns the Telegram connection, login state machine, chat discovery and
//! the upload queue. It deliberately depends on no GUI crates so it can be tested
//! and reused independently from the Windows front end.
#![forbid(unsafe_code)]

mod config;
mod crypto;
mod download;
mod engine;
mod natural;
mod path_safety;
mod persist;
mod session;
mod types;
mod upload;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

pub use config::{
    ApiConfig, AppPaths, InstanceLock, PersistedBackdrop, UiPrefs, read_json, write_json_atomic,
};
pub use engine::EngineHandle;
pub use natural::{compare_names, sort_paths};
pub use path_safety::{clean_display_text, ensure_safe_local_directory, is_safe_local_directory};
pub use types::{
    AccountAvatar, AccountInfo, AudioFormat, AuthState, CallDirection, CallSummary, ChatFileFilter,
    ChatFolder, ChatKind, ChatSummary, ContactSummary, DownloadItem, DownloadStatus, EngineCommand,
    EngineSnapshot, FolderIconKind, ImageFormat, ItemStatus, NewChatKind, ParseMode,
    RemoteFileSummary, TopicSummary, UploadItem, UploadMode, UploadResumeState, UploadSettings,
    VideoFormat, format_bytes, format_eta, format_speed, normalize_and_validate_username, now_unix,
};
pub use uploader_media::MediaKind;

/// Callback hook used by the engine to wake the GUI.
#[derive(Default)]
pub struct Notifier {
    callback: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    revision: AtomicU64,
}

impl Notifier {
    pub fn set(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *self.callback.lock() = Some(callback);
    }

    pub fn notify(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        let callback = self.callback.lock().clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

/// Starts the engine on the current Tokio runtime and returns its UI handle.
///
/// Must be called from inside a Tokio runtime context (the desktop app builds one
/// on a dedicated thread).
pub fn start(paths: AppPaths) -> EngineHandle {
    engine::start(paths)
}
