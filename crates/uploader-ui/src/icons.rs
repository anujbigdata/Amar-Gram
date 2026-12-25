//! Premium Phosphor vector icon set (Regular + Fill weights).
#![forbid(unsafe_code)]

use egui::{Color32, FontFamily, FontId, Painter, Pos2, Rect, Vec2};
use egui_phosphor::variants::regular as codepoints;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Send,
    Folder,
    FolderPlus,
    Plus,
    Search,
    Refresh,
    Pause,
    Play,
    Stop,
    Retry,
    Trash,
    Check,
    X,
    Settings,
    Sun,
    Moon,
    Logout,
    File,
    Image,
    Video,
    Audio,
    Users,
    Channel,
    Bookmark,
    ChevronDown,
    ChevronUp,
    ArrowUp,
    ArrowDown,
    Info,
    Lock,
    Sparkles,
    Upload,
    Download,
    External,
    Grip,
    CheckCircle,
    Alert,
    Clock,
    Wifi,
    WifiOff,
    Eye,
    EyeOff,
    Layers,
    Edit,
    Camera,
    Sidebar,
    Chats,
    ChatBubble,
    Contact,
    Call,
    Sliders,
    Compose,
    ChevronRight,
    User,
    Bot,
    Unread,
    Briefcase,
    Book,
    Star,
    Home,
    Music,
    Game,
    VideoCall,
    CallIncoming,
    CallOutgoing,
    CallMissed,
}

/// Maps an engine folder category to a distinct icon.
pub fn icon_for_folder(kind: uploader_engine::FolderIconKind) -> Icon {
    use uploader_engine::FolderIconKind;
    match kind {
        FolderIconKind::All => Icon::Chats,
        FolderIconKind::Chats => Icon::ChatBubble,
        FolderIconKind::Groups => Icon::Users,
        FolderIconKind::Channels => Icon::Channel,
        FolderIconKind::Bots => Icon::Bot,
        FolderIconKind::Contacts => Icon::User,
        FolderIconKind::Unread | FolderIconKind::Unmuted => Icon::Unread,
        FolderIconKind::Work => Icon::Briefcase,
        FolderIconKind::Study => Icon::Book,
        FolderIconKind::Star => Icon::Star,
        FolderIconKind::Home => Icon::Home,
        FolderIconKind::Music => Icon::Music,
        FolderIconKind::Game => Icon::Game,
        FolderIconKind::Custom => Icon::Folder,
    }
}

fn glyph_for(icon: Icon) -> &'static str {
    match icon {
        Icon::Send => codepoints::PAPER_PLANE_TILT,
        Icon::Folder => codepoints::FOLDER_SIMPLE,
        Icon::FolderPlus => codepoints::FOLDER_PLUS,
        Icon::Plus => codepoints::PLUS,
        Icon::Search => codepoints::MAGNIFYING_GLASS,
        Icon::Refresh => codepoints::ARROWS_CLOCKWISE,
        Icon::Pause => codepoints::PAUSE,
        Icon::Play => codepoints::PLAY,
        Icon::Stop => codepoints::STOP,
        Icon::Retry => codepoints::ARROW_COUNTER_CLOCKWISE,
        Icon::Trash => codepoints::TRASH,
        Icon::Check => codepoints::CHECK,
        Icon::X => codepoints::X,
        Icon::Settings => codepoints::GEAR_SIX,
        Icon::Sun => codepoints::SUN,
        Icon::Moon => codepoints::MOON,
        Icon::Logout => codepoints::SIGN_OUT,
        Icon::File => codepoints::FILE,
        Icon::Image => codepoints::IMAGE,
        Icon::Video => codepoints::FILM_STRIP,
        Icon::Audio => codepoints::MUSIC_NOTE,
        Icon::Users => codepoints::USERS_THREE,
        Icon::Channel => codepoints::BROADCAST,
        Icon::Bookmark => codepoints::BOOKMARK_SIMPLE,
        Icon::ChevronDown => codepoints::CARET_DOWN,
        Icon::ChevronUp => codepoints::CARET_UP,
        Icon::ChevronRight => codepoints::CARET_RIGHT,
        Icon::ArrowUp => codepoints::ARROW_UP,
        Icon::ArrowDown => codepoints::ARROW_DOWN,
        Icon::Info => codepoints::INFO,
        Icon::Lock => codepoints::LOCK,
        Icon::Sparkles => codepoints::SPARKLE,
        Icon::Upload => codepoints::UPLOAD_SIMPLE,
        Icon::Download => codepoints::DOWNLOAD_SIMPLE,
        Icon::External => codepoints::ARROW_SQUARE_OUT,
        Icon::Grip => codepoints::DOTS_SIX_VERTICAL,
        Icon::CheckCircle => codepoints::CHECK_CIRCLE,
        Icon::Alert => codepoints::WARNING_CIRCLE,
        Icon::Clock => codepoints::CLOCK,
        Icon::Wifi => codepoints::WIFI_HIGH,
        Icon::WifiOff => codepoints::WIFI_SLASH,
        Icon::Eye => codepoints::EYE,
        Icon::EyeOff => codepoints::EYE_SLASH,
        Icon::Layers => codepoints::STACK,
        Icon::Edit => codepoints::PENCIL_SIMPLE,
        Icon::Camera => codepoints::CAMERA_PLUS,
        Icon::Sidebar => codepoints::SIDEBAR_SIMPLE,
        Icon::Chats => codepoints::CHATS_CIRCLE,
        Icon::ChatBubble => codepoints::CHAT_TEARDROP_TEXT,
        Icon::Contact => codepoints::USER_CIRCLE,
        Icon::Call => codepoints::CHAT_CIRCLE_DOTS,
        Icon::Sliders => codepoints::SLIDERS_HORIZONTAL,
        Icon::Compose => codepoints::NOTE_PENCIL,
        Icon::User => codepoints::USER,
        Icon::Bot => codepoints::ROBOT,
        Icon::Unread => codepoints::CHAT_CIRCLE_DOTS,
        Icon::Briefcase => codepoints::BRIEFCASE,
        Icon::Book => codepoints::GRADUATION_CAP,
        Icon::Star => codepoints::STAR,
        Icon::Home => codepoints::HOUSE,
        Icon::Music => codepoints::MUSIC_NOTES,
        Icon::Game => codepoints::GAME_CONTROLLER,
        Icon::VideoCall => codepoints::VIDEO_CAMERA,
        Icon::CallIncoming | Icon::CallOutgoing | Icon::CallMissed => codepoints::CHAT_CIRCLE_DOTS,
    }
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32, _width: f32) {
    paint_weighted(painter, rect, icon, color, false);
}

pub fn paint_weighted(painter: &Painter, rect: Rect, icon: Icon, color: Color32, filled: bool) {
    let family = if filled {
        FontFamily::Name("phosphor-fill".into())
    } else {
        FontFamily::Name("phosphor".into())
    };
    let size = rect.width().min(rect.height()).max(8.0);
    let galley =
        painter.layout_no_wrap(glyph_for(icon).to_owned(), FontId::new(size, family), color);
    painter.galley(rect.center() - galley.size() / 2.0, galley, color);
}

pub fn paint_centered(
    painter: &Painter,
    center: Pos2,
    size: f32,
    icon: Icon,
    color: Color32,
    _width: f32,
) {
    paint_centered_weighted(painter, center, size, icon, color, false);
}

pub fn paint_centered_weighted(
    painter: &Painter,
    center: Pos2,
    size: f32,
    icon: Icon,
    color: Color32,
    filled: bool,
) {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    paint_weighted(painter, rect, icon, color, filled);
}
