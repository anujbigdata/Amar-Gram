//! Design-engineered interactive components with tactile feedback and custom easing.
#![forbid(unsafe_code)]

use egui::{
    Align2, Color32, CornerRadius, Id, Margin, Response, RichText, Sense, Stroke, StrokeKind,
    TextEdit, TextStyle, Ui, Vec2, pos2, vec2,
};

use crate::icons::{self, Icon};
use crate::motion::{self, Curve, SpringConfig};
use crate::theme::{self, Palette};

pub fn icon(ui: &mut Ui, _p: &Palette, icon: Icon, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    icons::paint(ui.painter(), rect, icon, color, 1.5);
}

pub fn icon_button(ui: &mut Ui, p: &Palette, icon: Icon, tooltip: &str) -> Response {
    icon_button_sized(ui, p, icon, tooltip, 30.0, p.muted)
}

/// Lays out one line: `actions` on the right and a single-line label on the
/// left that truncates instead of overlapping them.
///
/// The actions are placed first so they always keep their natural width. The
/// previous order (label first, then a right-to-left action group) made the
/// buttons overlap the text as soon as the row got narrow.
pub fn row_label_actions(ui: &mut Ui, label: RichText, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            actions(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(label).truncate());
            });
        });
    });
}

pub fn icon_button_sized(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    tooltip: &str,
    size: f32,
    tint: Color32,
) -> Response {
    icon_button_state(ui, p, icon, tooltip, size, tint, false, true)
}

pub fn icon_button_toggle(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    tooltip: &str,
    active: bool,
) -> Response {
    icon_button_state(ui, p, icon, tooltip, 30.0, p.muted, active, true)
}

pub fn icon_button_enabled(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    tooltip: &str,
    enabled: bool,
    tint: Color32,
) -> Response {
    icon_button_state(ui, p, icon, tooltip, 28.0, tint, false, enabled)
}

#[allow(clippy::too_many_arguments)]
fn icon_button_state(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    tooltip: &str,
    size: f32,
    tint: Color32,
    active: bool,
    enabled: bool,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let ctx = ui.ctx();
    let hovered = response.hovered() && enabled;
    let pressed = response.is_pointer_button_down_on() && enabled;

    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        hovered,
        0.13,
        Curve::EaseOutStrong,
    );
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        pressed,
        0.10,
        Curve::EaseOutStrong,
    );
    let active_t = motion::transition_bool(
        ctx,
        response.id.with("active"),
        active,
        0.16,
        Curve::EaseOutStrong,
    );

    let scale = 1.0 - 0.05 * press_t;
    let draw_rect = motion::scale_rect(rect, scale);
    let radius = CornerRadius::same((size * 0.26).round() as u8);
    let painter = ui.painter();

    let rest_bg = motion::lerp_color(Color32::TRANSPARENT, p.accent_soft, active_t);
    let bg = motion::lerp_color(rest_bg, p.card_hover, hover_t * (1.0 - active_t * 0.6));
    if bg.a() > 0 {
        painter.rect_filled(draw_rect, radius, bg);
    }
    if active_t > 0.01 {
        painter.rect_stroke(
            draw_rect,
            radius,
            Stroke::new(1.0, motion::with_alpha(p.accent, 0.35 * active_t)),
            StrokeKind::Inside,
        );
    }

    let base_color = if !enabled {
        p.faint
    } else {
        motion::lerp_color(tint, p.accent, active_t)
    };
    let icon_color = if !enabled {
        p.faint
    } else {
        motion::lerp_color(base_color, p.text, hover_t * (1.0 - active_t))
    };

    icons::paint(
        painter,
        egui::Rect::from_center_size(draw_rect.center(), Vec2::splat(size * 0.62 * scale)),
        icon,
        icon_color,
        1.75,
    );

    if tooltip.is_empty() {
        response
    } else {
        response.on_hover_text(tooltip)
    }
}

pub fn primary_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
) -> Response {
    button_impl(ui, p, label, icon, enabled, ButtonKind::Primary, None)
}

pub fn secondary_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
) -> Response {
    button_impl(ui, p, label, icon, enabled, ButtonKind::Secondary, None)
}

pub fn danger_button(ui: &mut Ui, p: &Palette, label: &str, enabled: bool) -> Response {
    button_impl(ui, p, label, None, enabled, ButtonKind::Danger, None)
}

pub fn wide_primary_button(ui: &mut Ui, p: &Palette, label: &str, enabled: bool) -> Response {
    button_impl(
        ui,
        p,
        label,
        None,
        enabled,
        ButtonKind::Primary,
        Some((ui.available_width(), 42.0)),
    )
}

pub fn ghost_button(ui: &mut Ui, p: &Palette, label: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::semibold(12.5), p.muted);
    let (rect, response) =
        ui.allocate_exact_size(vec2(galley.size().x + 16.0, 30.0), Sense::click());
    let ctx = ui.ctx();
    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        response.hovered(),
        0.13,
        Curve::EaseOutStrong,
    );
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.10,
        Curve::EaseOutStrong,
    );

    let scale = 1.0 - 0.03 * press_t;
    let draw_rect = motion::scale_rect(rect, scale);
    let painter = ui.painter();

    if hover_t > 0.01 {
        let fill = motion::with_alpha(p.card_hover, hover_t);
        painter.rect_filled(draw_rect, CornerRadius::same(8), fill);
    }
    let color = motion::lerp_color(p.muted, p.text, hover_t);
    painter.galley(draw_rect.center() - galley.size() / 2.0, galley, color);
    response
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
}

fn button_impl(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
    kind: ButtonKind,
    fixed_size: Option<(f32, f32)>,
) -> Response {
    let enabled = enabled && ui.is_enabled();
    let text_color = match kind {
        ButtonKind::Primary | ButtonKind::Danger if enabled => p.on_accent,
        ButtonKind::Primary | ButtonKind::Danger => p.faint,
        ButtonKind::Secondary if enabled => p.text,
        ButtonKind::Secondary => p.faint,
    };
    let font_size = if fixed_size.is_some() { 13.5 } else { 13.0 };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), theme::semibold(font_size), text_color);
    let icon_space = if icon.is_some() { 20.0 } else { 0.0 };
    let size = match fixed_size {
        Some((w, h)) => vec2(w, h),
        None => vec2(galley.size().x + icon_space + 28.0, 36.0),
    };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let ctx = ui.ctx();
    let hovered = response.hovered() && enabled;
    let pressed = response.is_pointer_button_down_on() && enabled;

    let hover_t = motion::transition_bool(
        ctx,
        response.id.with("hover"),
        hovered,
        0.14,
        Curve::EaseOutStrong,
    );
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        pressed,
        0.10,
        Curve::EaseOutStrong,
    );

    // Subtle 0.97 press compression gives instant tactile feedback
    let scale = 1.0 - 0.03 * press_t;
    let draw_rect = motion::scale_rect(rect, scale);
    let radius = CornerRadius::same(9);
    let painter = ui.painter();

    match kind {
        ButtonKind::Primary => {
            let fill = if !enabled {
                p.card
            } else {
                let hovered_fill = motion::lerp_color(p.accent, p.accent_hover, hover_t);
                motion::lerp_color(hovered_fill, p.accent_pressed, press_t)
            };
            painter.rect_filled(draw_rect, radius, fill);
            if enabled {
                theme::paint_top_specular(
                    painter,
                    draw_rect,
                    8.0,
                    Color32::from_rgba_unmultiplied(
                        255,
                        255,
                        255,
                        (42.0 * (1.0 - press_t * 0.6)) as u8,
                    ),
                );
            } else {
                painter.rect_stroke(
                    draw_rect,
                    radius,
                    Stroke::new(1.0, p.stroke),
                    StrokeKind::Inside,
                );
            }
        }
        ButtonKind::Secondary => {
            let hovered_fill = motion::lerp_color(p.card, p.card_hover, hover_t);
            let fill = motion::lerp_color(hovered_fill, p.card_active, press_t);
            painter.rect_filled(draw_rect, radius, fill);
            let border = motion::lerp_color(p.stroke, p.stroke_strong, hover_t.max(press_t));
            painter.rect_stroke(
                draw_rect,
                radius,
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
            if enabled {
                theme::paint_top_specular(painter, draw_rect, 8.0, p.highlight);
            }
        }
        ButtonKind::Danger => {
            let danger_hover = motion::lerp_color(p.danger, Color32::WHITE, 0.10);
            let danger_press = motion::lerp_color(p.danger, Color32::BLACK, 0.14);
            let fill = if !enabled {
                p.card
            } else {
                let h = motion::lerp_color(p.danger, danger_hover, hover_t);
                motion::lerp_color(h, danger_press, press_t)
            };
            painter.rect_filled(draw_rect, radius, fill);
            if enabled {
                theme::paint_top_specular(
                    painter,
                    draw_rect,
                    8.0,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 45),
                );
            }
        }
    }

    let mut content_width = galley.size().x + icon_space;
    if icon.is_some() {
        content_width += 2.0;
    }
    let start_x = draw_rect.center().x - content_width / 2.0;
    if let Some(icon) = icon {
        let icon_rect = egui::Rect::from_center_size(
            pos2(start_x + 8.0, draw_rect.center().y),
            Vec2::splat(15.5 * scale),
        );
        icons::paint(painter, icon_rect, icon, text_color, 1.7);
    }
    painter.galley(
        pos2(
            start_x + icon_space + 2.0,
            draw_rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        text_color,
    );
    response
}

pub fn text_field(
    ui: &mut Ui,
    value: &mut String,
    hint: &str,
    password: bool,
    height: f32,
) -> Response {
    ui.add_sized(
        [ui.available_width(), height],
        TextEdit::singleline(value)
            .hint_text(RichText::new(hint).color(ui.visuals().weak_text_color()))
            .password(password)
            .font(TextStyle::Body)
            .margin(Margin::symmetric(12, 10)),
    )
}

pub fn text_field_id(
    ui: &mut Ui,
    id: Id,
    value: &mut String,
    hint: &str,
    password: bool,
    height: f32,
) -> Response {
    ui.add_sized(
        [ui.available_width(), height],
        TextEdit::singleline(value)
            .id(id)
            .hint_text(RichText::new(hint).color(ui.visuals().weak_text_color()))
            .password(password)
            .font(TextStyle::Body)
            .margin(Margin::symmetric(12, 10)),
    )
}

pub fn search_input_id(
    ui: &mut Ui,
    p: &Palette,
    id_salt: &str,
    value: &mut String,
    hint: &str,
) -> Response {
    let width = ui.available_width();
    let height = 36.0;
    let (outer_rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let has_text = !value.is_empty();
    let id = ui.make_persistent_id(id_salt);
    let focused = ui.ctx().memory(|m| m.has_focus(id));
    let focus_t = motion::transition_bool(
        ui.ctx(),
        id.with("focus_anim"),
        focused,
        0.14,
        Curve::EaseOutStrong,
    );

    // 1. Background well painted underneath
    ui.painter()
        .rect_filled(outer_rect, CornerRadius::same(10), p.input);

    // 2. One full-height edit band inside [left + 34, right - right_pad], with
    //    TextEdit's own vertical centering enabled. Sizing the band to the text
    //    height and relying on the surrounding layout left the hint text a few
    //    pixels above the icon, because `add_sized` fills the band from the top.
    let left_pad = 33.0;
    let right_pad = if has_text { 30.0 } else { 10.0 };
    let edit_rect = egui::Rect::from_min_max(
        pos2(outer_rect.left() + left_pad, outer_rect.top()),
        pos2(
            (outer_rect.right() - right_pad).max(outer_rect.left() + left_pad + 24.0),
            outer_rect.bottom(),
        ),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(edit_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    let response = child.add_sized(
        edit_rect.size(),
        TextEdit::singleline(value)
            .id(id)
            .hint_text(RichText::new(hint).color(p.faint))
            .font(TextStyle::Body)
            .align(Align2::LEFT_CENTER)
            .margin(Margin::symmetric(2, 0))
            .frame(egui::Frame::NONE),
    );

    // 3. Crisp focus border & search icon on top
    let border = motion::lerp_color(p.stroke, p.accent, focus_t * 0.85);
    ui.painter().rect_stroke(
        outer_rect,
        CornerRadius::same(10),
        Stroke::new(if focus_t > 0.2 { 1.3 } else { 1.0 }, border),
        StrokeKind::Inside,
    );
    let icon_color = motion::lerp_color(p.faint, p.accent, focus_t * 0.7);
    icons::paint(
        ui.painter(),
        egui::Rect::from_center_size(
            pos2(outer_rect.left() + 18.0, outer_rect.center().y),
            Vec2::splat(15.0),
        ),
        Icon::Search,
        icon_color,
        1.55,
    );

    // 4. Clear button when non-empty
    if has_text {
        let clear_rect = egui::Rect::from_center_size(
            pos2(outer_rect.right() - 17.0, outer_rect.center().y),
            Vec2::splat(20.0),
        );
        let clear_resp = ui.interact(clear_rect, id.with("clear"), Sense::click());
        let clear_hover = motion::transition_bool(
            ui.ctx(),
            clear_resp.id.with("hover"),
            clear_resp.hovered(),
            0.12,
            Curve::EaseOutStrong,
        );
        if clear_hover > 0.01 {
            ui.painter().circle_filled(
                clear_rect.center(),
                9.0,
                motion::with_alpha(p.card_hover, clear_hover),
            );
        }
        icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(clear_rect.center(), Vec2::splat(11.0)),
            Icon::X,
            motion::lerp_color(p.faint, p.text, clear_hover),
            1.6,
        );
        if clear_resp.clicked() {
            value.clear();
            response.request_focus();
        }
        clear_resp.on_hover_text("Clear search");
    }

    response
}

/// Full-capsule search bar matching Telegram macOS / Unigram Liquid Glass; returns `(response, outer_rect)`.
pub fn pill_search_input_id(
    ui: &mut Ui,
    p: &Palette,
    id_salt: &str,
    value: &mut String,
    hint: &str,
) -> (Response, egui::Rect) {
    let width = ui.available_width();
    let height = 38.0;
    let (outer_rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let has_text = !value.is_empty();
    let id = ui.make_persistent_id(id_salt);
    let focused = ui.ctx().memory(|m| m.has_focus(id));
    let focus_t = motion::transition_bool(
        ui.ctx(),
        id.with("focus_anim"),
        focused,
        0.14,
        Curve::EaseOutStrong,
    );

    let radius = CornerRadius::same(19);
    let well_fill = if p.dark {
        Color32::from_rgb(0x21, 0x21, 0x24)
    } else {
        Color32::from_rgb(0xF1, 0xF1, 0xF3)
    };
    ui.painter().rect_filled(outer_rect, radius, well_fill);

    let left_pad = 36.0;
    let right_pad = if has_text { 32.0 } else { 14.0 };
    let edit_rect = egui::Rect::from_min_max(
        pos2(outer_rect.left() + left_pad, outer_rect.top()),
        pos2(
            (outer_rect.right() - right_pad).max(outer_rect.left() + left_pad + 24.0),
            outer_rect.bottom(),
        ),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(edit_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    let response = child.add_sized(
        edit_rect.size(),
        TextEdit::singleline(value)
            .id(id)
            .hint_text(RichText::new(hint).color(p.muted))
            .font(TextStyle::Body)
            .align(Align2::LEFT_CENTER)
            .margin(Margin::symmetric(2, 0))
            .frame(egui::Frame::NONE),
    );

    let border = motion::lerp_color(p.stroke_strong, p.accent, focus_t * 0.85);
    ui.painter().rect_stroke(
        outer_rect,
        radius,
        Stroke::new(if focus_t > 0.2 { 1.3 } else { 1.0 }, border),
        StrokeKind::Inside,
    );
    let icon_color = motion::lerp_color(p.muted, p.accent, focus_t * 0.75);
    icons::paint(
        ui.painter(),
        egui::Rect::from_center_size(
            pos2(outer_rect.left() + 19.0, outer_rect.center().y),
            Vec2::splat(15.0),
        ),
        Icon::Search,
        icon_color,
        1.6,
    );

    if has_text {
        let clear_rect = egui::Rect::from_center_size(
            pos2(outer_rect.right() - 18.0, outer_rect.center().y),
            Vec2::splat(20.0),
        );
        let clear_resp = ui.interact(clear_rect, id.with("clear"), Sense::click());
        let clear_hover = motion::transition_bool(
            ui.ctx(),
            clear_resp.id.with("hover"),
            clear_resp.hovered(),
            0.12,
            Curve::EaseOutStrong,
        );
        if clear_hover > 0.01 {
            ui.painter().circle_filled(
                clear_rect.center(),
                9.0,
                motion::with_alpha(p.card_hover, clear_hover),
            );
        }
        icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(clear_rect.center(), Vec2::splat(11.0)),
            Icon::X,
            motion::lerp_color(p.faint, p.text, clear_hover),
            1.6,
        );
        if clear_resp.clicked() {
            value.clear();
            response.request_focus();
        }
        clear_resp.on_hover_text("Clear search");
    }

    (response, outer_rect)
}

/// Formats unread badge text matching Telegram desktop/macOS compact pills.
pub fn format_unread_count(count: u32) -> String {
    if count >= 1000 {
        format!("{:.1}K", (count as f32 / 1000.0).min(99.9))
    } else {
        count.to_string()
    }
}

/// Draws a Telegram-style capsule unread badge centered around `center`.
pub fn paint_unread_badge(
    painter: &egui::Painter,
    p: &Palette,
    center: egui::Pos2,
    count: u32,
    muted: bool,
    height: f32,
) {
    paint_unread_badge_cutout(painter, p, center, count, muted, height, None);
}

/// Draws an unread badge with an optional cutout halo ring so overlapping icons
/// stay legible (matching Telegram macOS's `LeftSidebarLoom.cutout`).
pub fn paint_unread_badge_cutout(
    painter: &egui::Painter,
    p: &Palette,
    center: egui::Pos2,
    count: u32,
    muted: bool,
    height: f32,
    cutout_color: Option<Color32>,
) {
    if count == 0 {
        return;
    }
    let text = format_unread_count(count);
    let galley = painter.layout_no_wrap(
        text,
        theme::semibold((height * 0.56).clamp(9.5, 11.5)),
        Color32::WHITE,
    );
    let w = (galley.size().x + height * 0.65).max(height);
    let rect = egui::Rect::from_center_size(center, vec2(w, height));
    if let Some(halo) = cutout_color {
        painter.rect_filled(
            rect.expand(1.75),
            CornerRadius::same(((height + 3.5) * 0.5) as u8),
            halo,
        );
    }
    let bg = if muted {
        if p.dark {
            Color32::from_rgb(0x3B, 0x3F, 0x47)
        } else {
            Color32::from_rgba_unmultiplied(0x8D, 0x99, 0xAA, 236)
        }
    } else {
        p.accent
    };
    let radius = CornerRadius::same((height * 0.5) as u8);
    painter.rect_filled(rect, radius, bg);
    if cutout_color.is_none() {
        let rim = if p.dark {
            Color32::from_rgb(0x18, 0x18, 0x18)
        } else {
            Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 195)
        };
        painter.rect_stroke(rect, radius, Stroke::new(1.0, rim), StrokeKind::Outside);
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

pub fn caption_field(ui: &mut Ui, value: &mut String, height: f32) -> Response {
    ui.add_sized(
        [ui.available_width(), height],
        TextEdit::multiline(value)
            .hint_text("Add a caption (optional)")
            .font(TextStyle::Body)
            .char_limit(1024)
            .margin(Margin::symmetric(12, 10)),
    )
}

pub fn section_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(
        RichText::new(text.to_ascii_uppercase())
            .font(theme::semibold(10.0))
            .color(p.faint),
    );
}

pub fn divider(ui: &mut Ui, p: &Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0, p.stroke);
}

pub fn badge(ui: &mut Ui, _p: &Palette, text: &str, fg: Color32, bg: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::semibold(9.0), fg);
    let (rect, response) =
        ui.allocate_exact_size(vec2(galley.size().x + 12.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
    response
}

pub fn chip(ui: &mut Ui, p: &Palette, label: &str, selected: bool) -> Response {
    let galley_measure =
        ui.painter()
            .layout_no_wrap(label.to_owned(), theme::semibold(11.5), p.muted);
    let (rect, response) =
        ui.allocate_exact_size(vec2(galley_measure.size().x + 20.0, 27.0), Sense::click());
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
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.10,
        Curve::EaseOutStrong,
    );

    let scale = 1.0 - 0.04 * press_t;
    let draw_rect = motion::scale_rect(rect, scale);
    let color = motion::lerp_color(
        motion::lerp_color(p.muted, p.text, hover_t),
        p.accent,
        sel_t,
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
        sel_t,
    );

    let painter = ui.painter();
    if fill.a() > 0 {
        painter.rect_filled(draw_rect, CornerRadius::same(14), fill);
    }
    if sel_t > 0.02 && p.dark {
        painter.rect_stroke(
            draw_rect,
            CornerRadius::same(14),
            Stroke::new(1.0, motion::with_alpha(p.accent, 0.32 * sel_t)),
            StrokeKind::Inside,
        );
    }
    let galley = painter.layout_no_wrap(label.to_owned(), theme::semibold(11.5), color);
    painter.galley(draw_rect.center() - galley.size() / 2.0, galley, color);
    response
}

/// Spring-interpolated segmented control where the active pill glides across options.
pub fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    p: &Palette,
    id_salt: &str,
    current: T,
    options: &[(&str, T)],
) -> Option<T> {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
    let ctx = ui.ctx();
    let count = options.len().max(1);
    let segment_w = rect.width() / count as f32;

    let selected_index = options
        .iter()
        .position(|(_, value)| *value == current)
        .unwrap_or(0) as f32;

    let pill_pos = motion::spring(
        ctx,
        Id::unique(("segmented-pill", id_salt)),
        selected_index,
        selected_index,
        SpringConfig::SNAPPY,
    );

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), p.input);
    painter.rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(1.0, p.stroke),
        StrokeKind::Inside,
    );

    // Draw the sliding pill behind the text labels
    let pill_rect = egui::Rect::from_min_size(
        pos2(rect.left() + segment_w * pill_pos, rect.top()),
        vec2(segment_w, rect.height()),
    )
    .shrink(3.0);
    let pill_fill = if p.dark {
        Color32::from_rgb(0x23, 0x31, 0x32)
    } else {
        Color32::WHITE
    };
    painter.rect_filled(pill_rect, CornerRadius::same(6), pill_fill);
    painter.rect_stroke(
        pill_rect,
        CornerRadius::same(6),
        Stroke::new(1.0, p.stroke),
        StrokeKind::Inside,
    );
    theme::paint_top_specular(painter, pill_rect, 6.0, p.highlight);

    let mut picked = None;
    for (index, (label, value)) in options.iter().enumerate() {
        let seg_rect = egui::Rect::from_min_size(
            pos2(rect.left() + segment_w * index as f32, rect.top()),
            vec2(segment_w, rect.height()),
        );
        let response = ui.interact(
            seg_rect,
            Id::unique(("segment-item", id_salt, index)),
            Sense::click(),
        );
        let selected = *value == current;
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
        let color = if selected {
            p.text
        } else {
            motion::lerp_color(p.muted, p.text, hover_t * 0.7)
        };
        let label_rect = motion::scale_rect(seg_rect, 1.0 - 0.03 * press_t);
        painter.text(
            label_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            theme::semibold(12.0),
            color,
        );
        if response.clicked() {
            picked = Some(*value);
        }
    }
    picked
}

pub fn progress_smooth(
    ui: &mut Ui,
    p: &Palette,
    id: Id,
    target_fraction: f32,
    color: Color32,
    height: f32,
    active_shimmer: bool,
) {
    let target = target_fraction.clamp(0.0, 1.0);
    let smooth = motion::spring(ui.ctx(), id, target, target, SpringConfig::GENTLE).clamp(0.0, 1.0);
    progress_draw(ui, p, smooth, color, height, active_shimmer);
}

fn progress_draw(
    ui: &mut Ui,
    p: &Palette,
    fraction: f32,
    color: Color32,
    height: f32,
    active_shimmer: bool,
) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0).round() as u8);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, p.input);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let fill = egui::Rect::from_min_size(
            rect.min,
            vec2((rect.width() * fraction).max(height), rect.height()),
        );
        painter.rect_filled(fill, radius, color);
        let highlight = egui::Rect::from_min_size(
            fill.min + vec2(2.0, 1.0),
            vec2((fill.width() - 4.0).max(0.0), 1.0),
        );
        painter.rect_filled(
            highlight,
            CornerRadius::same(1),
            Color32::from_white_alpha(44),
        );

        if active_shimmer && fraction < 0.995 && fill.width() > 28.0 {
            let time = ui.input(|i| i.time) as f32;
            let phase = (time * 0.85).fract();
            let sweep_w = (fill.width() * 0.28).clamp(18.0, 56.0);
            let sweep_x = motion::lerp(fill.left() - sweep_w, fill.right(), phase);
            let clipped_min = sweep_x.max(fill.left());
            let clipped_max = (sweep_x + sweep_w).min(fill.right());
            if clipped_max > clipped_min {
                let sheen = egui::Rect::from_min_max(
                    pos2(clipped_min, fill.top()),
                    pos2(clipped_max, fill.bottom()),
                );
                painter.rect_filled(
                    sheen,
                    radius,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 34),
                );
            }
            ui.ctx().request_repaint();
        }
    }
}

pub fn toggle_switch(ui: &mut Ui, p: &Palette, on: &mut bool) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(40.0, 22.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let ctx = ui.ctx();
    let target = if *on { 1.0 } else { 0.0 };
    let t = motion::spring(
        ctx,
        response.id.with("knob"),
        target,
        target,
        SpringConfig::SNAPPY,
    )
    .clamp(0.0, 1.0);
    let press_t = motion::transition_bool(
        ctx,
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.10,
        Curve::EaseOutStrong,
    );

    let painter = ui.painter();
    let off_track = if p.dark {
        p.input
    } else {
        Color32::from_rgb(0xDC, 0xDF, 0xE6)
    };
    let track = motion::lerp_color(off_track, p.accent, t);
    painter.rect_filled(rect, CornerRadius::same(11), track);
    if t < 0.95 && p.dark {
        painter.rect_stroke(
            rect,
            CornerRadius::same(11),
            Stroke::new(1.0, motion::with_alpha(p.stroke_strong, 1.0 - t)),
            StrokeKind::Inside,
        );
    }

    let x = motion::lerp(rect.left() + 11.0, rect.right() - 11.0, t);
    let knob_radius = 8.0 - 0.5 * press_t;
    let knob_color = if p.dark {
        motion::lerp_color(p.muted, Color32::WHITE, t)
    } else {
        Color32::WHITE
    };
    // Subtle iOS-like stretch width on press
    let knob_w = knob_radius * 2.0 + 3.0 * press_t;
    let knob_rect =
        egui::Rect::from_center_size(pos2(x, rect.center().y), vec2(knob_w, knob_radius * 2.0));
    painter.rect_filled(knob_rect, CornerRadius::same(8), knob_color);
    response
}

/// Draws a circular avatar image using a textured triangle fan + subtle rim stroke.
pub fn paint_avatar_texture(
    painter: &egui::Painter,
    center: egui::Pos2,
    size: f32,
    texture_id: egui::TextureId,
    dark: bool,
) {
    const SEGMENTS: usize = 48;
    let r = size * 0.5;
    let mut mesh = egui::Mesh::with_texture(texture_id);
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: pos2(0.5, 0.5),
        color: Color32::WHITE,
    });
    for i in 0..=SEGMENTS {
        let angle = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        let (sin_a, cos_a) = angle.sin_cos();
        mesh.vertices.push(egui::epaint::Vertex {
            pos: pos2(center.x + r * cos_a, center.y + r * sin_a),
            uv: pos2(0.5 + 0.5 * cos_a, 0.5 + 0.5 * sin_a),
            color: Color32::WHITE,
        });
    }
    for i in 1..=SEGMENTS as u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.circle_stroke(
        center,
        r - 0.5,
        Stroke::new(1.0, Color32::from_white_alpha(if dark { 46 } else { 80 })),
    );
}

pub fn avatar(ui: &mut Ui, p: &Palette, title: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_avatar(ui.painter(), p, rect.center(), size, title);
}

pub fn paint_avatar(
    painter: &egui::Painter,
    p: &Palette,
    center: egui::Pos2,
    size: f32,
    title: &str,
) {
    let palette = if p.dark {
        [
            Color32::from_rgb(0x4A, 0xA8, 0xDE),
            Color32::from_rgb(0x6D, 0x72, 0xE6),
            Color32::from_rgb(0x36, 0xB5, 0xC2),
            Color32::from_rgb(0xE0, 0x8A, 0x35),
            Color32::from_rgb(0xD6, 0x5B, 0x96),
            Color32::from_rgb(0x52, 0x8E, 0xD8),
        ]
    } else {
        [
            Color32::from_rgb(0x2B, 0x95, 0xEC),
            Color32::from_rgb(0x5E, 0x6A, 0xDF),
            Color32::from_rgb(0x23, 0xA6, 0xD5),
            Color32::from_rgb(0xE0, 0x8A, 0x35),
            Color32::from_rgb(0xD6, 0x5B, 0x96),
            Color32::from_rgb(0x7B, 0x61, 0xFF),
        ]
    };
    let hash = title.bytes().fold(0u32, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(byte as u32)
    });
    let fill = palette[(hash as usize) % palette.len()];
    let top_tint = fill.gamma_multiply(if p.dark { 0.88 } else { 0.92 });
    painter.circle_filled(center, size / 2.0, top_tint);
    painter.circle_stroke(
        center,
        size / 2.0 - 0.5,
        Stroke::new(1.0, Color32::from_white_alpha(if p.dark { 46 } else { 80 })),
    );
    let letters = initials(title);
    let galley = painter.layout_no_wrap(letters, theme::semibold(size * 0.37), Color32::WHITE);
    painter.galley(center - galley.size() / 2.0, galley, Color32::WHITE);
}

pub fn initials(title: &str) -> String {
    let mut chars = title
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>();
    if chars.is_empty() {
        chars = "?".into();
    }
    chars.to_uppercase()
}

pub fn field_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(
        RichText::new(text)
            .font(theme::semibold(12.0))
            .color(p.text),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_badge_formatting_handles_small_and_large_counts() {
        assert_eq!(format_unread_count(5), "5");
        assert_eq!(format_unread_count(999), "999");
        assert_eq!(format_unread_count(1200), "1.2K");
        assert_eq!(format_unread_count(1250), "1.2K");
        assert_eq!(format_unread_count(1350), "1.4K");
    }

    #[test]
    fn initials_handles_single_and_multi_word_titles() {
        assert_eq!(initials("All Chats"), "AC");
        assert_eq!(initials("Amar"), "A");
        assert_eq!(initials("   "), "?");
    }

    #[test]
    fn toggle_switch_marks_changed_on_click() {
        let ctx = egui::Context::default();
        let p = theme::ThemeMode::Light.palette();
        let mut on = false;
        let mut switch_center = egui::Pos2::ZERO;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let resp = toggle_switch(ui, p, &mut on);
            switch_center = resp.rect.center();
            assert!(!resp.changed());
        });
        out.textures_delta.clear();

        let mut press = egui::RawInput::default();
        press.events.push(egui::Event::PointerMoved(switch_center));
        press.events.push(egui::Event::PointerButton {
            pos: switch_center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out = ctx.run_ui(press, |ui| {
            let _ = toggle_switch(ui, p, &mut on);
        });
        out.textures_delta.clear();

        let mut release = egui::RawInput::default();
        release
            .events
            .push(egui::Event::PointerMoved(switch_center));
        release.events.push(egui::Event::PointerButton {
            pos: switch_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut changed = false;
        let mut out = ctx.run_ui(release, |ui| {
            let resp = toggle_switch(ui, p, &mut on);
            changed = resp.changed();
        });
        out.textures_delta.clear();
        assert!(changed);
        assert!(on);
    }
}
