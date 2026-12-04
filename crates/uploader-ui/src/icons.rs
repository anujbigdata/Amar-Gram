//! Hand-painted vector icon set. No image assets or web fonts are required.
#![forbid(unsafe_code)]

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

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
    Sidebar,
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32, width: f32) {
    let r = rect.shrink(rect.width().min(rect.height()) * 0.17);
    let p = |x: f32, y: f32| pos2(r.min.x + r.width() * x, r.min.y + r.height() * y);
    let stroke = Stroke::new(width, color);
    let line = |points: &[Pos2]| {
        painter.add(Shape::line(points.to_vec(), stroke));
    };
    let closed = |points: &[Pos2]| {
        let mut points = points.to_vec();
        if let Some(first) = points.first().copied() {
            points.push(first);
        }
        painter.add(Shape::line(points, stroke));
    };
    let dot = |center: Pos2, radius: f32| painter.circle_filled(center, radius, color);

    match icon {
        Icon::Send => {
            closed(&[
                p(0.12, 0.52),
                p(0.9, 0.1),
                p(0.64, 0.9),
                p(0.47, 0.57),
                p(0.12, 0.52),
            ]);
            line(&[p(0.47, 0.57), p(0.9, 0.1)]);
        }
        Icon::Folder | Icon::FolderPlus => {
            let points = [
                p(0.1, 0.3),
                p(0.4, 0.3),
                p(0.48, 0.4),
                p(0.9, 0.4),
                p(0.9, 0.82),
                p(0.1, 0.82),
                p(0.1, 0.3),
            ];
            line(&points);
            if icon == Icon::FolderPlus {
                line(&[p(0.5, 0.53), p(0.5, 0.69)]);
                line(&[p(0.42, 0.61), p(0.58, 0.61)]);
            }
        }
        Icon::Plus => {
            line(&[p(0.5, 0.18), p(0.5, 0.82)]);
            line(&[p(0.18, 0.5), p(0.82, 0.5)]);
        }
        Icon::Search => {
            painter.circle_stroke(p(0.44, 0.44), r.width() * 0.28, stroke);
            line(&[p(0.65, 0.65), p(0.88, 0.88)]);
        }
        Icon::Refresh | Icon::Retry => {
            let center = p(0.5, 0.5);
            let radius = r.width() * 0.35;
            let mut points = Vec::new();
            for step in 0..=24 {
                let angle = (step as f32 / 24.0) * std::f32::consts::TAU * 0.78 - 0.4;
                points.push(center + vec2(angle.cos(), angle.sin()) * radius);
            }
            line(&points);
            let tip = points.last().copied().unwrap_or(center);
            line(&[tip, tip + vec2(radius * 0.3, -radius * 0.05)]);
            line(&[tip, tip + vec2(radius * 0.05, radius * 0.32)]);
        }
        Icon::Pause => {
            let w = r.width() * 0.14;
            painter.rect_filled(
                Rect::from_min_size(p(0.3, 0.2), vec2(w, r.height() * 0.6)),
                2,
                color,
            );
            painter.rect_filled(
                Rect::from_min_size(p(0.56, 0.2), vec2(w, r.height() * 0.6)),
                2,
                color,
            );
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![p(0.32, 0.18), p(0.82, 0.5), p(0.32, 0.82)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_min_max(p(0.26, 0.26), p(0.74, 0.74)), 2, color);
        }
        Icon::Trash => {
            line(&[p(0.16, 0.28), p(0.84, 0.28)]);
            line(&[p(0.38, 0.28), p(0.4, 0.16)]);
            line(&[p(0.6, 0.28), p(0.62, 0.16)]);
            line(&[p(0.4, 0.16), p(0.62, 0.16)]);
            line(&[p(0.26, 0.28), p(0.32, 0.86)]);
            line(&[p(0.32, 0.86), p(0.68, 0.86)]);
            line(&[p(0.68, 0.86), p(0.74, 0.28)]);
            line(&[p(0.45, 0.42), p(0.43, 0.72)]);
            line(&[p(0.55, 0.42), p(0.57, 0.72)]);
        }
        Icon::Check => {
            line(&[p(0.16, 0.52), p(0.4, 0.76), p(0.86, 0.24)]);
        }
        Icon::X => {
            line(&[p(0.22, 0.22), p(0.78, 0.78)]);
            line(&[p(0.78, 0.22), p(0.22, 0.78)]);
        }
        Icon::Settings => {
            let center = p(0.5, 0.5);
            painter.circle_stroke(center, r.width() * 0.2, stroke);
            for index in 0..8 {
                let angle = index as f32 / 8.0 * std::f32::consts::TAU;
                let dir = vec2(angle.cos(), angle.sin());
                line(&[
                    center + dir * r.width() * 0.29,
                    center + dir * r.width() * 0.4,
                ]);
            }
        }
        Icon::Sun => {
            painter.circle_filled(p(0.5, 0.5), r.width() * 0.17, stroke.color);
            for index in 0..8 {
                let angle = index as f32 / 8.0 * std::f32::consts::TAU;
                let dir = vec2(angle.cos(), angle.sin());
                line(&[
                    p(0.5, 0.5) + dir * r.width() * 0.28,
                    p(0.5, 0.5) + dir * r.width() * 0.41,
                ]);
            }
        }
        Icon::Moon => {
            let center = p(0.55, 0.5);
            let radius = r.width() * 0.32;
            let mut points = Vec::new();
            for step in 0..=24 {
                let angle = std::f32::consts::PI * 0.28
                    + (step as f32 / 24.0) * std::f32::consts::PI * 1.44;
                points.push(center + vec2(angle.cos(), angle.sin()) * radius);
            }
            line(&points);
            let mut inner = Vec::new();
            for step in 0..=16 {
                let angle =
                    std::f32::consts::PI * 0.35 + (step as f32 / 16.0) * std::f32::consts::PI * 1.3;
                inner.push(p(0.38, 0.5) + vec2(angle.cos(), angle.sin()) * radius * 0.92);
            }
            line(&inner);
        }
        Icon::Logout => {
            line(&[p(0.5, 0.12), p(0.5, 0.5), p(0.5, 0.88)]);
            line(&[p(0.5, 0.5), p(0.86, 0.5)]);
            line(&[p(0.86, 0.5), p(0.7, 0.34)]);
            line(&[p(0.86, 0.5), p(0.7, 0.66)]);
            line(&[p(0.28, 0.22), p(0.16, 0.22), p(0.16, 0.78), p(0.28, 0.78)]);
        }
        Icon::File => {
            line(&[
                p(0.24, 0.1),
                p(0.62, 0.1),
                p(0.78, 0.28),
                p(0.78, 0.9),
                p(0.24, 0.9),
                p(0.24, 0.1),
            ]);
            line(&[p(0.62, 0.1), p(0.62, 0.28), p(0.78, 0.28)]);
            line(&[p(0.33, 0.48), p(0.68, 0.48)]);
            line(&[p(0.33, 0.62), p(0.68, 0.62)]);
            line(&[p(0.33, 0.76), p(0.56, 0.76)]);
        }
        Icon::Image => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.2), p(0.88, 0.8)),
                2,
                stroke,
                StrokeKind::Inside,
            );
            dot(p(0.34, 0.38), r.width() * 0.055);
            line(&[
                p(0.18, 0.72),
                p(0.42, 0.5),
                p(0.62, 0.68),
                p(0.72, 0.58),
                p(0.84, 0.72),
            ]);
        }
        Icon::Video => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.1, 0.26), p(0.68, 0.76)),
                2,
                stroke,
                StrokeKind::Inside,
            );
            painter.add(Shape::convex_polygon(
                vec![p(0.68, 0.4), p(0.9, 0.28), p(0.9, 0.74), p(0.68, 0.62)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Audio => {
            line(&[p(0.4, 0.72), p(0.4, 0.22), p(0.78, 0.14), p(0.78, 0.62)]);
            painter.circle_filled(p(0.32, 0.73), r.width() * 0.1, color);
            painter.circle_filled(p(0.7, 0.63), r.width() * 0.1, color);
        }
        Icon::Users => {
            painter.circle_stroke(p(0.38, 0.34), r.width() * 0.15, stroke);
            painter.circle_stroke(p(0.7, 0.4), r.width() * 0.11, stroke);
            line(&[
                p(0.12, 0.82),
                p(0.15, 0.68),
                p(0.3, 0.58),
                p(0.48, 0.58),
                p(0.62, 0.68),
                p(0.65, 0.82),
            ]);
            line(&[p(0.62, 0.6), p(0.76, 0.56), p(0.86, 0.64), p(0.88, 0.78)]);
        }
        Icon::Channel => {
            line(&[
                p(0.14, 0.44),
                p(0.42, 0.32),
                p(0.42, 0.68),
                p(0.14, 0.56),
                p(0.14, 0.44),
            ]);
            line(&[p(0.42, 0.32), p(0.86, 0.16), p(0.86, 0.84), p(0.42, 0.68)]);
            line(&[p(0.3, 0.56), p(0.34, 0.84), p(0.46, 0.84), p(0.44, 0.7)]);
        }
        Icon::Bookmark => {
            closed(&[
                p(0.28, 0.12),
                p(0.72, 0.12),
                p(0.72, 0.88),
                p(0.5, 0.7),
                p(0.28, 0.88),
                p(0.28, 0.12),
            ]);
        }
        Icon::ChevronDown => {
            line(&[p(0.24, 0.4), p(0.5, 0.66), p(0.76, 0.4)]);
        }
        Icon::ChevronUp => {
            line(&[p(0.24, 0.6), p(0.5, 0.34), p(0.76, 0.6)]);
        }
        Icon::ArrowUp => {
            line(&[p(0.5, 0.82), p(0.5, 0.18)]);
            line(&[p(0.5, 0.18), p(0.28, 0.4)]);
            line(&[p(0.5, 0.18), p(0.72, 0.4)]);
        }
        Icon::ArrowDown => {
            line(&[p(0.5, 0.18), p(0.5, 0.82)]);
            line(&[p(0.5, 0.82), p(0.28, 0.6)]);
            line(&[p(0.5, 0.82), p(0.72, 0.6)]);
        }
        Icon::Info => {
            painter.circle_stroke(p(0.5, 0.5), r.width() * 0.36, stroke);
            dot(p(0.5, 0.32), r.width() * 0.045);
            line(&[p(0.5, 0.44), p(0.5, 0.7)]);
        }
        Icon::Lock => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.24, 0.46), p(0.76, 0.86)),
                3,
                stroke,
                StrokeKind::Inside,
            );
            let mut points = Vec::new();
            for step in 0..=12 {
                let angle = std::f32::consts::PI + step as f32 / 12.0 * std::f32::consts::PI;
                points.push(p(0.5, 0.47) + vec2(angle.cos(), angle.sin()) * r.width() * 0.18);
            }
            line(&points);
            line(&[p(0.32, 0.47), p(0.32, 0.4)]);
            line(&[p(0.68, 0.47), p(0.68, 0.4)]);
        }
        Icon::Sparkles => {
            line(&[
                p(0.42, 0.14),
                p(0.5, 0.42),
                p(0.78, 0.5),
                p(0.5, 0.58),
                p(0.42, 0.86),
                p(0.34, 0.58),
                p(0.06, 0.5),
                p(0.34, 0.42),
                p(0.42, 0.14),
            ]);
            line(&[
                p(0.78, 0.16),
                p(0.82, 0.28),
                p(0.94, 0.32),
                p(0.82, 0.36),
                p(0.78, 0.48),
                p(0.74, 0.36),
                p(0.62, 0.32),
                p(0.74, 0.28),
                p(0.78, 0.16),
            ]);
        }
        Icon::Upload => {
            line(&[p(0.5, 0.78), p(0.5, 0.16)]);
            line(&[p(0.5, 0.16), p(0.3, 0.36)]);
            line(&[p(0.5, 0.16), p(0.7, 0.36)]);
            line(&[p(0.16, 0.58), p(0.16, 0.86), p(0.84, 0.86), p(0.84, 0.58)]);
        }
        Icon::Download => {
            line(&[p(0.5, 0.16), p(0.5, 0.74)]);
            line(&[p(0.5, 0.74), p(0.3, 0.54)]);
            line(&[p(0.5, 0.74), p(0.7, 0.54)]);
            line(&[p(0.16, 0.62), p(0.16, 0.86), p(0.84, 0.86), p(0.84, 0.62)]);
        }
        Icon::External => {
            line(&[
                p(0.44, 0.2),
                p(0.2, 0.2),
                p(0.2, 0.8),
                p(0.8, 0.8),
                p(0.8, 0.56),
            ]);
            line(&[p(0.5, 0.5), p(0.86, 0.14)]);
            line(&[p(0.62, 0.14), p(0.86, 0.14), p(0.86, 0.38)]);
        }
        Icon::Grip => {
            for row in 0..3 {
                for col in 0..2 {
                    dot(
                        p(0.4 + col as f32 * 0.2, 0.3 + row as f32 * 0.2),
                        r.width() * 0.035,
                    );
                }
            }
        }
        Icon::CheckCircle => {
            painter.circle_stroke(p(0.5, 0.5), r.width() * 0.36, stroke);
            line(&[p(0.32, 0.5), p(0.45, 0.64), p(0.7, 0.36)]);
        }
        Icon::Alert => {
            closed(&[p(0.5, 0.12), p(0.92, 0.86), p(0.08, 0.86), p(0.5, 0.12)]);
            line(&[p(0.5, 0.38), p(0.5, 0.62)]);
            dot(p(0.5, 0.74), r.width() * 0.04);
        }
        Icon::Clock => {
            painter.circle_stroke(p(0.5, 0.5), r.width() * 0.36, stroke);
            line(&[p(0.5, 0.28), p(0.5, 0.52), p(0.66, 0.62)]);
        }
        Icon::Wifi => {
            for index in 0..3 {
                let radius = r.width() * (0.16 + index as f32 * 0.14);
                let mut points = Vec::new();
                for step in 0..=12 {
                    let angle = std::f32::consts::PI * 1.25
                        + step as f32 / 12.0 * std::f32::consts::PI * 0.5;
                    points.push(p(0.5, 0.8) + vec2(angle.cos(), angle.sin()) * radius);
                }
                line(&points);
            }
            dot(p(0.5, 0.78), r.width() * 0.04);
        }
        Icon::WifiOff => {
            for index in 0..2 {
                let radius = r.width() * (0.18 + index as f32 * 0.18);
                let mut points = Vec::new();
                for step in 0..=12 {
                    let angle = std::f32::consts::PI * 1.25
                        + step as f32 / 12.0 * std::f32::consts::PI * 0.5;
                    points.push(p(0.5, 0.8) + vec2(angle.cos(), angle.sin()) * radius);
                }
                line(&points);
            }
            dot(p(0.5, 0.78), r.width() * 0.04);
            line(&[p(0.18, 0.18), p(0.82, 0.82)]);
            line(&[p(0.3, 0.42), p(0.42, 0.5)]);
            line(&[p(0.58, 0.5), p(0.7, 0.42)]);
            dot(p(0.5, 0.78), r.width() * 0.04);
        }
        Icon::Eye => {
            let mut upper = Vec::new();
            let mut lower = Vec::new();
            for step in 0..=16 {
                let t = step as f32 / 16.0;
                let x = 0.12 + t * 0.76;
                upper.push(p(x, 0.5 - (t * std::f32::consts::PI).sin() * 0.24));
                lower.push(p(x, 0.5 + (t * std::f32::consts::PI).sin() * 0.24));
            }
            line(&upper);
            line(&lower);
            painter.circle_stroke(p(0.5, 0.5), r.width() * 0.12, stroke);
        }
        Icon::EyeOff => {
            let mut upper = Vec::new();
            for step in 0..=16 {
                let t = step as f32 / 16.0;
                upper.push(p(
                    0.12 + t * 0.76,
                    0.5 - (t * std::f32::consts::PI).sin() * 0.24,
                ));
            }
            line(&upper);
            line(&[p(0.18, 0.18), p(0.82, 0.82)]);
            painter.circle_stroke(p(0.5, 0.5), r.width() * 0.12, stroke);
        }
        Icon::Edit => {
            line(&[
                p(0.18, 0.82),
                p(0.26, 0.58),
                p(0.66, 0.18),
                p(0.82, 0.34),
                p(0.42, 0.74),
                p(0.18, 0.82),
            ]);
            line(&[p(0.62, 0.22), p(0.78, 0.38)]);
        }
        Icon::Layers => {
            line(&[
                p(0.5, 0.12),
                p(0.9, 0.34),
                p(0.5, 0.56),
                p(0.1, 0.34),
                p(0.5, 0.12),
            ]);
            line(&[p(0.1, 0.54), p(0.5, 0.76), p(0.9, 0.54)]);
            line(&[p(0.1, 0.7), p(0.5, 0.9), p(0.9, 0.7)]);
        }
        Icon::Sidebar => {
            closed(&[
                p(0.16, 0.2),
                p(0.84, 0.2),
                p(0.84, 0.8),
                p(0.16, 0.8),
                p(0.16, 0.2),
            ]);
            line(&[p(0.42, 0.2), p(0.42, 0.8)]);
        }
    }
}

pub fn paint_centered(
    painter: &Painter,
    center: Pos2,
    size: f32,
    icon: Icon,
    color: Color32,
    width: f32,
) {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    paint(painter, rect, icon, color, width);
}
