//! Liquid-glass backdrop rendered by liquid-rust beneath the egui UI.
//!
//! The app itself stays egui: this module renders a GitHub-tinted wallpaper plus the
//! frosted, refracting glass slabs behind the sidebar, the conversation pane, the
//! inspector and the login card. The resulting texture is painted on egui's background
//! layer, so every translucent surface in the UI sits on top of real liquid glass.
#![forbid(unsafe_code)]

use eframe::egui;
use eframe::egui_wgpu::RenderState;
use liquid_rust::{
    Appearance, Frame, Glass as LiquidGlass, Material, Rect as GlassRect, Renderer, Scene, Shape,
};

use crate::theme::ThemeMode;

/// Gap between a panel edge and its glass slab, in points. The workspace
/// panels sit flush with the window edges; only the inner cards are rounded.
const PANEL_INSET: f32 = 0.0;
/// Corner radius of the workspace glass slabs, in points.
const PANEL_RADIUS: f32 = 0.0;
/// Corner radius of the login card's glass, matching the egui frame.
const LOGIN_RADIUS: f32 = 18.0;
/// Cap on the backdrop's pixel budget. The glass is soft and the wallpaper is smooth,
/// so rendering below native resolution is invisible while keeping window resizes cheap.
const MAX_BACKDROP_PIXELS: u64 = 2_200_000;

/// Last laid-out rectangles of the main surfaces, in points.
#[derive(Clone, Copy, Debug, Default)]
pub struct GlassLayout {
    pub sidebar: Option<egui::Rect>,
    pub center: Option<egui::Rect>,
    pub inspector: Option<egui::Rect>,
    pub login_card: Option<egui::Rect>,
}

/// Owns the optional wgpu backdrop. Does nothing when eframe runs without wgpu.
pub struct GlassBackdrop {
    render_state: Option<RenderState>,
    inner: Option<Inner>,
}

struct Inner {
    device: eframe::wgpu::Device,
    queue: eframe::wgpu::Queue,
    renderer: Renderer,
    scene: Scene,

    sidebar: Option<liquid_rust::GlassId>,
    center: Option<liquid_rust::GlassId>,
    inspector: Option<liquid_rust::GlassId>,
    login: Option<liquid_rust::GlassId>,
    sidebar_frame: Option<GlassRect>,
    center_frame: Option<GlassRect>,
    inspector_frame: Option<GlassRect>,
    login_frame: Option<GlassRect>,

    content: eframe::wgpu::Texture,
    content_view: eframe::wgpu::TextureView,
    target: eframe::wgpu::Texture,
    target_view: eframe::wgpu::TextureView,
    display: eframe::wgpu::Texture,
    display_view: eframe::wgpu::TextureView,
    texture_id: egui::TextureId,

    size: (u32, u32),
    scale: f32,
    theme: ThemeMode,
    dirty: bool,
    content_changed: bool,
}

impl GlassBackdrop {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self {
            render_state: cc.wgpu_render_state.clone(),
            inner: None,
        }
    }

    /// Fills the paint slot reserved by Self::reserve this frame.
    ///
    /// The root UI (and therefore every panel and widget) is painted into the
    /// background layer. Painting the backdrop afterwards would put the opaque
    /// wallpaper on top of the whole interface, so a placeholder is reserved
    /// before the panels are laid out and replaced with the finished glass
    /// image once this frame's panel rectangles are known.
    pub fn reserve(ctx: &egui::Context) -> egui::layers::ShapeIdx {
        ctx.layer_painter(egui::LayerId::background())
            .add(egui::Shape::Noop)
    }

    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        theme: ThemeMode,
        authenticated: bool,
        layout: &GlassLayout,
        slot: egui::layers::ShapeIdx,
    ) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let Some(rs) = self.render_state.clone() else {
            // Fallback for non-wgpu backends: paint a flat GitHub canvas instead of
            // leaving the transparent panels over an undefined background.
            painter.set(
                slot,
                egui::Shape::rect_filled(
                    ctx.content_rect(),
                    egui::CornerRadius::ZERO,
                    theme.palette().bg,
                ),
            );
            return;
        };

        let screen = ctx.content_rect();
        if screen.width() < 2.0 || screen.height() < 2.0 {
            painter.set(slot, egui::Shape::Noop);
            return;
        }
        let ppp = ctx.pixels_per_point().max(0.5);
        let physical = (
            (screen.width() * ppp).round().max(1.0) as u32,
            (screen.height() * ppp).round().max(1.0) as u32,
        );
        let (size, scale) = backdrop_size(physical, ppp);

        let theme_changed = self.inner.as_ref().is_none_or(|inner| inner.theme != theme);
        if self.inner.is_none() {
            self.inner = Some(Inner::new(&rs, size, scale, theme));
        }
        let inner = self.inner.as_mut().expect("just created");
        if inner.size != size {
            inner.resize(&rs, size, scale);
        } else if (inner.scale - scale).abs() > 0.001 {
            inner.scale = scale;
            inner.dirty = true;
        }
        if theme_changed {
            inner.set_theme(&rs, theme);
        }

        inner.scene.appearance = Appearance {
            dark: theme == ThemeMode::Dark,
            transparency: 0.5,
            reduce_transparency: false,
            increase_contrast: true,
            reduce_motion: true,
            adapt_to_content: false,
        };
        let layout_changed = inner.sync_layout(layout, authenticated, screen);
        inner.tick_and_render(ctx, layout_changed);
        painter.set(
            slot,
            egui::Shape::image(
                inner.texture_id,
                screen,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            ),
        );
    }
}

impl Inner {
    fn new(rs: &RenderState, size: (u32, u32), scale: f32, theme: ThemeMode) -> Self {
        let (content, content_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8UnormSrgb,
            eframe::wgpu::TextureUsages::TEXTURE_BINDING | eframe::wgpu::TextureUsages::COPY_DST,
            "liquid-glass content",
        );
        let (target, target_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8UnormSrgb,
            eframe::wgpu::TextureUsages::RENDER_ATTACHMENT
                | eframe::wgpu::TextureUsages::TEXTURE_BINDING
                | eframe::wgpu::TextureUsages::COPY_SRC,
            "liquid-glass target",
        );
        let (display, display_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8Unorm,
            eframe::wgpu::TextureUsages::TEXTURE_BINDING | eframe::wgpu::TextureUsages::COPY_DST,
            "liquid-glass display",
        );
        let pixels = wallpaper(theme, size);
        write_texture(&rs.queue, &content, size, &pixels);

        let texture_id = rs.renderer.write().register_native_texture(
            &rs.device,
            &display_view,
            eframe::wgpu::FilterMode::Linear,
        );

        let mut scene = Scene::new();
        scene.physics = false;
        scene.glass_on_glass = false;

        let mut inner = Self {
            device: rs.device.clone(),
            queue: rs.queue.clone(),
            renderer: Renderer::new(&rs.device, eframe::wgpu::TextureFormat::Rgba8UnormSrgb),
            scene,
            sidebar: None,
            center: None,
            inspector: None,
            login: None,
            sidebar_frame: None,
            center_frame: None,
            inspector_frame: None,
            login_frame: None,
            content,
            content_view,
            target,
            target_view,
            display,
            display_view,
            texture_id,
            size,
            scale,
            theme,
            dirty: true,
            content_changed: true,
        };
        inner.scene.appearance.dark = theme == ThemeMode::Dark;
        inner
    }

    fn resize(&mut self, rs: &RenderState, size: (u32, u32), scale: f32) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let (content, content_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8UnormSrgb,
            eframe::wgpu::TextureUsages::TEXTURE_BINDING | eframe::wgpu::TextureUsages::COPY_DST,
            "liquid-glass content",
        );
        let (target, target_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8UnormSrgb,
            eframe::wgpu::TextureUsages::RENDER_ATTACHMENT
                | eframe::wgpu::TextureUsages::TEXTURE_BINDING
                | eframe::wgpu::TextureUsages::COPY_SRC,
            "liquid-glass target",
        );
        let (display, display_view) = make_texture(
            &rs.device,
            size,
            eframe::wgpu::TextureFormat::Rgba8Unorm,
            eframe::wgpu::TextureUsages::TEXTURE_BINDING | eframe::wgpu::TextureUsages::COPY_DST,
            "liquid-glass display",
        );
        let pixels = wallpaper(self.theme, size);
        write_texture(&rs.queue, &content, size, &pixels);
        rs.renderer.write().update_egui_texture_from_wgpu_texture(
            &rs.device,
            &display_view,
            eframe::wgpu::FilterMode::Linear,
            self.texture_id,
        );

        self.content = content;
        self.content_view = content_view;
        self.target = target;
        self.target_view = target_view;
        self.display = display;
        self.display_view = display_view;
        self.size = size;
        self.scale = scale;
        self.dirty = true;
        self.content_changed = true;
    }

    fn set_theme(&mut self, rs: &RenderState, theme: ThemeMode) {
        self.theme = theme;
        self.scene.appearance.dark = theme == ThemeMode::Dark;
        let pixels = wallpaper(theme, self.size);
        write_texture(&rs.queue, &self.content, self.size, &pixels);
        self.dirty = true;
        self.content_changed = true;
    }

    /// Reconciles the glass scene with this frame's panel rectangles.
    ///
    /// Returns `true` when any slab was added, removed or moved. The backdrop
    /// texture only renders when this (or the theme/size) changes, so without
    /// this signal a window resize would leave the old slab outlines painted
    /// at the previous panel positions.
    fn sync_layout(
        &mut self,
        layout: &GlassLayout,
        authenticated: bool,
        screen: egui::Rect,
    ) -> bool {
        // The rects come from the frame that just laid the panels out, so there is
        // nothing to guess: a missing rect means the surface is not on screen
        // (collapsed sidebar, closed inspector, login screen).
        let sidebar = if authenticated { layout.sidebar } else { None };
        let center = if authenticated { layout.center } else { None };
        let inspector = if authenticated {
            layout.inspector
        } else {
            None
        };
        let mut changed = false;
        changed |= sync_slab(
            &mut self.scene,
            &mut self.sidebar,
            &mut self.sidebar_frame,
            sidebar,
            PANEL_INSET,
            PANEL_RADIUS,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.center,
            &mut self.center_frame,
            center,
            PANEL_INSET,
            PANEL_RADIUS,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.inspector,
            &mut self.inspector_frame,
            inspector,
            PANEL_INSET,
            PANEL_RADIUS,
        );
        let login = if authenticated {
            None
        } else {
            Some(
                layout
                    .login_card
                    .unwrap_or_else(|| default_login_card(screen)),
            )
        };
        changed |= sync_slab(
            &mut self.scene,
            &mut self.login,
            &mut self.login_frame,
            login,
            0.0,
            LOGIN_RADIUS,
        );
        changed
    }

    fn tick_and_render(&mut self, ctx: &egui::Context, layout_changed: bool) {
        let dt = ctx.input(|input| input.stable_dt).clamp(0.001, 0.1);
        if self.scene.update(dt) {
            self.dirty = true;
            ctx.request_repaint();
        }
        // A layout change must always re-render even though the physics system is
        // disabled: otherwise the glass keeps the outlines of the previous size.
        if !self.dirty && !layout_changed {
            return;
        }

        let mut encoder =
            self.device
                .create_command_encoder(&eframe::wgpu::CommandEncoderDescriptor {
                    label: Some("liquid-glass encoder"),
                });
        self.renderer.render(
            &self.device,
            &self.queue,
            &mut encoder,
            &Frame {
                content: &self.content_view,
                target: &self.target_view,
                size: self.size,
                scale: self.scale,
                content_changed: self.content_changed,
            },
            &self.scene,
        );
        encoder.copy_texture_to_texture(
            eframe::wgpu::TexelCopyTextureInfo {
                texture: &self.target,
                mip_level: 0,
                origin: eframe::wgpu::Origin3d::ZERO,
                aspect: eframe::wgpu::TextureAspect::All,
            },
            eframe::wgpu::TexelCopyTextureInfo {
                texture: &self.display,
                mip_level: 0,
                origin: eframe::wgpu::Origin3d::ZERO,
                aspect: eframe::wgpu::TextureAspect::All,
            },
            eframe::wgpu::Extent3d {
                width: self.size.0,
                height: self.size.1,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        self.dirty = false;
        self.content_changed = false;
    }
}

/// Adds, moves or removes one glass slab; `true` when the scene changed.
fn sync_slab(
    scene: &mut Scene,
    id: &mut Option<liquid_rust::GlassId>,
    current: &mut Option<GlassRect>,
    rect: Option<egui::Rect>,
    inset: f32,
    radius: f32,
) -> bool {
    let Some(rect) = rect else {
        let changed = id.is_some() || current.is_some();
        if let Some(id) = id.take() {
            scene.remove(id);
        }
        *current = None;
        return changed;
    };
    let width = (rect.width() - inset * 2.0).max(2.0);
    let height = (rect.height() - inset * 2.0).max(2.0);
    if width < 6.0 || height < 6.0 {
        let changed = id.is_some() || current.is_some();
        if let Some(id) = id.take() {
            scene.remove(id);
        }
        *current = None;
        return changed;
    }
    let frame = GlassRect::new(rect.left() + inset, rect.top() + inset, width, height);
    if current.is_some_and(|old| {
        (old.x - frame.x).abs() < 0.05
            && (old.y - frame.y).abs() < 0.05
            && (old.width - frame.width).abs() < 0.05
            && (old.height - frame.height).abs() < 0.05
    }) {
        return false;
    }
    let material = Material {
        frost: 9.0,
        refraction: 0.9,
        depth: 44.0,
        specular: 0.48,
        splay: 0.3,
        ..Material::regular()
    };
    match *id {
        Some(existing) => {
            scene.set_frame(existing, frame);
            scene.set_material(existing, material);
        }
        None => {
            let glass = LiquidGlass::new(frame)
                .shape(Shape::Rounded(radius))
                .material(material)
                .z(0);
            *id = Some(scene.add(glass));
        }
    }
    *current = Some(frame);
    true
}

fn default_login_card(screen: egui::Rect) -> egui::Rect {
    let available = screen.size();
    let card_w = 900.0_f32.min(available.x - 48.0).max(740.0);
    let card_h = 560.0_f32.min(available.y - 48.0).max(500.0);
    egui::Rect::from_center_size(screen.center(), egui::vec2(card_w, card_h))
}

fn backdrop_size(physical: (u32, u32), ppp: f32) -> ((u32, u32), f32) {
    let pixels = u64::from(physical.0) * u64::from(physical.1);
    if pixels <= MAX_BACKDROP_PIXELS {
        return (physical, ppp);
    }
    let factor = (MAX_BACKDROP_PIXELS as f64 / pixels as f64).sqrt() as f32;
    let size = (
        ((physical.0 as f32 * factor) as u32).max(1),
        ((physical.1 as f32 * factor) as u32).max(1),
    );
    (size, ppp * factor)
}

fn make_texture(
    device: &eframe::wgpu::Device,
    size: (u32, u32),
    format: eframe::wgpu::TextureFormat,
    usage: eframe::wgpu::TextureUsages,
    label: &str,
) -> (eframe::wgpu::Texture, eframe::wgpu::TextureView) {
    let texture = device.create_texture(&eframe::wgpu::TextureDescriptor {
        label: Some(label),
        size: eframe::wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: eframe::wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    });
    let view = texture.create_view(&eframe::wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn write_texture(
    queue: &eframe::wgpu::Queue,
    texture: &eframe::wgpu::Texture,
    size: (u32, u32),
    pixels: &[u8],
) {
    queue.write_texture(
        eframe::wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: eframe::wgpu::Origin3d::ZERO,
            aspect: eframe::wgpu::TextureAspect::All,
        },
        pixels,
        eframe::wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * 4),
            rows_per_image: Some(size.1),
        },
        eframe::wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

fn wallpaper(mode: ThemeMode, size: (u32, u32)) -> Vec<u8> {
    let (w, h) = (size.0.max(1), size.1.max(1));
    let wf = w as f32;
    let hf = h as f32;
    let min_dim = wf.min(hf).max(1.0);
    let dark = mode == ThemeMode::Dark;
    let base = if dark {
        [0x24, 0x29, 0x2E]
    } else {
        [0xFA, 0xFB, 0xFC]
    };
    // GitHub-tinted aurora: a green corner glow anchors the brand, with blue and
    // violet counterweights that the glass slabs can refract at their edges.
    let glows: &[(f32, f32, f32, f32, [f32; 3])] = if dark {
        &[
            (0.94, 0.64, 0.34, 0.42, [45.0, 186.0, 78.0]),
            (0.58, 1.02, 0.30, 0.12, [45.0, 186.0, 78.0]),
            (0.98, 0.08, 0.36, 0.22, [56.0, 139.0, 253.0]),
            (0.47, 1.04, 0.40, 0.26, [163.0, 113.0, 247.0]),
            (0.05, 0.05, 0.62, 0.30, [56.0, 139.0, 253.0]),
        ]
    } else {
        &[
            (0.94, 0.64, 0.34, 0.40, [45.0, 164.0, 78.0]),
            (0.58, 1.02, 0.30, 0.10, [45.0, 164.0, 78.0]),
            (0.98, 0.08, 0.36, 0.20, [9.0, 105.0, 218.0]),
            (0.47, 1.07, 0.42, 0.28, [130.0, 80.0, 223.0]),
            (0.05, 0.04, 0.64, 0.28, [9.0, 105.0, 218.0]),
        ]
    };

    // Smooth fields (base colour, glows, sheen and vignette) are evaluated on a
    // coarse grid and bilinearly sampled. Running exp() per native pixel made
    // every live-resize frame take tens of milliseconds; these fields change
    // slowly enough that a fourth-resolution grid is indistinguishable.
    const SMOOTH_STEP: u32 = 4;
    let sw = w.div_ceil(SMOOTH_STEP).max(1);
    let sh = h.div_ceil(SMOOTH_STEP).max(1);
    let mut smooth = Vec::with_capacity((sw * sh) as usize);
    for sy in 0..sh {
        for sx in 0..sw {
            let fx = (((sx as f32 + 0.5) * SMOOTH_STEP as f32) as u32).min(w - 1) as f32 + 0.5;
            let fy = (((sy as f32 + 0.5) * SMOOTH_STEP as f32) as u32).min(h - 1) as f32 + 0.5;

            let mut color = [base[0] as f32, base[1] as f32, base[2] as f32];

            for &(cx, cy, radius, strength, glow) in glows {
                let dx = fx - cx * wf;
                let dy = fy - cy * hf;
                let r = radius * min_dim;
                let falloff = (-(dx * dx + dy * dy) / (r * r)).exp();
                let a = strength * falloff;
                color[0] = color[0] * (1.0 - a) + glow[0] * a;
                color[1] = color[1] * (1.0 - a) + glow[1] * a;
                color[2] = color[2] * (1.0 - a) + glow[2] * a;
            }

            let nx = fx / wf;
            let ny = fy / hf;

            // A broad top-left sheen gives the glass rim something to catch.
            let sheen = (1.0 - (nx * 0.75 + ny * 0.55).min(1.0)).powi(3);
            if dark {
                color[0] += 6.0 * sheen;
                color[1] += 7.0 * sheen;
                color[2] += 6.0 * sheen;
            } else {
                let lift = 1.0 - (nx * 0.4 + ny * 0.35).min(1.0);
                color[0] += 1.4 * lift;
                color[1] += 1.4 * lift;
                color[2] += 2.2 * lift;
            }

            let dx = nx - 0.5;
            let dy = ny - 0.5;
            let vignette = 1.0 - (dx * dx + dy * dy) * if dark { 0.14 } else { 0.05 };
            color[0] *= vignette;
            color[1] *= vignette;
            color[2] *= vignette;

            smooth.push(color);
        }
    }

    let step = SMOOTH_STEP as f32;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let fy = y as f32 + 0.5;
        let gy = (fy / step - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = gy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = gy - y0 as f32;

        for x in 0..w {
            let fx = x as f32 + 0.5;
            let gx = (fx / step - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = gx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = gx - x0 as f32;

            let c00 = smooth[(y0 * sw + x0) as usize];
            let c10 = smooth[(y0 * sw + x1) as usize];
            let c01 = smooth[(y1 * sw + x0) as usize];
            let c11 = smooth[(y1 * sw + x1) as usize];
            let mut color = [0.0; 3];
            for i in 0..3 {
                let top = c00[i] * (1.0 - tx) + c10[i] * tx;
                let bottom = c01[i] * (1.0 - tx) + c11[i] * tx;
                color[i] = top * (1.0 - ty) + bottom * ty;
            }

            // Fine dot lattice for the glass to bend; quiet enough to read as texture.
            let dot_x = (fx % 22.0) - 11.0;
            let dot_y = (fy % 22.0) - 11.0;
            if dot_x * dot_x + dot_y * dot_y < 1.2 {
                if dark {
                    color[0] += 9.0;
                    color[1] += 10.0;
                    color[2] += 10.0;
                } else {
                    color[0] -= 6.0;
                    color[1] -= 6.0;
                    color[2] -= 5.0;
                }
            }

            let noise = hash01(x, y) * 2.0 - 1.0;
            color[0] += noise;
            color[1] += noise;
            color[2] += noise;

            out.extend_from_slice(&[
                color[0].clamp(0.0, 255.0) as u8,
                color[1].clamp(0.0, 255.0) as u8,
                color[2].clamp(0.0, 255.0) as u8,
                255,
            ]);
        }
    }
    out
}
fn hash01(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(0x8DA6_B343) ^ y.wrapping_mul(0xD816_3841);
    h ^= h >> 13;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 16;
    (h & 0xFFFF) as f32 / 65535.0
}
