//! Windows: the overlay drawn with an alpha channel, so its background can be see-through over the game. The software
//! renderer presents through GDI, which has none (a transparent pixel comes out black), so the overlay is made a
//! layered window and fed its own frames: each one Slint renders into a buffer with alpha (`take_snapshot`) is handed to
//! `UpdateLayeredWindow`, which blends it over what is behind. A frame is made after each redraw Slint asks for (a
//! hover, a slider, a meter update) and every quarter second besides; an unchanged one is not sent again.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::time::Duration;

use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED};

use crate::OverlayWindow;

thread_local! {
    /// The overlay's window once it is layered, and a digest of the last frame sent to it.
    static LAYERED: Cell<Option<isize>> = const { Cell::new(None) };
    static LAST: Cell<u64> = const { Cell::new(0) };
    static TICK: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

fn hwnd(window: &slint::Window) -> Option<HWND> {
    window.with_winit_window(|winit| match winit.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    })?
}

/// Makes the overlay's window layered and sends it its first frame; false when Windows refused (it then stays opaque).
pub fn attach(overlay: &OverlayWindow) -> bool {
    let Some(hwnd) = hwnd(overlay.window()) else { return false };
    if LAYERED.get() != Some(hwnd.0 as isize) {
        // SAFETY: `hwnd` is the overlay's live window, on the thread that owns it.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
        }
        LAYERED.set(Some(hwnd.0 as isize));
    }
    LAST.set(0);
    if !present(overlay) {
        // SAFETY: as above; the window goes back to being drawn by GDI.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as isize));
        }
        LAYERED.set(None);
        return false;
    }
    let weak = overlay.as_weak();
    let tick = slint::Timer::default();
    tick.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        if let Some(overlay) = weak.upgrade().filter(|overlay| overlay.window().is_visible()) {
            present(&overlay);
        }
    });
    TICK.set(Some(tick));
    true
}

/// A frame soon, once Slint has applied what made it ask for a redraw.
pub fn redraw_soon(overlay: slint::Weak<OverlayWindow>) {
    if LAYERED.get().is_none() || PENDING.replace(true) {
        return;
    }
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        PENDING.set(false);
        if let Some(overlay) = overlay.upgrade().filter(|overlay| overlay.window().is_visible()) {
            present(&overlay);
        }
    });
}

/// Renders the overlay with its alpha and hands it to the window; false when it could not.
fn present(overlay: &OverlayWindow) -> bool {
    let Some(hwnd) = LAYERED.get().map(|hwnd| HWND(hwnd as *mut _)) else { return false };
    let Ok(shot) = overlay.window().take_snapshot() else { return false };
    let (width, height) = (shot.width(), shot.height());
    let pixels = shot.as_slice();
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    (width, height, shot.as_bytes()).hash(&mut digest);
    let digest = digest.finish();
    if LAST.get() == digest {
        return true;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative: rows from the top, as the snapshot has them.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: plain GDI calls on objects made and released here; the DIB's memory is `width × height` BGRA pixels.
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        let sent = match CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) if !bits.is_null() => {
                // UpdateLayeredWindow takes premultiplied BGRA.
                let target = std::slice::from_raw_parts_mut(bits as *mut u8, pixels.len() * 4);
                for (out, pixel) in target.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
                    let alpha = pixel.a as u32;
                    let premultiply = |channel: u8| ((channel as u32 * alpha + 127) / 255) as u8;
                    out.copy_from_slice(&[premultiply(pixel.b), premultiply(pixel.g), premultiply(pixel.r), pixel.a]);
                }
                let previous = SelectObject(memory, bitmap.into());
                let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                let size = SIZE { cx: width as i32, cy: height as i32 };
                let origin = POINT { x: 0, y: 0 };
                let sent = UpdateLayeredWindow(hwnd, Some(screen), None, Some(&size), Some(memory), Some(&origin), COLORREF(0), Some(&blend), ULW_ALPHA).is_ok();
                SelectObject(memory, previous);
                let _ = DeleteObject(bitmap.into());
                sent
            }
            _ => false,
        };
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        if sent {
            LAST.set(digest);
        }
        sent
    }
}
