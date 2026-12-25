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

/// Maps an engine folder category to its sidebar rail icon.
/// All user folders below `All Chats` consistently render as folders.
pub fn icon_for_folder(kind: uploader_engine::FolderIconKind) -> Icon {
    use uploader_engine::FolderIconKind;
    match kind {
        FolderIconKind::All => Icon::Chats,
        _ => Icon::Folder,
    }
}

/// Paints an Apple macOS Finder-style two-tone blue folder icon centered at `center`.
pub fn paint_macos_folder(painter: &Painter, center: Pos2, size: f32, active: bool, dark: bool) {
    use egui::{CornerRadius, Stroke, StrokeKind, pos2};

    let w = size;
    let h = size * 0.82;
    let rect = Rect::from_center_size(center, Vec2::new(w, h));

    let (tab_fill, back_fill, crease, pocket_fill, highlight) = match (dark, active) {
        (true, true) => (
            Color32::from_rgb(0x3B, 0xA4, 0xFF),
            Color32::from_rgb(0x23, 0x89, 0xF5),
            Color32::from_rgb(0x14, 0x5D, 0xB8),
            Color32::from_rgb(0x52, 0xB6, 0xFF),
            Color32::from_rgb(0x96, 0xD8, 0xFF),
        ),
        (true, false) => (
            Color32::from_rgb(0x2A, 0x88, 0xEB),
            Color32::from_rgb(0x1D, 0x74, 0xD8),
            Color32::from_rgb(0x11, 0x4E, 0x99),
            Color32::from_rgb(0x39, 0x9D, 0xF8),
            Color32::from_rgb(0x6E, 0xC0, 0xFF),
        ),
        (false, true) => (
            Color32::from_rgb(0x1C, 0x85, 0xF6),
            Color32::from_rgb(0x0E, 0x74, 0xE6),
            Color32::from_rgb(0x0B, 0x4F, 0xA8),
            Color32::from_rgb(0x2E, 0x97, 0xFC),
            Color32::from_rgb(0x7A, 0xC8, 0xFF),
        ),
        (false, false) => (
            Color32::from_rgb(0x32, 0x94, 0xF4),
            Color32::from_rgb(0x1E, 0x7B, 0xDF),
            Color32::from_rgb(0x15, 0x56, 0xA8),
            Color32::from_rgb(0x41, 0xA4, 0xFA),
            Color32::from_rgb(0x78, 0xC5, 0xFF),
        ),
    };

    let tab_rect = Rect::from_min_max(
        rect.left_top(),
        pos2(rect.left() + w * 0.45, rect.top() + h * 0.36),
    );
    painter.rect_filled(
        tab_rect,
        CornerRadius {
            nw: 3,
            ne: 3,
            sw: 0,
            se: 0,
        },
        tab_fill,
    );

    let back_rect = Rect::from_min_max(
        pos2(rect.left(), rect.top() + h * 0.14),
        pos2(rect.right(), rect.bottom() - h * 0.08),
    );
    painter.rect_filled(
        back_rect,
        CornerRadius {
            nw: 2,
            ne: 3,
            sw: 3,
            se: 3,
        },
        back_fill,
    );

    let crease_y = rect.top() + h * 0.28;
    painter.line_segment(
        [
            pos2(rect.left() + 0.5, crease_y),
            pos2(rect.right() - 0.5, crease_y),
        ],
        Stroke::new(1.0, crease),
    );

    let pocket_rect = Rect::from_min_max(
        pos2(rect.left(), rect.top() + h * 0.30),
        rect.right_bottom(),
    );
    painter.rect_filled(
        pocket_rect,
        CornerRadius {
            nw: 3,
            ne: 3,
            sw: 4,
            se: 4,
        },
        pocket_fill,
    );

    let spec_y = pocket_rect.top() + 0.9;
    painter.line_segment(
        [
            pos2(pocket_rect.left() + 2.5, spec_y),
            pos2(pocket_rect.right() - 2.5, spec_y),
        ],
        Stroke::new(1.1, highlight),
    );

    if active {
        painter.rect_stroke(
            pocket_rect,
            CornerRadius {
                nw: 3,
                ne: 3,
                sw: 4,
                se: 4,
            },
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(0xA6, 0xDF, 0xFF, if dark { 145 } else { 190 }),
            ),
            StrokeKind::Inside,
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_folders_never_use_study_cap_and_map_to_folder_icon() {
        use uploader_engine::FolderIconKind;
        assert_eq!(icon_for_folder(FolderIconKind::All), Icon::Chats);
        for kind in [
            FolderIconKind::Study,
            FolderIconKind::Work,
            FolderIconKind::Channels,
            FolderIconKind::Groups,
            FolderIconKind::Unread,
            FolderIconKind::Music,
            FolderIconKind::Game,
            FolderIconKind::Custom,
        ] {
            assert_eq!(icon_for_folder(kind), Icon::Folder);
        }
    }
}
