//! Whisper flow for Windows: a tray app that records dictation, has Whisper transcribe it on this PC, and
//! types or pastes the text where you were. Whisper's Python process only runs around dictations.
//!
//! `whisper-flow.exe` starts the app (`--tray` starts it without opening the window).
//! `whisper-flow.exe --quit` closes a running session: exit code 0 when none was running, 2 when it
//! closed, 1 when it is busy with a dictation.

#![windows_subsystem = "windows"]

mod app;
mod audio;
mod hotkeys;
mod overlay;
mod webui;
mod win;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::System::Threading::{CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    SetCurrentProcessExplicitAppUserModelID, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_DESTROY,
    WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_POPUP,
};

use crate::app::{App, Event};
use crate::win::wide;

const MAIN_CLASS: &str = "WhisperFlowMain";
const WM_EVENT: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_SHOW: u32 = WM_APP + 3;
const WM_QUIT_REQUEST: u32 = WM_APP + 4;
const MENU_OPEN: usize = 1;
const MENU_COPY: usize = 2;
const MENU_UNLOAD: usize = 4;
const MENU_QUIT: usize = 3;

/// What runs after a message handler has released the app, because it may pump messages itself
/// (WebView2 start-up, menus) or destroy windows.
pub enum Deferred {
    OpenWindow,
    CloseWindow,
    TrayMenu,
    Tooltip,
    Quit,
    /// Native open dialog for the long-form Transcribe page.
    PickLongform,
    /// Native save dialog for a finished long-form transcript.
    SaveLongform(String),
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static TRAY_ICON: Cell<windows_sys::Win32::UI::WindowsAndMessaging::HICON> = const { Cell::new(null_mut()) };
}
static MAIN: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);
static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

pub fn main_window() -> HWND {
    MAIN.load(Ordering::SeqCst) as HWND
}

/// Hand an event to the UI thread. Safe to call from any thread.
pub fn post_event(event: Event) {
    let mut events = EVENTS.lock().expect("event queue");
    let main = main_window();
    if !main.is_null() {
        events.push_back(event);
        // SAFETY: only a wakeup goes in the window message. The queue owns the event.
        if unsafe { PostMessageW(main, WM_EVENT, 0, 0) } == 0 {
            let event = events.pop_back();
            drop(events);
            drop(event);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--quit") {
        let native = quit_running_session();
        let status = if native == 1 {
            1
        } else {
            match quit_python_session() {
                0 => native,
                status => status,
            }
        };
        std::process::exit(status);
    }
    let class = wide(MAIN_CLASS);
    let mutex_name = wide("Local\\WhisperFlow-Session");
    // SAFETY: plain Win32 calls; the mutex handle stays open for the life of the process.
    unsafe {
        CreateMutexW(null(), 0, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let running = FindWindowW(class.as_ptr(), null());
            if !running.is_null() {
                PostMessageW(running, WM_SHOW, 0, 0);
            }
            return;
        }
        let id = wide("LocalDictation.Windows");
        SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
        // WebView2 needs a single-threaded COM apartment on the UI thread.
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    }

    let Some(data) = std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Local Dictation")) else {
        win::error_box("Couldn’t start Whisper flow: LOCALAPPDATA is not set.");
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&data) {
        win::error_box(&format!("Couldn’t start Whisper flow.\n\n{error}"));
        return;
    }
    whisper_flow::log::init(data.join("application.log"));
    std::panic::set_hook(Box::new(|info| whisper_flow::log::error(&format!("Crashed: {info}"))));
    if quit_python_session() == 1 {
        win::error_box(
            "The previous Whisper flow session is busy or could not close. Finish the dictation or quit it, then try again.",
        );
        return;
    }
    let repo = find_repo();

    let main = create_main_window(&class);
    if main.is_null() {
        win::error_box("Couldn’t start Whisper flow: the main window could not be created.");
        return;
    }
    MAIN.store(main as isize, Ordering::SeqCst);
    let restart = wide("TaskbarCreated");
    // SAFETY: the string outlives the call.
    TASKBAR_CREATED.store(unsafe { RegisterWindowMessageW(restart.as_ptr()) } as isize, Ordering::SeqCst);
    let app = App::new(main, data, repo);
    let tooltip = app.tooltip();
    APP.with_borrow_mut(|slot| *slot = Some(app));
    add_tray(main, &tooltip);
    if !args.iter().any(|arg| arg == "--tray") {
        run_deferred(vec![Deferred::OpenWindow]);
    }

    // SAFETY: the standard message loop.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn create_main_window(class: &[u16]) -> HWND {
    // SAFETY: the class name outlives the calls; the procedure is a plain function. The window is never
    // shown: it owns the tray icon, hotkeys and timers.
    unsafe {
        let icon = LoadImageW(win::instance(), 1 as _, IMAGE_ICON, 0, 0, LR_DEFAULTCOLOR);
        let info = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: win::instance(),
            hIcon: icon,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&info);
        let title = wide("Whisper flow");
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            win::instance(),
            null(),
        )
    }
}

/// The repository holding Whisper's Python side (`local_dictation/worker.py` and `uv.lock`): the exe's
/// folder or one above it, so both `Whisper flow.exe` in the repo root and a cargo build find it.
fn find_repo() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut directory = exe.parent();
    while let Some(candidate) = directory {
        if candidate.join("local_dictation").join("worker.py").is_file() && candidate.join("uv.lock").is_file() {
            return candidate.to_path_buf();
        }
        directory = candidate.parent();
    }
    exe.parent().map(Path::to_path_buf).unwrap_or_default()
}

fn with_app<T>(work: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        let app = slot.as_mut()?;
        Some(work(app))
    })
}

/// Run `work` on the app, then whatever it deferred.
fn dispatch(work: impl FnOnce(&mut App)) -> bool {
    let deferred = with_app(|app| {
        work(app);
        std::mem::take(&mut app.deferred)
    });
    match deferred {
        Some(deferred) => {
            run_deferred(deferred);
            true
        }
        None => false,
    }
}

fn run_deferred(actions: Vec<Deferred>) {
    let main = main_window();
    for action in actions {
        match action {
            Deferred::OpenWindow => {
                let data = with_app(|app| app.data_dir()).unwrap_or_default();
                let opened = webui::open(&data, |text| post_event(Event::Page(text)));
                match opened {
                    Ok(()) => {}
                    Err(error) => {
                        whisper_flow::log::error(&error);
                        win::error_box(&format!(
                            "{error}\n\nInstall the Microsoft Edge WebView2 Runtime, then open Whisper flow again. Shortcuts keep working from the tray."
                        ));
                    }
                }
            }
            Deferred::CloseWindow => webui::close(),
            Deferred::TrayMenu => tray_menu(main),
            Deferred::Tooltip => {
                if let Some(tooltip) = with_app(|app| app.tooltip()) {
                    update_tray(main, &tooltip);
                }
            }
            Deferred::Quit => {
                with_app(App::shutdown);
                webui::close();
                remove_tray(main);
                {
                    let mut events = EVENTS.lock().expect("event queue");
                    MAIN.store(0, Ordering::SeqCst);
                    events.clear();
                }
                // SAFETY: our own window; WM_DESTROY ends the message loop.
                unsafe { DestroyWindow(main) };
            }
            Deferred::PickLongform => {
                let path = win::open_media_file(main);
                with_app(|app| app.longform_picked(path));
            }
            Deferred::SaveLongform(text) => {
                let path = win::save_text_file(main, "transcript.txt");
                with_app(|app| app.longform_save_picked(path, text));
            }
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = match message {
        WM_EVENT => {
            let done = dispatch(|app| {
                let event = EVENTS.lock().expect("event queue").pop_front();
                if let Some(event) = event {
                    app.event(event);
                }
            });
            if !done && !EVENTS.lock().expect("event queue").is_empty() {
                // SAFETY: retry the wakeup after the current handler releases the app.
                unsafe { PostMessageW(window, WM_EVENT, 0, 0) };
            }
            true
        }
        WM_HOTKEY => dispatch(|app| app.hotkey(wparam)),
        hotkeys::WM_MOUSE4 => dispatch(App::mouse4),
        hotkeys::WM_CTRL_WINDOWS_CANCEL => dispatch(App::ctrl_windows_cancel),
        WM_TIMER => match wparam {
            app::TIMER_TICK => dispatch(App::tick),
            app::TIMER_DELIVER => dispatch(App::deliver),
            app::TIMER_TYPE => dispatch(App::type_step),
            app::TIMER_NOTICE => dispatch(App::notice_done),
            app::TIMER_IDLE => dispatch(App::idle),
            hotkeys::TIMER_CTRL_WINDOWS => dispatch(App::ctrl_windows_timer),
            _ => false,
        },
        WM_TRAY => {
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => run_deferred(vec![Deferred::OpenWindow]),
                WM_RBUTTONUP => run_deferred(vec![Deferred::TrayMenu]),
                _ => {}
            }
            true
        }
        WM_SHOW => {
            run_deferred(vec![Deferred::OpenWindow]);
            true
        }
        webui::WM_UI_CLOSED => {
            run_deferred(vec![Deferred::CloseWindow]);
            true
        }
        WM_QUIT_REQUEST => {
            // Answer before closing: 1 busy, 2 closing.
            return with_app(|app| {
                if app.busy() {
                    1
                } else {
                    app.request_quit();
                    2
                }
            })
            .unwrap_or(1);
        }
        WM_DESTROY => {
            // SAFETY: ends the message loop.
            unsafe { PostQuitMessage(0) };
            true
        }
        m if m != 0 && m as isize == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            // Explorer restarted: put the tray icon back.
            let tooltip = with_app(|app| app.tooltip()).unwrap_or_default();
            add_tray(window, &tooltip);
            true
        }
        _ => false,
    };
    if handled && message != WM_DESTROY {
        return 0;
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn tray_data(window: HWND, tooltip: &str) -> NOTIFYICONDATAW {
    // SAFETY: zeroed is a valid NOTIFYICONDATAW.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data.uFlags = NIF_TIP;
    for (slot, unit) in data.szTip.iter_mut().zip(tooltip.encode_utf16().take(127)) {
        *slot = unit;
    }
    data
}

fn add_tray(window: HWND, tooltip: &str) {
    let mut data = tray_data(window, tooltip);
    data.uFlags |= NIF_ICON | NIF_MESSAGE;
    data.uCallbackMessage = WM_TRAY;
    if TRAY_ICON.get().is_null() {
        // SAFETY: loading our own icon resource at the small-icon size.
        TRAY_ICON.set(unsafe {
            LoadImageW(
                win::instance(),
                1 as _,
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
        });
    }
    data.hIcon = TRAY_ICON.get();
    // SAFETY: the structure is fully initialised.
    unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
}

fn update_tray(window: HWND, tooltip: &str) {
    // SAFETY: as above.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &tray_data(window, tooltip)) };
}

fn remove_tray(window: HWND) {
    // SAFETY: as above.
    unsafe { Shell_NotifyIconW(NIM_DELETE, &tray_data(window, "")) };
    let icon = TRAY_ICON.replace(null_mut());
    if !icon.is_null() {
        // SAFETY: the tray no longer uses this icon, which we loaded without LR_SHARED.
        unsafe { DestroyIcon(icon) };
    }
}

fn tray_menu(window: HWND) {
    let has_latest = with_app(|app| !app.latest().is_empty()).unwrap_or(false);
    let can_unload = with_app(|app| app.can_unload()).unwrap_or(false);
    let (open, copy, unload, quit) =
        (wide("Open Whisper flow"), wide("Copy latest transcript"), wide("Unload Whisper model"), wide("Quit"));
    // SAFETY: the menu is created, shown and destroyed here; strings outlive the calls.
    let choice = unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, MENU_OPEN, open.as_ptr());
        AppendMenuW(menu, MF_STRING | if has_latest { 0 } else { MF_GRAYED }, MENU_COPY, copy.as_ptr());
        AppendMenuW(menu, MF_STRING | if can_unload { 0 } else { MF_GRAYED }, MENU_UNLOAD, unload.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
        let point: POINT = win::cursor();
        // The menu closes properly only when our window is in the foreground.
        SetForegroundWindow(window);
        let choice =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, window, null()) as usize;
        PostMessageW(window, WM_NULL, 0, 0);
        DestroyMenu(menu);
        choice
    };
    match choice {
        MENU_OPEN => run_deferred(vec![Deferred::OpenWindow]),
        MENU_COPY => {
            if let Some(text) = with_app(|app| app.latest().to_string()) {
                win::set_clipboard(window, &text);
            }
        }
        MENU_UNLOAD => {
            dispatch(App::unload_now);
        }
        MENU_QUIT => {
            dispatch(App::request_quit);
        }
        _ => {}
    }
}

/// `--quit`: close the running session so `build_exe.cmd` can replace the exe.
fn quit_running_session() -> i32 {
    let class = wide(MAIN_CLASS);
    // SAFETY: plain Win32 calls with checked handles.
    unsafe {
        let running = FindWindowW(class.as_ptr(), null());
        if running.is_null() {
            return 0;
        }
        let mut process = 0;
        GetWindowThreadProcessId(running, &mut process);
        let mut reply = 0usize;
        if SendMessageTimeoutW(running, WM_QUIT_REQUEST, 0, 0, SMTO_ABORTIFHUNG, 5000, &mut reply) == 0 || reply != 2 {
            return 1;
        }
        wait_for_exit(process)
    }
}

/// Close a running session of the old Python app, which held the same shortcuts. It listens on a
/// Qt local socket (a named pipe) and answers "quit" with "quit:<pid>", or "busy" during a dictation.
fn quit_python_session() -> i32 {
    use std::io::{Read, Write};
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "Windows".into());
    let pipe = format!(r"\\.\pipe\LocalDictation-{user}");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reply = (|| {
            let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(&pipe)?;
            pipe.write_all(b"quit")?;
            let mut buffer = [0u8; 64];
            let count = pipe.read(&mut buffer)?;
            Ok::<_, std::io::Error>(String::from_utf8_lossy(&buffer[..count]).into_owned())
        })();
        let _ = sender.send(reply);
    });
    match receiver.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Ok(Ok(reply)) => {
            reply.strip_prefix("quit:").and_then(|pid| pid.trim().parse::<u32>().ok()).map_or(1, wait_for_exit)
        }
        _ => 1,
    }
}

fn wait_for_exit(process: u32) -> i32 {
    // SAFETY: wait on the process handle obtained here and close it afterwards.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if handle.is_null() {
            return if process != 0 && GetLastError() == ERROR_INVALID_PARAMETER { 2 } else { 1 };
        }
        let finished = WaitForSingleObject(handle, 20_000) == 0;
        CloseHandle(handle);
        if finished { 2 } else { 1 }
    }
}
