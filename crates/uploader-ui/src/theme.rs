//! Enterprise Fluent / Apple-inspired palette, typography, and surface hierarchy.
#![forbid(unsafe_code)]

use std::sync::Arc;

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Rect, Shadow,
    Stroke, TextStyle, Theme, ThemePreference, Visuals, pos2, style::WidgetVisuals,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Premultiplied color helper usable from constants.
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let scale = a as u32;
    Color32::from_rgba_premultiplied(
        ((r as u32 * scale + 127) / 255) as u8,
        ((g as u32 * scale + 127) / 255) as u8,
        ((b as u32 * scale + 127) / 255) as u8,
        a,
    )
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub card_active: Color32,
    pub input: Color32,
    pub stroke: Color32,
    pub stroke_strong: Color32,
    pub highlight: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub info: Color32,
    pub shadow: Color32,
}

pub const DARK: Palette = Palette {
    dark: true,
    // Pure black OLED canvas (#000000), #181818 panels, #191919 file cards, #1F1F1F hover, #0088CC / #24A1DE Telegram brand blue.
    bg: rgba(0x00, 0x00, 0x00, 240),
    panel: rgba(0x18, 0x18, 0x18, 238),
    card: Color32::from_rgb(0x19, 0x19, 0x19),
    card_hover: Color32::from_rgb(0x1F, 0x1F, 0x1F),
    card_active: Color32::from_rgb(0x26, 0x26, 0x29),
    input: Color32::from_rgb(0x21, 0x21, 0x24),
    stroke: rgba(0xFF, 0xFF, 0xFF, 18),
    stroke_strong: rgba(0xFF, 0xFF, 0xFF, 32),
    highlight: rgba(0xFF, 0xFF, 0xFF, 28),
    text: Color32::from_rgb(0xF5, 0xF7, 0xFA),
    muted: Color32::from_rgb(0x94, 0x99, 0xA3),
    faint: Color32::from_rgb(0x68, 0x6E, 0x78),
    // Official Telegram Logo Blue (#0088CC) with lighter hover (#24A1DE).
    accent: Color32::from_rgb(0x00, 0x88, 0xCC),
    accent_hover: Color32::from_rgb(0x24, 0xA1, 0xDE),
    accent_pressed: Color32::from_rgb(0x00, 0x73, 0xAD),
    accent_soft: Color32::from_rgb(0x13, 0x29, 0x38),
    on_accent: Color32::WHITE,
    success: Color32::from_rgb(0x24, 0xA1, 0xDE),
    warning: Color32::from_rgb(0xE0, 0xA8, 0x2E),
    danger: Color32::from_rgb(0xF0, 0x5A, 0x54),
    info: Color32::from_rgb(0x24, 0xA1, 0xDE),
    shadow: Color32::from_black_alpha(175),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    // Minimalist Light Liquid Glass: crisp #FFFFFF surfaces over cool #F1F1F3 canvas.
    bg: rgba(0xF1, 0xF1, 0xF3, 215),
    panel: rgba(0xFF, 0xFF, 0xFF, 224),
    card: rgba(0xFF, 0xFF, 0xFF, 214),
    card_hover: Color32::from_rgb(0xEB, 0xF5, 0xFE),
    card_active: Color32::from_rgb(0xDC, 0xEC, 0xFC),
    input: Color32::from_rgb(0xF1, 0xF1, 0xF3),
    stroke: rgba(0x12, 0x16, 0x1F, 18),
    stroke_strong: rgba(0x12, 0x16, 0x1F, 34),
    highlight: rgba(0xFF, 0xFF, 0xFF, 245),
    text: Color32::from_rgb(0x12, 0x16, 0x1F),
    muted: Color32::from_rgb(0x6C, 0x73, 0x80),
    faint: Color32::from_rgb(0x90, 0x97, 0xA4),
    // Telegram Azure Blue (zero GitHub green in Light Mode).
    accent: Color32::from_rgb(0x24, 0x81, 0xCC),
    accent_hover: Color32::from_rgb(0x33, 0x90, 0xEC),
    accent_pressed: Color32::from_rgb(0x1B, 0x6E, 0xB4),
    accent_soft: Color32::from_rgb(0xEB, 0xF5, 0xFE),
    on_accent: Color32::WHITE,
    success: Color32::from_rgb(0x24, 0x81, 0xCC),
    warning: Color32::from_rgb(0xB8, 0x75, 0x00),
    danger: Color32::from_rgb(0xD9, 0x30, 0x25),
    info: Color32::from_rgb(0x24, 0x81, 0xCC),
    shadow: Color32::from_black_alpha(26),
};

impl ThemeMode {
    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
        }
    }
}

/// Segoe UI (with system fallbacks) and monospace tabular digits loaded from Windows Fonts.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let windows_fonts = std::path::Path::new("C:\\Windows\\Fonts");
    let mut families = Vec::new();

    // Load only the core UI & monospace faces actually used, saving ~1 MB+ of font RAM.
    for (key, file) in [
        ("segoe", "segoeui.ttf"),
        ("segoe-semibold", "seguisb.ttf"),
        ("consolas", "consola.ttf"),
    ] {
        let path = windows_fonts.join(file);
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
            families.push(key.to_owned());
        }
    }

    let has_egui_icons = fonts.font_data.contains_key("egui-icons");
    if fonts.font_data.contains_key("segoe") {
        let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
        proportional.insert(0, "segoe".to_owned());
        if has_egui_icons && !proportional.iter().any(|name| name == "egui-icons") {
            proportional.push("egui-icons".to_owned());
        }

        let semibold = FontFamily::Name("semibold".into());
        let entries = fonts.families.entry(semibold).or_default();
        entries.clear();
        if families.iter().any(|name| name == "segoe-semibold") {
            entries.push("segoe-semibold".to_owned());
        }
        entries.push("segoe".to_owned());
        if has_egui_icons {
            entries.push("egui-icons".to_owned());
        }
    }

    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    if families.iter().any(|name| name == "consolas") {
        mono.insert(0, "consolas".to_owned());
    } else if fonts.font_data.contains_key("segoe") {
        mono.push("segoe".to_owned());
    }

    egui_phosphor::add_font_bytes_to_fonts(
        &mut fonts,
        "phosphor",
        egui_phosphor::Variant::Regular.font_bytes(),
    );
    egui_phosphor::add_font_bytes_as_family(
        &mut fonts,
        "phosphor-fill",
        egui_phosphor::Variant::Fill.font_bytes(),
    );

    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    apply_palette(ctx, mode.palette(), mode);
}

pub fn apply_palette(ctx: &egui::Context, palette: &Palette, mode: ThemeMode) {
    let (theme, preference) = match mode {
        ThemeMode::Dark => (Theme::Dark, ThemePreference::Dark),
        ThemeMode::Light => (Theme::Light, ThemePreference::Light),
    };
    ctx.set_theme(preference);
    let mut style = (*ctx.style_of(theme)).clone();
    style.animation_time = 0.22;
    style.visuals = visuals(palette);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size = egui::vec2(38.0, 34.0);
    style.spacing.slider_width = 140.0;
    style.spacing.scroll.bar_width = 5.0;
    style.spacing.scroll.floating = true;
    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(6);
    // Generous resize grab radius makes dragging the left sidebar edge effortless.
    style.interaction.resize_grab_radius_side = 7.0;
    // Prevent accidental tooltips on quick pointer pass, then appear crisply
    style.interaction.tooltip_delay = 0.42;
    style.interaction.show_tooltips_only_when_still = true;
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(22.0, FontFamily::Proportional),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(13.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0, FontFamily::Monospace),
    );
    ctx.set_style_of(theme, style);
}

fn visuals(p: &Palette) -> Visuals {
    let mut visuals = if p.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.dark_mode = p.dark;
    visuals.override_text_color = Some(p.text);
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = if p.dark {
        rgba(0x18, 0x18, 0x18, 246)
    } else {
        rgba(0xFF, 0xFF, 0xFF, 246)
    };
    visuals.window_stroke = Stroke::new(1.0, p.stroke);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.popup_shadow = Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: p.shadow,
    };
    visuals.window_shadow = Shadow {
        offset: [0, 18],
        blur: 44,
        spread: 0,
        color: p.shadow,
    };
    visuals.extreme_bg_color = p.input;
    visuals.text_edit_bg_color = Some(p.input);
    visuals.faint_bg_color = p.card;
    visuals.code_bg_color = p.card;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.hyperlink_color = p.info;
    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = Stroke::new(1.2, p.accent);
    visuals.weak_text_color = Some(p.muted);
    visuals.button_frame = true;
    visuals.striped = false;
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    visuals.slider_trailing_fill = true;

    let radius = CornerRadius::same(9);
    visuals.widgets = egui::style::Widgets {
        noninteractive: WidgetVisuals {
            bg_fill: p.panel,
            weak_bg_fill: p.panel,
            bg_stroke: Stroke::new(1.0, p.stroke),
            corner_radius: radius,
            fg_stroke: Stroke::new(1.0, p.text),
            expansion: 0.0,
        },
        inactive: WidgetVisuals {
            bg_fill: p.card,
            weak_bg_fill: p.card,
            bg_stroke: Stroke::new(1.0, p.stroke),
            corner_radius: radius,
            fg_stroke: Stroke::new(1.0, p.text),
            expansion: 0.0,
        },
        hovered: WidgetVisuals {
            bg_fill: p.card_hover,
            weak_bg_fill: p.card_hover,
            bg_stroke: Stroke::new(1.0, p.stroke_strong),
            corner_radius: radius,
            fg_stroke: Stroke::new(1.0, p.text),
            expansion: 0.0,
        },
        active: WidgetVisuals {
            bg_fill: p.accent_soft,
            weak_bg_fill: p.accent_soft,
            bg_stroke: Stroke::new(1.2, p.accent),
            corner_radius: radius,
            fg_stroke: Stroke::new(1.0, p.text),
            expansion: 0.0,
        },
        open: WidgetVisuals {
            bg_fill: p.card_hover,
            weak_bg_fill: p.card_hover,
            bg_stroke: Stroke::new(1.0, p.stroke_strong),
            corner_radius: radius,
            fg_stroke: Stroke::new(1.0, p.text),
            expansion: 0.0,
        },
    };
    visuals
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn tabular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

pub const RADIUS_CARD: u8 = 16;

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.stroke))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(Margin::same(16))
}

/// Inner sub-card frame used inside glass sidebars/drawers where there isn't a
/// dedicated `liquid-rust` slab behind each sub-section.
pub fn nested_card_frame(p: &Palette) -> egui::Frame {
    let fill = if p.dark {
        Color32::from_rgb(0x21, 0x21, 0x24)
    } else {
        Color32::WHITE
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, p.stroke))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(12))
}

pub fn modal_frame(p: &Palette) -> egui::Frame {
    let fill = if p.dark {
        rgba(0x18, 0x18, 0x18, 248)
    } else {
        rgba(0xFF, 0xFF, 0xFF, 248)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, p.stroke_strong))
        .corner_radius(CornerRadius::same(18))
        .shadow(Shadow {
            offset: [0, 20],
            blur: 48,
            spread: 0,
            color: p.shadow,
        })
        .inner_margin(Margin::same(24))
}

/// Paints a subtle 1px top specular highlight inside an elevated surface (Apple / Fluent 2 craft).
pub fn paint_top_specular(painter: &egui::Painter, rect: Rect, inset: f32, color: Color32) {
    if rect.width() <= inset * 2.0 {
        return;
    }
    painter.line_segment(
        [
            pos2(rect.left() + inset, rect.top() + 1.0),
            pos2(rect.right() - inset, rect.top() + 1.0),
        ],
        Stroke::new(1.0, color),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_palette_uses_telegram_brand_and_file_card_colors() {
        assert_eq!(DARK.card, Color32::from_rgb(0x19, 0x19, 0x19));
        assert_eq!(DARK.card_hover, Color32::from_rgb(0x1F, 0x1F, 0x1F));
        assert_eq!(DARK.accent, Color32::from_rgb(0x00, 0x88, 0xCC));
        assert_eq!(DARK.accent_hover, Color32::from_rgb(0x24, 0xA1, 0xDE));
    }
}
