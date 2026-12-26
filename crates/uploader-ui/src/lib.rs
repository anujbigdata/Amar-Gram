//! Windows 11 desktop UI for Amar Gram: pure Rust, egui and wgpu.
#![forbid(unsafe_code)]

mod app;
mod glass;
mod icons;
mod motion;
mod theme;
mod widgets;

pub use app::UploaderApp;

use std::sync::Arc;

use eframe::egui;
use uploader_engine::EngineHandle;

pub fn show_already_running_dialog() {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title("Amar Gram is already running")
        .set_description(
            "Another Amar Gram window is already using this profile. Close it before opening a new one.",
        )
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

pub fn show_startup_error_dialog(message: &str) {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Amar Gram could not start")
        .set_description(message)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// Launch the native window and drive the application until the user closes it.
///
/// The engine handle must already be connected to a live Tokio runtime; the caller
/// keeps that runtime alive for the duration of this call.
pub fn run(handle: EngineHandle) -> eframe::Result {
    let mut wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    wgpu_setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    wgpu_setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
    wgpu_setup.device_descriptor = Arc::new(|_adapter| eframe::wgpu::DeviceDescriptor {
        label: Some("amar-gram dx12"),
        required_limits: eframe::wgpu::Limits {
            max_texture_dimension_2d: 8192,
            ..Default::default()
        },
        memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([1000.0, 680.0])
            .with_transparent(false)
            .with_title("Amar Gram")
            .with_icon(Arc::new(app_icon())),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            surface: eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY,
            wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(wgpu_setup),
            ..Default::default()
        },
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Amar Gram",
        options,
        Box::new(move |cc| Ok(Box::new(UploaderApp::new(cc, handle)))),
    )
}

/// Generate the window icon at runtime so the binary has no image dependencies.
pub fn app_icon() -> egui::IconData {
    const SIZE: usize = 64;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let half = 31.0_f32;
    let radius = 15.0_f32;
    let plane = [
        (17.0_f32, 33.5_f32),
        (48.0_f32, 18.5_f32),
        (29.5_f32, 47.0_f32),
        (27.0_f32, 35.0_f32),
    ];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = (px - 32.0).abs() - (half - radius);
            let dy = (py - 32.0).abs() - (half - radius);
            let outside =
                (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - radius;
            let index = (y * SIZE + x) * 4;
            if outside > 0.0 {
                continue;
            }
            let t = py / SIZE as f32;
            let r = (42.0 + (28.0 - 42.0) * t) as u8;
            let g = (171.0 + (126.0 - 171.0) * t) as u8;
            let b = (238.0 + (214.0 - 238.0) * t) as u8;
            let inside_plane = point_in_triangle(px, py, plane[0], plane[1], plane[3])
                || point_in_triangle(px, py, plane[1], plane[2], plane[3]);
            if inside_plane {
                rgba[index] = 255;
                rgba[index + 1] = 255;
                rgba[index + 2] = 255;
                rgba[index + 3] = 255;
            } else {
                rgba[index] = r;
                rgba[index + 1] = g;
                rgba[index + 2] = b;
                rgba[index + 3] = 255;
            }
        }
    }
    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

fn point_in_triangle(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let d1 = sign(px, py, a, b);
    let d2 = sign(px, py, b, c);
    let d3 = sign(px, py, c, a);
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos)
}

fn sign(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1)
}
