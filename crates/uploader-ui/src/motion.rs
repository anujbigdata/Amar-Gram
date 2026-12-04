//! Design-engineered motion primitives: custom cubic-bezier curves,
//! interruptible transitions, and damped spring physics.
#![forbid(unsafe_code)]

use egui::{Color32, Context, Id, Rect};

/// Animation curves aligned with Emil Kowalski's design engineering principles:
/// strong ease-out for entering/exiting/feedback, and never ease-in for UI interactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// `cubic-bezier(0.23, 1, 0.32, 1)` — fast initial response, silky settle.
    EaseOutStrong,
    /// `cubic-bezier(0.77, 0, 0.175, 1)` — smooth cross-dissolve / sliding transition.
    EaseInOutStrong,
    /// iOS-style drawer / sheet motion (`cubic-bezier(0.32, 0.72, 0, 1)`).
    Drawer,
}

impl Curve {
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::EaseOutStrong => cubic_bezier_y(0.23, 1.0, 0.32, 1.0, t),
            Self::EaseInOutStrong => cubic_bezier_y(0.77, 0.0, 0.175, 1.0, t),
            Self::Drawer => cubic_bezier_y(0.32, 0.72, 0.0, 1.0, t),
        }
    }
}

/// Evaluates a 1D cubic-bezier easing curve `y(x)` where `x = t in [0, 1]`.
pub fn cubic_bezier_y(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        let sampled_x = bezier_component(x1, x2, mid);
        if sampled_x < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let u = 0.5 * (lo + hi);
    bezier_component(y1, y2, u)
}

#[inline]
fn bezier_component(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

#[derive(Debug, Clone, Copy)]
struct TransitionState {
    start_value: f32,
    current_value: f32,
    target_value: f32,
    start_time: f64,
    duration: f32,
}

/// Interruptible target-based eased transition stored in egui's temporary memory.
/// Retargeting mid-flight smoothly starts from the current interpolated position
/// without jumping or restarting from zero.
pub fn transition(
    ctx: &Context,
    id: Id,
    target: f32,
    initial: f32,
    duration_secs: f32,
    curve: Curve,
) -> f32 {
    let now = ctx.input(|i| i.time);
    let duration = duration_secs.max(0.001);

    let state = ctx.data_mut(|data| {
        let mut entry = data
            .get_temp::<TransitionState>(id)
            .unwrap_or(TransitionState {
                start_value: initial,
                current_value: initial,
                target_value: initial,
                start_time: now,
                duration,
            });

        if (entry.target_value - target).abs() > 0.0005 {
            entry.start_value = entry.current_value;
            entry.target_value = target;
            entry.start_time = now;
            entry.duration = duration;
        }

        let elapsed = (now - entry.start_time).max(0.0) as f32;
        let progress = (elapsed / entry.duration).clamp(0.0, 1.0);
        let eased = curve.sample(progress);
        entry.current_value = entry.start_value + (entry.target_value - entry.start_value) * eased;

        if progress >= 1.0 {
            entry.current_value = entry.target_value;
        }

        data.insert_temp(id, entry);
        entry
    });

    if (state.current_value - state.target_value).abs() > 0.0005 {
        ctx.request_repaint();
    }

    state.current_value
}

/// Convenience wrapper for boolean state transitions (0.0 -> 1.0).
pub fn transition_bool(ctx: &Context, id: Id, on: bool, duration_secs: f32, curve: Curve) -> f32 {
    let target = if on { 1.0 } else { 0.0 };
    transition(ctx, id, target, target, duration_secs, curve)
}

/// Entrance transition that starts at `from` when first seen and animates toward `target`.
pub fn transition_enter(
    ctx: &Context,
    id: Id,
    target: f32,
    from: f32,
    duration_secs: f32,
    curve: Curve,
) -> f32 {
    transition(ctx, id, target, from, duration_secs, curve)
}

/// Resets a transition state so the next frame replays from `from`.
pub fn reset(ctx: &Context, id: Id) {
    ctx.data_mut(|data| data.remove::<TransitionState>(id));
}

#[derive(Debug, Clone, Copy)]
pub struct SpringConfig {
    pub stiffness: f32,
    pub damping: f32,
}

impl SpringConfig {
    /// Crisp interactive controls (segmented pills, switches).
    pub const SNAPPY: Self = Self {
        stiffness: 460.0,
        damping: 36.0,
    };

    /// Smooth sheets, progress values, and drawers.
    pub const GENTLE: Self = Self {
        stiffness: 280.0,
        damping: 30.0,
    };
}

#[derive(Debug, Clone, Copy)]
struct SpringState {
    value: f32,
    velocity: f32,
    last_time: f64,
}

/// Damped spring interpolation that preserves velocity across interruptions.
pub fn spring(ctx: &Context, id: Id, target: f32, initial: f32, config: SpringConfig) -> f32 {
    let now = ctx.input(|i| i.time);
    let state = ctx.data_mut(|data| {
        let mut entry = data.get_temp::<SpringState>(id).unwrap_or(SpringState {
            value: initial,
            velocity: 0.0,
            last_time: now,
        });

        let dt = ((now - entry.last_time) as f32).clamp(0.0, 0.05);
        entry.last_time = now;

        if dt > 0.0 {
            let steps = ((dt / 0.004).ceil() as usize).clamp(1, 16);
            let sub_dt = dt / steps as f32;
            for _ in 0..steps {
                let displacement = entry.value - target;
                let force = -config.stiffness * displacement - config.damping * entry.velocity;
                entry.velocity += force * sub_dt;
                entry.value += entry.velocity * sub_dt;
            }
        }

        if (entry.value - target).abs() < 0.0005 && entry.velocity.abs() < 0.002 {
            entry.value = target;
            entry.velocity = 0.0;
        }

        data.insert_temp(id, entry);
        entry
    });

    if (state.value - target).abs() > 0.0005 || state.velocity.abs() > 0.002 {
        ctx.request_repaint();
    }

    state.value
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Smooth RGBA color interpolation.
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let r = lerp(a.r() as f32, b.r() as f32, t).round() as u8;
    let g = lerp(a.g() as f32, b.g() as f32, t).round() as u8;
    let bl = lerp(a.b() as f32, b.b() as f32, t).round() as u8;
    let al = lerp(a.a() as f32, b.a() as f32, t).round() as u8;
    Color32::from_rgba_unmultiplied(r, g, bl, al)
}

/// Multiplies a color's alpha channel cleanly without distorting RGB channels.
#[inline]
pub fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    let a = (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Scales a rectangle around its center (used for `:active` 0.97 press feedback).
#[inline]
pub fn scale_rect(rect: Rect, scale: f32) -> Rect {
    let size = rect.size() * scale;
    Rect::from_center_size(rect.center(), size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn strong_ease_out_is_monotonic_and_snappy() {
        assert_eq!(Curve::EaseOutStrong.sample(0.0), 0.0);
        assert_eq!(Curve::EaseOutStrong.sample(1.0), 1.0);
        let early = Curve::EaseOutStrong.sample(0.25);
        let mid = Curve::EaseOutStrong.sample(0.5);
        assert!(
            early > 0.55,
            "ease-out should accelerate immediately: {early}"
        );
        assert!(mid > early && mid < 1.0);
    }

    #[test]
    fn scale_rect_preserves_center() {
        let rect = Rect::from_center_size(pos2(100.0, 50.0), vec2(200.0, 40.0));
        let scaled = scale_rect(rect, 0.97);
        assert_eq!(scaled.center(), rect.center());
        assert!((scaled.width() - 194.0).abs() < 0.01);
    }
}
