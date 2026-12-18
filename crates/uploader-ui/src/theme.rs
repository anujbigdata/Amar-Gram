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
    // GitHub Primer dark canvas with flat, opaque surfaces.
    bg: Color32::from_rgb(0x24, 0x29, 0x2E),
    panel: Color32::from_rgb(0x2B, 0x31, 0x37),
    card: Color32::from_rgb(0x2F, 0x36, 0x3D),
    card_hover: Color32::from_rgb(0x37, 0x3E, 0x47),
    card_active: Color32::from_rgb(0x3D, 0x44, 0x4D),
    input: Color32::from_rgb(0x1C, 0x21, 0x27),
    stroke: Color32::from_rgb(0x30, 0x36, 0x3D),
    stroke_strong: Color32::from_rgb(0x44, 0x4C, 0x56),
    highlight: Color32::from_rgb(0x43, 0x4A, 0x53),
    text: Color32::from_rgb(0xE6, 0xED, 0xF3),
    muted: Color32::from_rgb(0x8B, 0x94, 0x9E),
    faint: Color32::from_rgb(0x6E, 0x76, 0x81),
    // Primer's signature green for primary actions.
    accent: Color32::from_rgb(0x2D, 0xA4, 0x4E),
    accent_hover: Color32::from_rgb(0x3F, 0xB9, 0x50),
    accent_pressed: Color32::from_rgb(0x23, 0x86, 0x36),
    accent_soft: rgba(0x2D, 0xA4, 0x4E, 46),
    on_accent: Color32::WHITE,
    success: Color32::from_rgb(0x3F, 0xB9, 0x50),
    warning: Color32::from_rgb(0xD2, 0x99, 0x22),
    danger: Color32::from_rgb(0xF8, 0x51, 0x49),
    info: Color32::from_rgb(0x58, 0xA6, 0xFF),
    shadow: Color32::from_black_alpha(150),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    // GitHub Primer light canvas: #FAFBFC with layered white surfaces.
    bg: Color32::from_rgb(0xFA, 0xFB, 0xFC),
    panel: rgba(0xFF, 0xFF, 0xFF, 248),
    card: rgba(0xFF, 0xFF, 0xFF, 196),
    card_hover: rgba(0xFF, 0xFF, 0xFF, 220),
    card_active: rgba(0xEA, 0xEE, 0xF2, 240),
    input: rgba(0xF6, 0xF8, 0xFA, 215),
    stroke: Color32::from_rgb(0xD0, 0xD7, 0xDE),
    stroke_strong: Color32::from_rgb(0xAF, 0xB8, 0xC1),
    highlight: rgba(0xFF, 0xFF, 0xFF, 210),
    text: Color32::from_rgb(0x1F, 0x23, 0x28),
    muted: Color32::from_rgb(0x57, 0x60, 0x6A),
    faint: Color32::from_rgb(0x6E, 0x77, 0x81),
    accent: Color32::from_rgb(0x2D, 0xA4, 0x4E),
    accent_hover: Color32::from_rgb(0x2C, 0x97, 0x4B),
    accent_pressed: Color32::from_rgb(0x29, 0x8E, 0x46),
    accent_soft: rgba(0x2D, 0xA4, 0x4E, 30),
    on_accent: Color32::WHITE,
    success: Color32::from_rgb(0x1A, 0x7F, 0x37),
    warning: Color32::from_rgb(0x9A, 0x67, 0x00),
    danger: Color32::from_rgb(0xCF, 0x22, 0x2E),
    info: Color32::from_rgb(0x09, 0x69, 0xDA),
    shadow: Color32::from_black_alpha(36),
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

    for (key, file) in [
        ("segoe", "segoeui.ttf"),
        ("segoe-semibold", "seguisb.ttf"),
        ("segoe-bold", "segoeuib.ttf"),
        ("cascadia", "CascadiaMono.ttf"),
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

    if fonts.font_data.contains_key("segoe") {
        let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
        proportional.insert(0, "segoe".to_owned());
        if !proportional.iter().any(|name| name == "egui-icons") {
            proportional.push("egui-icons".to_owned());
        }

        let semibold = FontFamily::Name("semibold".into());
        let entries = fonts.families.entry(semibold).or_default();
        entries.clear();
        if families.iter().any(|name| name == "segoe-semibold") {
            entries.push("segoe-semibold".to_owned());
        }
        if families.iter().any(|name| name == "segoe-bold") {
            entries.push("segoe-bold".to_owned());
        }
        entries.push("segoe".to_owned());
        entries.push("egui-icons".to_owned());
    }

    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    if families.iter().any(|name| name == "cascadia") {
        mono.insert(0, "cascadia".to_owned());
    } else if families.iter().any(|name| name == "consolas") {
        mono.insert(0, "consolas".to_owned());
    }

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
    style.animation_time = 0.14;
    style.visuals = visuals(palette);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size = egui::vec2(38.0, 34.0);
    style.spacing.slider_width = 140.0;
    style.spacing.scroll.bar_width = 5.0;
    style.spacing.scroll.floating = true;
    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(6);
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
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.panel;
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

pub const RADIUS_CARD: u8 = 12;

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.stroke))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(Margin::same(16))
}

pub fn modal_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.stroke_strong))
        .corner_radius(CornerRadius::same(16))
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
