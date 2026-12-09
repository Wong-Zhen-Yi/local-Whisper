//! The small "Listening · 00:04" indicator over other apps. It never takes focus or input, and it only
//! exists on screen during a dictation.

use std::cell::RefCell;
use std::f32::consts::PI;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BS_SOLID, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, ExtCreatePen, FillRect, GetDC, GetStockObject, GetTextExtentPoint32W,
    InvalidateRect, LOGBRUSH, LineTo, MoveToEx, NULL_BRUSH, PAINTSTRUCT, PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_SOLID,
    ReleaseDC, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, RegisterClassExW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_PAINT, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::win::{self, wide};

const BARS: usize = 13;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Recording,
    Processing,
    Notice,
}

struct State {
    title: String,
    mode: Mode,
    levels: [f32; BARS],
    tick: u32,
    scale: f32,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { title: String::new(), mode: Mode::Notice, levels: [0.0; BARS], tick: 0, scale: 1.0 }) };
}

pub struct Overlay {
    window: HWND,
}

fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    u32::from(red) | (u32::from(green) << 8) | (u32::from(blue) << 16)
}

impl Overlay {
    pub fn new() -> Overlay {
        let class = wide("WhisperFlowIndicator");
        // SAFETY: the class name outlives registration; the window procedure is a plain function.
        let window = unsafe {
            let info = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: win::instance(),
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&info);
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                win::instance(),
                null(),
            )
        };
        if !window.is_null() {
            // SAFETY: our own window.
            unsafe { SetLayeredWindowAttributes(window, 0, 240, LWA_ALPHA) };
        }
        Overlay { window }
    }

    /// Show `title` with the waveform, on the monitor holding `point`.
    pub fn update(&self, title: &str, mode: Mode, level: f32, point: POINT) {
        if self.window.is_null() {
            return;
        }
        let changed = STATE.with_borrow_mut(|state| {
            let changed = state.title != title || state.mode != mode;
            if state.mode != mode {
                state.levels = [0.0; BARS];
            }
            state.title = title.to_string();
            state.mode = mode;
            state.tick = state.tick.wrapping_add(1);
            state.levels.rotate_left(1);
            state.levels[BARS - 1] = level;
            changed
        });
        // SAFETY: our own window.
        let visible = unsafe { IsWindowVisible(self.window) } != 0;
        if !visible || changed {
            self.place(point);
        }
        // SAFETY: our own window.
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    fn place(&self, point: POINT) {
        let mut dpi = (96, 96);
        // SAFETY: out-parameters.
        unsafe {
            GetDpiForMonitor(
                MonitorFromPoint(point, MONITOR_DEFAULTTOPRIMARY),
                MDT_EFFECTIVE_DPI,
                &mut dpi.0,
                &mut dpi.1,
            )
        };
        let scale = dpi.0 as f32 / 96.0;
        let title = STATE.with_borrow_mut(|state| {
            state.scale = scale;
            state.title.clone()
        });
        let text_width = measure(&title, scale).clamp((118.0 * scale) as i32, (420.0 * scale) as i32);
        let s = |value: f32| (value * scale).round() as i32;
        let (width, height) = (s(16.0 + 75.0 + 10.0 + 16.0) + text_width, s(48.0));
        let area = win::work_area(point);
        let x = (area.left + area.right) / 2 - width / 2;
        let y = area.bottom - height - s(24.0);
        // SAFETY: our own window; the region is owned by the window after SetWindowRgn.
        unsafe {
            SetWindowRgn(self.window, CreateRoundRectRgn(0, 0, width + 1, height + 1, s(28.0), s(28.0)), 1);
            SetWindowPos(self.window, HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE);
            ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
    }

    pub fn hide(&self) {
        if !self.window.is_null() {
            // SAFETY: our own window.
            unsafe { ShowWindow(self.window, SW_HIDE) };
        }
    }
}

fn font(scale: f32) -> *mut core::ffi::c_void {
    let face = wide("Segoe UI");
    // SAFETY: the face name outlives the call.
    unsafe { CreateFontW(-(14.0 * scale).round() as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) }
}

fn measure(text: &str, scale: f32) -> i32 {
    let text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: a screen DC is borrowed and released; the font is selected out and deleted.
    unsafe {
        let dc = GetDC(null_mut());
        let font = font(scale);
        let old = SelectObject(dc, font);
        let mut size = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
        SelectObject(dc, old);
        DeleteObject(font);
        ReleaseDC(null_mut(), dc);
        size.cx
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_PAINT {
        // SAFETY: standard paint cycle into an off-screen bitmap, with every GDI object released.
        unsafe { paint(window) };
        return 0;
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn paint(window: HWND) {
    // SAFETY: called from WM_PAINT for our own window.
    unsafe {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let screen = BeginPaint(window, &mut paint);
        let mut rect: RECT = std::mem::zeroed();
        windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
        let (width, height) = (rect.right, rect.bottom);
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let old_bitmap = SelectObject(dc, bitmap);

        STATE.with_borrow(|state| {
            let s = |value: f32| (value * state.scale).round() as i32;
            let background = CreateSolidBrush(rgb(0x24, 0x24, 0x3a));
            FillRect(dc, &rect, background);
            DeleteObject(background);
            let border = CreatePen(PS_SOLID, s(1.0).max(1), rgb(0x66, 0x62, 0xa0));
            let old_pen = SelectObject(dc, border);
            let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            RoundRect(dc, 0, 0, width, height, s(28.0), s(28.0));
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);
            DeleteObject(border);

            let color = match state.mode {
                Mode::Recording => rgb(0xd1, 0xc6, 0xff),
                Mode::Processing => rgb(0xa8, 0xa0, 0xf4),
                Mode::Notice => rgb(0x83, 0x7c, 0xaf),
            };
            let brush = LOGBRUSH { lbStyle: BS_SOLID, lbColor: color, lbHatch: 0 };
            let pen = ExtCreatePen(
                (PS_GEOMETRIC | PS_ENDCAP_ROUND) as u32,
                (2.4 * state.scale).round().max(1.0) as u32,
                &brush,
                0,
                null(),
            );
            let old_pen = SelectObject(dc, pen);
            let (left, center, room) = (s(16.0) as f32, height as f32 / 2.0, 30.0 * state.scale);
            for (index, level) in state.levels.iter().enumerate() {
                let envelope = (PI * (index + 1) as f32 / (BARS + 1) as f32).sin().powf(0.75);
                let bar = match state.mode {
                    Mode::Recording => 4.0 * state.scale + level * (room - 7.0 * state.scale) * envelope,
                    Mode::Processing => {
                        let pulse = 0.5 + 0.5 * (index as f32 * 0.38 - state.tick as f32 * 0.38).sin();
                        4.0 * state.scale + pulse * envelope * room * 0.67
                    }
                    Mode::Notice => {
                        let pattern = 0.30 + 0.70 * ((index as f32 * 0.42).sin() * (index as f32 * 0.16).cos()).abs();
                        3.0 * state.scale + pattern * envelope * room * 0.61
                    }
                };
                let x = (left + 5.0 * state.scale * index as f32 + 2.0 * state.scale).round() as i32;
                MoveToEx(dc, x, (center - bar / 2.0).round() as i32, null_mut());
                LineTo(dc, x, (center + bar / 2.0).round() as i32);
            }
            SelectObject(dc, old_pen);
            DeleteObject(pen);

            let font = font(state.scale);
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, rgb(0xf1, 0xf1, 0xfa));
            let mut text_rect = RECT { left: s(16.0 + 75.0 + 10.0), top: 0, right: width - s(12.0), bottom: height };
            let mut title: Vec<u16> = state.title.encode_utf16().collect();
            if !title.is_empty() {
                DrawTextW(
                    dc,
                    title.as_mut_ptr(),
                    title.len() as i32,
                    &mut text_rect,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
            SelectObject(dc, old_font);
            DeleteObject(font);
        });

        BitBlt(screen, 0, 0, width, height, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old_bitmap);
        DeleteObject(bitmap);
        DeleteDC(dc);
        EndPaint(window, &paint);
    }
}
