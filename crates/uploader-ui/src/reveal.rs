//! A circular, interruptible dark/light reveal.
//!
//! egui can only clip rectangles, so re-rendering the whole interface under a second
//! palette would need duplicate widget ids and duplicate input handling. Instead the
//! frame that is on screen at the moment of the click is read back once from the GPU,
//! and the freshly themed interface is painted underneath it. The frozen frame is then
//! masked with an expanding circular hole: the theme swaps instantly, but the old face
//! of the window is peeled away from the toggle outwards.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{
    Color32, ColorImage, Context, Id, ImageData, LayerId, Mesh, Order, Pos2, Rect, TextureHandle,
    TextureOptions, epaint::Vertex, pos2,
};

use crate::motion::Curve;
use crate::theme::ThemeMode;

/// How long the wipe takes from the first revealed pixel to the last.
const REVEAL_SECONDS: f64 = 0.36;
/// Softening of the circular edge, in points.
const EDGE_FEATHER: f32 = 1.5;
/// Enough segments that the rim stays perfectly round at 4K.
const RING_SEGMENTS: usize = 144;
/// If the GPU never returns the frame, commit the theme instead of hanging.
const CAPTURE_TIMEOUT_SECONDS: f64 = 0.9;

/// State machine for the circular theme wipe.
pub struct ThemeReveal {
    displayed: ThemeMode,
    pending: Option<PendingCapture>,
    snapshot: Option<Snapshot>,
    elapsed: f64,
    last_tick: f64,
    /// Frames to let the freshly themed interface paint once before the clock starts.
    /// The first themed repaint is the expensive one (style + text layout); keeping the
    /// frozen frame at radius zero over it hides the hitch behind a perfectly still image.
    warmup: u8,
}

struct PendingCapture {
    image: Arc<Mutex<Option<Arc<ColorImage>>>>,
    requested_at: f64,
    target: ThemeMode,
    origin: Pos2,
    rect: Rect,
}

struct Snapshot {
    texture: TextureHandle,
    rect: Rect,
    origin: Pos2,
}

impl ThemeReveal {
    pub fn new(mode: ThemeMode) -> Self {
        Self {
            displayed: mode,
            pending: None,
            snapshot: None,
            elapsed: 0.0,
            last_tick: 0.0,
            warmup: 0,
        }
    }

    /// The theme the interface is currently showing.
    #[cfg(test)]
    pub fn displayed(&self) -> ThemeMode {
        self.displayed
    }

    /// Switch toward `target`, sweeping out of `origin` (the toggle button).
    ///
    /// The current frame is captured first. Until it arrives the old theme stays on
    /// screen untouched, so no frame ever flashes the new palette without the wipe.
    pub fn begin(&mut self, ctx: &Context, target: ThemeMode, origin: Pos2) {
        let now = ctx.input(|input| input.time);
        if target == self.displayed {
            // Two toggles in one gesture cancel out: settle immediately.
            self.pending = None;
            self.snapshot = None;
            self.warmup = 0;
            self.elapsed = REVEAL_SECONDS;
            ctx.request_repaint();
            return;
        }
        if let Some(pending) = self.pending.as_mut() {
            // The frame we are waiting for still shows `displayed`, so it remains valid;
            // only the destination changes.
            pending.target = target;
            pending.origin = origin;
            pending.rect = ctx.content_rect();
            ctx.request_repaint();
            return;
        }
        let image = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&image);
        let repaint = ctx.clone();
        ctx.request_screenshot(move |frame| {
            if let Ok(mut current) = slot.lock() {
                *current = Some(frame);
            }
            repaint.request_repaint();
        });
        self.pending = Some(PendingCapture {
            image,
            requested_at: now,
            target,
            origin,
            rect: ctx.content_rect(),
        });
        ctx.request_repaint();
    }

    /// Advance the state machine. Returns the new theme when the live interface must
    /// be repainted with it.
    pub fn update(&mut self, ctx: &Context) -> Option<ThemeMode> {
        let now = ctx.input(|input| input.time);

        if self.pending.is_some() {
            let captured = self
                .pending
                .as_ref()
                .and_then(|pending| pending.image.lock().ok().and_then(|mut slot| slot.take()));

            if let Some(frame) = captured {
                let pending = self.pending.take().expect("pending capture just checked");
                let texture = ctx.load_texture(
                    "theme-reveal-snapshot",
                    ImageData::Color(frame),
                    TextureOptions::LINEAR,
                );
                self.snapshot = Some(Snapshot {
                    texture,
                    rect: pending.rect,
                    origin: pending.origin,
                });
                self.displayed = pending.target;
                self.elapsed = 0.0;
                self.last_tick = now;
                self.warmup = 1;
                ctx.request_repaint();
                return Some(self.displayed);
            }

            let timed_out = self
                .pending
                .as_ref()
                .is_some_and(|pending| now - pending.requested_at > CAPTURE_TIMEOUT_SECONDS);
            if timed_out {
                let target = self.pending.take().map(|pending| pending.target);
                self.snapshot = None;
                self.elapsed = REVEAL_SECONDS;
                self.last_tick = now;
                self.warmup = 0;
                if let Some(target) = target {
                    self.displayed = target;
                    return Some(target);
                }
            }
            // The screenshot callback wakes us as soon as the frame lands; this timer
            // only keeps the timeout alive without spinning a full redraw every frame.
            ctx.request_repaint_after(Duration::from_millis(16));
            return None;
        }

        let snapshot = self.snapshot.as_ref()?;
        // A resized window can no longer be covered by the frozen frame; settle instead.
        if (ctx.content_rect().size() - snapshot.rect.size()).length() > 1.0 {
            self.snapshot = None;
            self.warmup = 0;
            self.elapsed = REVEAL_SECONDS;
            return None;
        }

        if self.warmup > 0 {
            // The themed frame is on screen now (under the still-covering snapshot);
            // start the clock only once that paint has been presented.
            self.warmup -= 1;
            if self.warmup == 0 {
                self.last_tick = now;
            }
            ctx.request_repaint();
            return None;
        }

        let delta = (now - self.last_tick).clamp(0.0, 0.1);
        self.last_tick = now;
        self.elapsed = (self.elapsed + delta).min(REVEAL_SECONDS);
        if self.elapsed >= REVEAL_SECONDS {
            self.snapshot = None;
        } else {
            ctx.request_repaint();
        }
        None
    }

    /// Paint the frozen old frame above the new interface, leaving a round hole.
    pub fn paint(&self, ctx: &Context) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let rect = snapshot.rect;
        if rect.width() <= 1.0 || rect.height() <= 1.0 {
            return;
        }

        let progress = Curve::EaseInOutStrong.sample((self.elapsed / REVEAL_SECONDS) as f32);
        let outer = max_radius(rect, snapshot.origin) + EDGE_FEATHER;
        let radius = progress * max_radius(rect, snapshot.origin);
        let inner = radius.max(0.0);
        let feathered = (inner + EDGE_FEATHER).min(outer);
        let radii = [inner, feathered, outer];

        let mut mesh = Mesh::with_texture(snapshot.texture.id());
        let inv_w = 1.0 / rect.width();
        let inv_h = 1.0 / rect.height();
        for (ring, ring_radius) in radii.iter().enumerate() {
            let alpha = if ring == 0 { 0 } else { 255 };
            let color = Color32::from_white_alpha(alpha);
            for step in 0..=RING_SEGMENTS {
                let angle = step as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
                let position = pos2(
                    snapshot.origin.x + angle.cos() * ring_radius,
                    snapshot.origin.y + angle.sin() * ring_radius,
                );
                // Deliberately unclamped: the outer ring lies beyond the window, and
                // clamping its UVs would warp every triangle that reaches the screen edge.
                // The sampler clamps to edge texels where these fall outside the frame.
                let uv = pos2(
                    (position.x - rect.left()) * inv_w,
                    (position.y - rect.top()) * inv_h,
                );
                mesh.vertices.push(Vertex {
                    pos: position,
                    uv,
                    color,
                });
            }
        }

        let stride = (RING_SEGMENTS + 1) as u32;
        for band in 0..2u32 {
            for step in 0..RING_SEGMENTS as u32 {
                let near = band * stride + step;
                let far = near + stride;
                mesh.add_triangle(near, near + 1, far);
                mesh.add_triangle(near + 1, far + 1, far);
            }
        }

        ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("theme-reveal")))
            .add(mesh);
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        self.pending.is_none() && self.snapshot.is_none()
    }
}

fn max_radius(rect: Rect, origin: Pos2) -> f32 {
    [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ]
    .into_iter()
    .map(|corner| corner.distance(origin))
    .fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radius_reaches_every_corner() {
        let rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 840.0));
        let radius = max_radius(rect, pos2(1241.0, 35.0));
        for corner in [
            rect.left_top(),
            rect.right_top(),
            rect.left_bottom(),
            rect.right_bottom(),
        ] {
            assert!(corner.distance(pos2(1241.0, 35.0)) <= radius);
        }
        assert!(radius > 1400.0);
    }

    #[test]
    fn starts_settled() {
        let reveal = ThemeReveal::new(ThemeMode::Dark);
        assert_eq!(reveal.displayed(), ThemeMode::Dark);
        assert!(reveal.is_idle());
    }
}
