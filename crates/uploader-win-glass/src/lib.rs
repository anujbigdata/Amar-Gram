//! Minimal Windows 11 DWM glass backdrop helper.
//!
//! All `unsafe` FFI required to talk to `dwmapi.dll` lives in this crate so the
//! rest of the workspace can keep `#![forbid(unsafe_code)]`.

use raw_window_handle::HasWindowHandle;

/// Windows 11 DWM system backdrop mode applied behind translucent GPU surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WinBackdrop {
    /// Windows 11 Desktop Acrylic (translucent blurred desktop backdrop).
    #[default]
    Acrylic,
    /// Windows 11 Mica material (wallpaper-tinted opaque-ish material).
    Mica,
    /// Windows 11 Tabbed Mica (higher-contrast wallpaper tint).
    TabbedMica,
    /// Disable DWM system backdrop (uses app-rendered Liquid Glass alone).
    None,
}

impl WinBackdrop {
    pub fn label(self) -> &'static str {
        match self {
            Self::Acrylic => "Acrylic",
            Self::Mica => "Mica",
            Self::TabbedMica => "Mica Alt",
            Self::None => "App Glass",
        }
    }

    pub const ALL: [Self; 4] = [Self::Acrylic, Self::Mica, Self::TabbedMica, Self::None];
}

/// Apply Windows 11 DWM glass margins, dark/light immersive titlebar mode,
/// rounded corners, and the chosen system backdrop to a window handle.
///
/// Safe no-op on non-Windows platforms.
pub fn apply_window_glass(
    handle: &impl HasWindowHandle,
    dark_mode: bool,
    backdrop: WinBackdrop,
) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    {
        win_impl::apply(handle, dark_mode, backdrop)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (handle, dark_mode, backdrop);
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use core::ffi::c_void;
    use core::mem::size_of;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMSBT_NONE,
        DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;

    use super::WinBackdrop;

    pub(super) fn backdrop_type(backdrop: WinBackdrop) -> DWM_SYSTEMBACKDROP_TYPE {
        match backdrop {
            WinBackdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
            WinBackdrop::Mica => DWMSBT_MAINWINDOW,
            WinBackdrop::TabbedMica => DWMSBT_TABBEDWINDOW,
            WinBackdrop::None => DWMSBT_NONE,
        }
    }

    /// Windows COLORREF (`0x00BBGGRR`) for the title bar caption surface.
    /// In Dark mode we keep `DWMWA_COLOR_DEFAULT` so DWM Acrylic/Mica paints the
    /// caption naturally; in Light mode we apply a frosted light tint (`#EBF1F8`)
    /// so dark titlebar glyphs never sit on a dark OS-theme Acrylic caption.
    pub(super) fn caption_color_ref(dark_mode: bool, backdrop: WinBackdrop) -> u32 {
        if dark_mode {
            match backdrop {
                WinBackdrop::None => 0x0020_1713, // #131720
                _ => DWMWA_COLOR_DEFAULT,
            }
        } else {
            0x00F8_F1EB // #EBF1F8
        }
    }

    /// Windows COLORREF (`0x00BBGGRR`) for title bar caption text.
    pub(super) fn text_color_ref(dark_mode: bool) -> u32 {
        if dark_mode {
            DWMWA_COLOR_DEFAULT
        } else {
            0x0020_1814 // #141820
        }
    }

    pub(super) fn apply(
        handle: &impl HasWindowHandle,
        dark_mode: bool,
        backdrop: WinBackdrop,
    ) -> Result<(), &'static str> {
        let raw = handle
            .window_handle()
            .map_err(|_| "unavailable window handle")?
            .as_raw();

        let hwnd = match raw {
            RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut c_void),
            _ => return Err("window handle is not Win32"),
        };

        let margins = match backdrop {
            WinBackdrop::None => MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            },
            _ => MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            },
        };

        // Safety: `hwnd` is borrowed from a live Win32 window handle and every pointer
        // points to stack-allocated POD structs of matching byte size.
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let dark_flag: i32 = i32::from(dark_mode);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_flag).cast(),
                size_of::<i32>() as u32,
            );

            let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner).cast(),
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );

            let sbt = backdrop_type(backdrop);
            let sbt_res = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const sbt).cast(),
                size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            );

            let caption_color: u32 = caption_color_ref(dark_mode, backdrop);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&raw const caption_color).cast(),
                size_of::<u32>() as u32,
            );

            let text_color: u32 = text_color_ref(dark_mode);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TEXT_COLOR,
                (&raw const text_color).cast(),
                size_of::<u32>() as u32,
            );

            sbt_res.map_err(|_| "DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE) failed")?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{HandleError, WindowHandle};

    struct DummyNoWindow;

    impl HasWindowHandle for DummyNoWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
    }

    #[test]
    fn backdrop_labels_are_non_empty() {
        for mode in WinBackdrop::ALL {
            assert!(!mode.label().is_empty());
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn dwm_constants_map_cleanly() {
        use windows::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
            DWMWA_COLOR_DEFAULT,
        };
        assert_eq!(
            win_impl::backdrop_type(WinBackdrop::Acrylic),
            DWMSBT_TRANSIENTWINDOW
        );
        assert_eq!(
            win_impl::backdrop_type(WinBackdrop::Mica),
            DWMSBT_MAINWINDOW
        );
        assert_eq!(
            win_impl::backdrop_type(WinBackdrop::TabbedMica),
            DWMSBT_TABBEDWINDOW
        );
        assert_eq!(win_impl::backdrop_type(WinBackdrop::None), DWMSBT_NONE);
        assert_eq!(
            win_impl::caption_color_ref(true, WinBackdrop::Acrylic),
            DWMWA_COLOR_DEFAULT
        );
        assert_ne!(
            win_impl::caption_color_ref(false, WinBackdrop::Acrylic),
            DWMWA_COLOR_DEFAULT
        );
        assert_eq!(win_impl::text_color_ref(true), DWMWA_COLOR_DEFAULT);
        assert_ne!(win_impl::text_color_ref(false), DWMWA_COLOR_DEFAULT);
    }

    #[test]
    fn unavailable_window_handle_returns_error_on_windows() {
        let res = apply_window_glass(&DummyNoWindow, true, WinBackdrop::Acrylic);
        #[cfg(target_os = "windows")]
        assert!(res.is_err());
        #[cfg(not(target_os = "windows"))]
        assert!(res.is_ok());
    }
}
