//! Minimal Windows 11 DWM glass backdrop helper.
//!
//! All `unsafe` FFI required to talk to `dwmapi.dll` lives in this crate so the
//! rest of the workspace can keep `#![forbid(unsafe_code)]`.

use raw_window_handle::HasWindowHandle;

/// Windows 11 DWM backdrop mode used behind the app-rendered Liquid Glass surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WinBackdrop {
    /// App-rendered Liquid Glass without Windows DWM Acrylic/Mica bleed-through.
    #[default]
    AppGlass,
}

impl WinBackdrop {
    pub fn label(self) -> &'static str {
        match self {
            Self::AppGlass => "App Glass",
        }
    }

    pub const ALL: [Self; 1] = [Self::AppGlass];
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
        DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_NONE, DWMWA_CAPTION_COLOR,
        DWMWA_COLOR_DEFAULT, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;

    use super::WinBackdrop;

    pub(super) fn backdrop_type(backdrop: WinBackdrop) -> DWM_SYSTEMBACKDROP_TYPE {
        match backdrop {
            WinBackdrop::AppGlass => DWMSBT_NONE,
        }
    }

    /// Windows COLORREF (`0x00BBGGRR`) for the title bar caption surface.
    pub(super) fn caption_color_ref(dark_mode: bool, _backdrop: WinBackdrop) -> u32 {
        if dark_mode {
            0x0020_1713 // #131720
        } else {
            0x00F3_F1F1 // #F1F1F3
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
            WinBackdrop::AppGlass => MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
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
        use windows::Win32::Graphics::Dwm::{DWMSBT_NONE, DWMWA_COLOR_DEFAULT};
        assert_eq!(win_impl::backdrop_type(WinBackdrop::AppGlass), DWMSBT_NONE);
        assert_ne!(
            win_impl::caption_color_ref(true, WinBackdrop::AppGlass),
            DWMWA_COLOR_DEFAULT
        );
        assert_ne!(
            win_impl::caption_color_ref(false, WinBackdrop::AppGlass),
            DWMWA_COLOR_DEFAULT
        );
        assert_eq!(win_impl::text_color_ref(true), DWMWA_COLOR_DEFAULT);
        assert_ne!(win_impl::text_color_ref(false), DWMWA_COLOR_DEFAULT);
    }

    #[test]
    fn unavailable_window_handle_returns_error_on_windows() {
        let res = apply_window_glass(&DummyNoWindow, true, WinBackdrop::AppGlass);
        #[cfg(target_os = "windows")]
        assert!(res.is_err());
        #[cfg(not(target_os = "windows"))]
        assert!(res.is_ok());
    }
}
