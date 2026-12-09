//! The Dictation, Transcribe, History, Dictionary and Settings window: an HTML page in WebView2. It exists only while
//! open; closing it destroys the WebView and its browser processes, so the tray costs nothing extra.
//!
//! The page talks to the app with JSON messages: `window.ipc.postMessage(...)` towards Rust, and
//! `window.receive({...})` back (see `ui/index.html`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::num::NonZeroIsize;
use std::path::Path;
use std::ptr::{null, null_mut};

use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use serde_json::Value;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, UpdateWindow};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW, IsIconic, LoadCursorW, LoadIconW,
    MINMAXINFO, PostMessageW, RegisterClassExW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, WM_CLOSE,
    WM_GETMINMAXINFO, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};
use wry::{WebContext, WebView, WebViewBuilder};

use crate::win::{self, wide};

const PAGE: &str = include_str!("../ui/index.html");
pub const WM_UI_CLOSED: u32 = 0x8000 + 12;

struct Window(HWND);

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let mut handle = Win32WindowHandle::new(NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?);
        handle.hinstance = NonZeroIsize::new(win::instance() as isize);
        // SAFETY: the window outlives the WebView, which is dropped first in `Ui::drop`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

struct Ui {
    window: HWND,
    webview: Option<WebView>,
    _context: WebContext,
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.webview = None;
        // SAFETY: our own window, destroyed after the WebView that lives in it.
        unsafe { DestroyWindow(self.window) };
    }
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
    /// The window while WebView2 starts. Starting pumps messages, so a second open or a close can
    /// arrive before `UI` is set.
    static OPENING: Cell<HWND> = const { Cell::new(null_mut()) };
    /// Close the window as soon as WebView2 has started.
    static CLOSE_AFTER_OPEN: Cell<bool> = const { Cell::new(false) };
}

pub fn is_open() -> bool {
    UI.with(|ui| ui.try_borrow().map(|ui| ui.is_some()).unwrap_or(true))
}

/// Open the window, or bring it forward when it is already open. `main` receives `WM_UI_CLOSED` when the
/// user closes it, and `on_message` gets each message the page sends.
pub fn open(data: &Path, on_message: impl Fn(String) + 'static) -> Result<(), String> {
    let opening = Some(OPENING.get()).filter(|window| !window.is_null());
    if let Some(window) = UI.with_borrow(|ui| ui.as_ref().map(|ui| ui.window)).or(opening) {
        // SAFETY: our own window.
        unsafe {
            if IsIconic(window) != 0 {
                ShowWindow(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
        }
        return Ok(());
    }
    let class = wide("WhisperFlowWindow");
    let title = wide("Whisper flow");
    // SAFETY: strings outlive the calls; the window procedure is a plain function.
    let window = unsafe {
        if !REGISTERED.get() {
            // Match the page background while WebView2 starts.
            let brush = CreateSolidBrush(0x001c_1311);
            let info = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: win::instance(),
                hIcon: LoadIconW(win::instance(), 1 as _),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: brush,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            if RegisterClassExW(&info) == 0 {
                DeleteObject(brush);
                return Err("The window class could not be registered.".into());
            }
            REGISTERED.set(true);
        }
        let scale = GetDpiForSystem() as i32;
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1040 * scale / 96,
            760 * scale / 96,
            null_mut(),
            null_mut(),
            win::instance(),
            null(),
        )
    };
    if window.is_null() {
        return Err("The window could not be created.".into());
    }
    // SAFETY: our own window.
    unsafe {
        ShowWindow(window, SW_SHOW);
        UpdateWindow(window);
        SetForegroundWindow(window);
    }
    let mut context = WebContext::new(Some(data.join("WebView2")));
    let recordings = data.join("recordings");
    let parent = Window(window);
    OPENING.set(window);
    CLOSE_AFTER_OPEN.set(false);
    let built = WebViewBuilder::new_with_web_context(&mut context)
        .with_html(PAGE)
        .with_background_color((0x11, 0x13, 0x1c, 0xff))
        .with_custom_protocol("recording".into(), move |_id, request| serve_recording(&recordings, request))
        .with_ipc_handler(move |request| on_message(request.into_body()))
        // The page is self-contained; links never navigate the app window away.
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .build(&parent);
    OPENING.set(null_mut());
    match built {
        Ok(webview) => {
            let ui = Ui { window, webview: Some(webview), _context: context };
            if !CLOSE_AFTER_OPEN.replace(false) {
                UI.with_borrow_mut(|slot| *slot = Some(ui));
            }
            Ok(())
        }
        Err(error) => {
            // SAFETY: our own window.
            unsafe { DestroyWindow(window) };
            Err(format!("The window could not load WebView2: {error}"))
        }
    }
}

pub fn close() {
    if !OPENING.get().is_null() {
        CLOSE_AFTER_OPEN.set(true);
        return;
    }
    let ui = UI.with_borrow_mut(Option::take);
    drop(ui);
}

/// Send a message to the page. Messages sent before the page is ready are dropped; the page asks for
/// the full state with `ready` once loaded.
/// Serve one recording to the page's audio player. Only a bare `.wav` name in the recordings folder is accepted.
fn serve_recording(directory: &Path, request: wry::http::Request<Vec<u8>>) -> wry::http::Response<Cow<'static, [u8]>> {
    let empty = |status| wry::http::Response::builder().status(status).body(Cow::Owned(Vec::new())).unwrap();
    let name = request.uri().path().rsplit('/').next().unwrap_or("");
    if name.is_empty()
        || name.contains(['/', '\\'])
        || name.contains("..")
        || !name.to_ascii_lowercase().ends_with(".wav")
    {
        return empty(404);
    }
    let path = directory.join(name);
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(_) => return empty(404),
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if length == 0 {
        return empty(404);
    }
    let requested = request
        .headers()
        .get(wry::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|header| byte_range(header, length));
    let (start, mut end) = requested.unwrap_or((0, length - 1));
    if start >= length {
        return empty(416);
    }
    end = end.min(start.saturating_add(1024 * 1024 - 1)).min(length - 1);
    let mut bytes = vec![0u8; (end - start + 1) as usize];
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut bytes).is_err() {
        return empty(404);
    }
    let partial = start > 0 || end + 1 < length;
    let mut response = wry::http::Response::builder()
        .status(if partial { 206 } else { 200 })
        .header(wry::http::header::CONTENT_TYPE, "audio/wav")
        .header(wry::http::header::ACCEPT_RANGES, "bytes")
        .header(wry::http::header::CONTENT_LENGTH, bytes.len());
    if partial {
        response = response.header(wry::http::header::CONTENT_RANGE, format!("bytes {start}-{end}/{length}"));
    }
    response.body(Cow::Owned(bytes)).unwrap_or_else(|_| empty(500))
}

fn byte_range(header: &str, length: u64) -> Option<(u64, u64)> {
    let (start, end) = header.trim().strip_prefix("bytes=")?.split_once('-')?;
    let start = start.parse().ok()?;
    let end = if end.is_empty() { length - 1 } else { end.parse().ok()? };
    (start < length).then_some((start, end.min(length - 1)))
}

pub fn send(message: &Value) {
    UI.with(|ui| {
        if let Ok(ui) = ui.try_borrow()
            && let Some(webview) = ui.as_ref().and_then(|ui| ui.webview.as_ref())
        {
            let _ = webview.evaluate_script(&format!("window.receive && window.receive({message})"));
        }
    });
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_CLOSE => {
            // The app closes the window outside this message, after releasing its own state.
            // SAFETY: posting to the app's main window, found by class.
            unsafe { PostMessageW(crate::main_window(), WM_UI_CLOSED, 0, 0) };
            0
        }
        WM_GETMINMAXINFO => {
            // SAFETY: Windows passes a MINMAXINFO for this message.
            let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            // SAFETY: plain call.
            let scale = unsafe { GetDpiForSystem() } as i32;
            info.ptMinTrackSize.x = 720 * scale / 96;
            info.ptMinTrackSize.y = 560 * scale / 96;
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
