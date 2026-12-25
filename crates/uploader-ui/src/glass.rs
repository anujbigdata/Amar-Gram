//! Dual-layer Liquid Glass renderer for Windows 11:
//! - GPU refraction, frost pyramid, chromatic dispersion, specular rim, and spring lenses via `liquid-rust`
//! - Native Windows 11 DWM Acrylic / Mica backdrop compositing underneath the transparent swapchain.
#![forbid(unsafe_code)]

use eframe::egui;
use eframe::egui_wgpu::RenderState;
use liquid_rust::{
    Appearance, Color, Frame, Glass as LiquidGlass, Material, Rect as GlassRect, Renderer, Scene,
    Shape, Spring, Vec2,
};
use uploader_win_glass::WinBackdrop;

use crate::theme::ThemeMode;

const LOGIN_RADIUS: f32 = 18.0;
const WORKSPACE_PANEL_RADIUS: f32 = 18.0;
const WORKSPACE_CARD_RADIUS: f32 = 16.0;
const FOLDER_PILL_RADIUS: f32 = 14.0;
/// Cap on the backdrop's pixel budget so resizing stays fast even at 4K.
const MAX_BACKDROP_PIXELS: u64 = 2_200_000;
const MAX_WORKSPACE_CARDS: usize = 8;

/// Last laid-out sign-in card, in points.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoginLayout {
    pub card: Option<egui::Rect>,
}

/// Last laid-out signed-in Liquid Glass regions, in points.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceGlassLayout {
    pub sidebar_panel: Option<egui::Rect>,
    pub inspector_panel: Option<egui::Rect>,
    pub folder_active_pill: Option<egui::Rect>,
    pub search_pill: Option<egui::Rect>,
    pub tab_capsule: Option<egui::Rect>,
    pub tab_active_pill: Option<egui::Rect>,
    pub status_pill: Option<egui::Rect>,
    pub workspace_cards: Vec<egui::Rect>,
}

#[derive(Clone, Copy)]
enum SlabShape {
    Rounded(f32),
    Capsule,
}

#[derive(Clone, Copy)]
enum SlabStyle {
    RegularPanel,
    CardPanel,
    ClearBar,
    ActiveTint {
        color: Color,
        frost: f32,
        refraction: f32,
        depth: f32,
        spring_glide: bool,
    },
}

#[derive(Default)]
struct ManagedSlab {
    id: Option<liquid_rust::GlassId>,
    frame: Option<GlassRect>,
}

/// Owns the optional wgpu Liquid Glass scene. Falls back gracefully if eframe runs without wgpu.
pub struct GlassBackdrop {
    render_state: Option<RenderState>,
    inner: Option<Inner>,
}

struct Inner {
    device: eframe::wgpu::Device,
    queue: eframe::wgpu::Queue,
    renderer: Renderer,
    scene: Scene,

    login: ManagedSlab,
    sidebar_panel: ManagedSlab,
    inspector_panel: ManagedSlab,
    folder_active_pill: ManagedSlab,
    search_pill: ManagedSlab,
    tab_capsule: ManagedSlab,
    tab_active_pill: ManagedSlab,
    status_pill: ManagedSlab,
    workspace_cards: Vec<ManagedSlab>,

    pointer_was_down: bool,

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
    dark_wallpaper: Option<Vec<u8>>,
    light_wallpaper: Option<Vec<u8>>,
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

    /// Reserves a bottom-layer paint slot filled once this frame's glass layout is known.
    pub fn reserve(ctx: &egui::Context) -> egui::layers::ShapeIdx {
        ctx.layer_painter(egui::LayerId::background())
            .add(egui::Shape::Noop)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        theme: ThemeMode,
        backdrop: WinBackdrop,
        authenticated: bool,
        login_layout: &LoginLayout,
        workspace_layout: &WorkspaceGlassLayout,
        slot: egui::layers::ShapeIdx,
    ) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let composite_alpha = backdrop_composite_alpha(backdrop, authenticated, theme);

        let Some(rs) = self.render_state.clone() else {
            let fallback = match backdrop {
                WinBackdrop::AppGlass => theme.palette().bg,
            };
            painter.set(
                slot,
                egui::Shape::rect_filled(ctx.content_rect(), egui::CornerRadius::ZERO, fallback),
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
            transparency: if authenticated {
                if theme == ThemeMode::Dark { 0.34 } else { 0.28 }
            } else if theme == ThemeMode::Dark {
                0.40
            } else {
                0.36
            },
            reduce_transparency: false,
            increase_contrast: false,
            reduce_motion: false,
            adapt_to_content: false,
        };
        inner.scene.glass_on_glass = authenticated;

        let pointer_changed = inner.sync_pointer(ctx, authenticated);
        let layout_changed = if authenticated {
            inner.sync_workspace_layout(workspace_layout, theme)
        } else {
            inner.sync_login_layout(login_layout, screen)
        };
        inner.tick_and_render(ctx, layout_changed || pointer_changed);
        painter.set(
            slot,
            egui::Shape::image(
                inner.texture_id,
                screen,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::from_white_alpha(composite_alpha),
            ),
        );
    }
}

pub(crate) fn backdrop_composite_alpha(
    backdrop: WinBackdrop,
    _authenticated: bool,
    _theme: ThemeMode,
) -> u8 {
    match backdrop {
        WinBackdrop::AppGlass => 255,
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
        scene.physics = true;
        scene.glass_on_glass = true;

        let (dark_wallpaper, light_wallpaper) = match theme {
            ThemeMode::Dark => (Some(pixels), None),
            ThemeMode::Light => (None, Some(pixels)),
        };

        let mut inner = Self {
            device: rs.device.clone(),
            queue: rs.queue.clone(),
            renderer: Renderer::new(&rs.device, eframe::wgpu::TextureFormat::Rgba8UnormSrgb),
            scene,
            login: ManagedSlab::default(),
            sidebar_panel: ManagedSlab::default(),
            inspector_panel: ManagedSlab::default(),
            folder_active_pill: ManagedSlab::default(),
            search_pill: ManagedSlab::default(),
            tab_capsule: ManagedSlab::default(),
            tab_active_pill: ManagedSlab::default(),
            status_pill: ManagedSlab::default(),
            workspace_cards: Vec::new(),
            pointer_was_down: false,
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
            dark_wallpaper,
            light_wallpaper,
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

        let (dark_wallpaper, light_wallpaper) = match self.theme {
            ThemeMode::Dark => (Some(pixels), None),
            ThemeMode::Light => (None, Some(pixels)),
        };
        self.content = content;
        self.content_view = content_view;
        self.target = target;
        self.target_view = target_view;
        self.display = display;
        self.display_view = display_view;
        self.size = size;
        self.scale = scale;
        self.dark_wallpaper = dark_wallpaper;
        self.light_wallpaper = light_wallpaper;
        self.dirty = true;
        self.content_changed = true;
    }

    fn set_theme(&mut self, rs: &RenderState, theme: ThemeMode) {
        self.theme = theme;
        self.scene.appearance.dark = theme == ThemeMode::Dark;
        let size = self.size;
        let cached = match theme {
            ThemeMode::Dark => &mut self.dark_wallpaper,
            ThemeMode::Light => &mut self.light_wallpaper,
        };
        let pixels = cached.get_or_insert_with(|| wallpaper(theme, size));
        write_texture(&rs.queue, &self.content, size, pixels);
        self.dirty = true;
        self.content_changed = true;
    }

    fn sync_pointer(&mut self, ctx: &egui::Context, authenticated: bool) -> bool {
        if !authenticated {
            if self.pointer_was_down {
                self.scene.pointer_up();
                self.pointer_was_down = false;
                return true;
            }
            return false;
        }
        let (down, pos) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.interact_pos()));
        let mut changed = false;
        if let Some(p) = pos {
            let vp = Vec2::new(p.x, p.y);
            if down && !self.pointer_was_down {
                if self.scene.pointer_down(vp).is_some() {
                    changed = true;
                }
                self.pointer_was_down = true;
            } else if down && self.pointer_was_down {
                self.scene.pointer_move(vp);
            } else if !down && self.pointer_was_down {
                self.scene.pointer_up();
                self.pointer_was_down = false;
                changed = true;
            }
        } else if self.pointer_was_down {
            self.scene.pointer_up();
            self.pointer_was_down = false;
            changed = true;
        }
        changed
    }

    fn clear_workspace_slabs(&mut self) -> bool {
        let mut changed = false;
        changed |= clear_slab(&mut self.scene, &mut self.sidebar_panel);
        changed |= clear_slab(&mut self.scene, &mut self.inspector_panel);
        changed |= clear_slab(&mut self.scene, &mut self.folder_active_pill);
        changed |= clear_slab(&mut self.scene, &mut self.search_pill);
        changed |= clear_slab(&mut self.scene, &mut self.tab_capsule);
        changed |= clear_slab(&mut self.scene, &mut self.tab_active_pill);
        changed |= clear_slab(&mut self.scene, &mut self.status_pill);
        for slab in &mut self.workspace_cards {
            changed |= clear_slab(&mut self.scene, slab);
        }
        self.workspace_cards.clear();
        changed
    }

    fn sync_login_layout(&mut self, layout: &LoginLayout, screen: egui::Rect) -> bool {
        let mut changed = self.clear_workspace_slabs();
        let login = Some(layout.card.unwrap_or_else(|| default_login_card(screen)));
        changed |= sync_slab(
            &mut self.scene,
            &mut self.login,
            login,
            SlabShape::Rounded(LOGIN_RADIUS),
            SlabStyle::RegularPanel,
            0,
            false,
        );
        changed
    }

    fn sync_workspace_layout(&mut self, layout: &WorkspaceGlassLayout, theme: ThemeMode) -> bool {
        let mut changed = clear_slab(&mut self.scene, &mut self.login);
        let dark = theme == ThemeMode::Dark;
        let accent = if dark {
            Color::hex(0x233132).with_alpha(0.36)
        } else {
            Color::hex(0x2481CC).with_alpha(0.10)
        };
        let folder_tint = if dark {
            Color::hex(0x233132).with_alpha(0.28)
        } else {
            Color::hex(0x2481CC).with_alpha(0.08)
        };

        changed |= sync_slab(
            &mut self.scene,
            &mut self.sidebar_panel,
            layout.sidebar_panel,
            SlabShape::Rounded(WORKSPACE_PANEL_RADIUS),
            SlabStyle::RegularPanel,
            0,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.inspector_panel,
            layout.inspector_panel,
            SlabShape::Rounded(WORKSPACE_PANEL_RADIUS),
            SlabStyle::RegularPanel,
            0,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.folder_active_pill,
            layout.folder_active_pill,
            SlabShape::Rounded(FOLDER_PILL_RADIUS),
            SlabStyle::ActiveTint {
                color: folder_tint,
                frost: 5.0,
                refraction: 0.78,
                depth: 26.0,
                spring_glide: true,
            },
            1,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.search_pill,
            layout.search_pill,
            SlabShape::Capsule,
            SlabStyle::ClearBar,
            1,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.tab_capsule,
            layout.tab_capsule,
            SlabShape::Capsule,
            SlabStyle::ClearBar,
            1,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.tab_active_pill,
            layout.tab_active_pill,
            SlabShape::Capsule,
            SlabStyle::ActiveTint {
                color: accent,
                frost: 2.5,
                refraction: 0.85,
                depth: 22.0,
                spring_glide: true,
            },
            2,
            false,
        );
        changed |= sync_slab(
            &mut self.scene,
            &mut self.status_pill,
            layout.status_pill,
            SlabShape::Capsule,
            SlabStyle::ClearBar,
            1,
            false,
        );

        let cards = &layout.workspace_cards;
        let count = cards.len().min(MAX_WORKSPACE_CARDS);
        while self.workspace_cards.len() < count {
            self.workspace_cards.push(ManagedSlab::default());
        }
        for idx in 0..self.workspace_cards.len() {
            let rect = if idx < count { Some(cards[idx]) } else { None };
            changed |= sync_slab(
                &mut self.scene,
                &mut self.workspace_cards[idx],
                rect,
                SlabShape::Rounded(WORKSPACE_CARD_RADIUS),
                SlabStyle::CardPanel,
                0,
                false,
            );
        }
        if self.workspace_cards.len() > count {
            self.workspace_cards.truncate(count);
        }

        changed
    }

    fn tick_and_render(&mut self, ctx: &egui::Context, layout_changed: bool) {
        let dt = ctx.input(|input| input.stable_dt).clamp(0.001, 0.1);
        if self.scene.update(dt) {
            self.dirty = true;
            ctx.request_repaint();
        }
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

fn clear_slab(scene: &mut Scene, slab: &mut ManagedSlab) -> bool {
    let changed = slab.id.is_some() || slab.frame.is_some();
    if let Some(id) = slab.id.take() {
        scene.remove(id);
    }
    slab.frame = None;
    changed
}

fn material_for_style(style: SlabStyle) -> Material {
    match style {
        SlabStyle::RegularPanel => Material {
            frost: 10.5,
            refraction: 0.94,
            depth: 44.0,
            dispersion: 0.28,
            specular: 0.48,
            splay: 0.30,
            rim: 0.22,
            hairline: 0.16,
            ..Material::regular()
        },
        SlabStyle::CardPanel => Material {
            frost: 9.5,
            refraction: 0.84,
            depth: 38.0,
            dispersion: 0.24,
            specular: 0.42,
            splay: 0.26,
            rim: 0.18,
            hairline: 0.14,
            shadow: liquid_rust::Shadow {
                offset_y: 8.0,
                blur: 18.0,
                opacity: 0.045,
            },
            ..Material::regular()
        },
        SlabStyle::ClearBar => {
            let base = Material::clear_bar();
            Material {
                frost: 5.5,
                refraction: 0.90,
                depth: 30.0,
                dispersion: 0.28,
                specular: 0.44,
                splay: 0.28,
                rim: 0.18,
                hairline: 0.22,
                // Override `Material::clear_bar()`'s mid-grey `luminance: 0.6` dark tone
                // so Dark mode search pills, docks, and status pills remain rich dark glass.
                dark_tone: liquid_rust::Tone {
                    lift: 0.0,
                    luminance: 0.16,
                    luminance_mix: 0.24,
                    lighten: 0.0,
                    darken_to: 0.05,
                    darken: 0.45,
                },
                ..base
            }
        }
        SlabStyle::ActiveTint {
            color,
            frost,
            refraction,
            depth,
            ..
        } => Material {
            frost,
            refraction,
            depth,
            dispersion: 0.32,
            specular: 0.56,
            splay: 0.34,
            rim: 0.24,
            hairline: 0.22,
            ..Material::tinted(color)
        },
    }
}

fn sync_slab(
    scene: &mut Scene,
    slab: &mut ManagedSlab,
    rect: Option<egui::Rect>,
    shape: SlabShape,
    style: SlabStyle,
    z: i32,
    interactive: bool,
) -> bool {
    let Some(rect) = rect else {
        return clear_slab(scene, slab);
    };
    let width = rect.width().max(2.0);
    let height = rect.height().max(2.0);
    if width < 6.0 || height < 6.0 {
        return clear_slab(scene, slab);
    }
    let frame = GlassRect::new(rect.left(), rect.top(), width, height);
    if slab.frame.is_some_and(|old| {
        (old.x - frame.x).abs() < 0.05
            && (old.y - frame.y).abs() < 0.05
            && (old.width - frame.width).abs() < 0.05
            && (old.height - frame.height).abs() < 0.05
    }) {
        return false;
    }
    let material = material_for_style(style);
    let glide = matches!(
        style,
        SlabStyle::ActiveTint {
            spring_glide: true,
            ..
        }
    );
    match slab.id {
        Some(existing) => {
            let jumped = slab.frame.is_some_and(|old| {
                let dx = (old.x - frame.x).abs();
                let dy = (old.y - frame.y).abs();
                let dw = (old.width - frame.width).abs();
                let dh = (old.height - frame.height).abs();
                (dx > 3.0 || dy > 3.0) && dw < 36.0 && dh < 16.0
            });
            if glide && jumped {
                scene.set_frame_with(existing, frame, Spring::new(0.32, 0.16));
            } else if glide {
                scene.set_frame(existing, frame);
            } else {
                // Structural panels/cards track window and splitter drags immediately.
                scene.place(existing, frame);
            }
            scene.set_material(existing, material);
        }
        None => {
            let liquid_shape = match shape {
                SlabShape::Rounded(r) => Shape::Rounded(r),
                SlabShape::Capsule => Shape::Capsule,
            };
            let mut glass = LiquidGlass::new(frame)
                .shape(liquid_shape)
                .material(material)
                .z(z);
            if interactive {
                glass = glass.interactive();
            }
            slab.id = Some(scene.add(glass));
        }
    }
    slab.frame = Some(frame);
    true
}

fn default_login_card(screen: egui::Rect) -> egui::Rect {
    let available = screen.size();
    let card_w = 900.0_f32.min(available.x - 48.0).max(740.0);
    let card_h = 560.0_f32.min(available.y - 48.0).max(500.0);
    egui::Rect::from_center_size(screen.center(), egui::vec2(card_w, card_h))
}

pub(crate) fn backdrop_size(physical: (u32, u32), ppp: f32) -> ((u32, u32), f32) {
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
        [0x00, 0x00, 0x00]
    } else {
        [0xF1, 0xF1, 0xF3]
    };
    // Both themes stay strictly free of green/blue aurora background gradients:
    // Dark mode uses a pure #000000 OLED canvas with ultra-subtle neutral charcoal
    // (#181818 / #212124) sheen; Light mode uses #F1F1F3 with soft white ice sheen.
    let glows: &[(f32, f32, f32, f32, [f32; 3])] = if dark {
        &[
            (0.18, 0.16, 0.56, 0.08, [24.0, 24.0, 24.0]),
            (0.84, 0.80, 0.52, 0.07, [33.0, 33.0, 36.0]),
        ]
    } else {
        &[
            (0.12, 0.14, 0.62, 0.16, [255.0, 255.0, 255.0]),
            (0.85, 0.18, 0.58, 0.14, [235.0, 245.0, 254.0]),
            (0.50, 0.88, 0.65, 0.12, [255.0, 255.0, 255.0]),
        ]
    };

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
            let sheen = (1.0 - (nx * 0.72 + ny * 0.52).min(1.0)).powi(3);
            if dark {
                color[0] += 3.0 * sheen;
                color[1] += 3.0 * sheen;
                color[2] += 3.0 * sheen;
            } else {
                let lift = 1.0 - (nx * 0.4 + ny * 0.35).min(1.0);
                color[0] += 4.0 * lift;
                color[1] += 4.0 * lift;
                color[2] += 6.0 * lift;
            }

            let dx = nx - 0.5;
            let dy = ny - 0.5;
            let vignette = 1.0 - (dx * dx + dy * dy) * if dark { 0.05 } else { 0.04 };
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

            // Fine neutral dot lattice for the Liquid Glass bevels to refract crisply.
            let dot_x = (fx % 24.0) - 12.0;
            let dot_y = (fy % 24.0) - 12.0;
            if dot_x * dot_x + dot_y * dot_y < 1.3 {
                if dark {
                    color[0] += 4.0;
                    color[1] += 4.0;
                    color[2] += 4.0;
                } else {
                    color[0] -= 7.0;
                    color[1] -= 6.0;
                    color[2] -= 4.0;
                }
            }

            let noise = hash01(x, y) * 1.4 - 0.7;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_size_caps_high_dpi_pixel_budget() {
        let (sz, scale) = backdrop_size((3840, 2160), 2.0);
        assert!(u64::from(sz.0) * u64::from(sz.1) <= MAX_BACKDROP_PIXELS + 4096);
        assert!(scale < 2.0 && scale > 0.5);
    }

    #[test]
    fn backdrop_composite_alpha_is_opaque_when_dwm_disabled() {
        assert_eq!(
            backdrop_composite_alpha(WinBackdrop::AppGlass, true, ThemeMode::Dark),
            255
        );
        assert_eq!(
            backdrop_composite_alpha(WinBackdrop::AppGlass, true, ThemeMode::Light),
            255
        );
    }
}
