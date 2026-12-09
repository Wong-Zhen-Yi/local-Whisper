//! Small Win32 helpers: windows, focus, clipboard, processes, file dialogs and the keyboard state.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, GetKeyboardLayout, HKL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, MB_ICONERROR, MB_OK,
    MessageBoxW,
};

const CF_UNICODETEXT: u32 = 13;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn instance() -> *mut c_void {
    // SAFETY: a null name returns this executable's module handle.
    unsafe { GetModuleHandleW(null()) }
}

pub fn error_box(text: &str) {
    let (text, title) = (wide(text), wide("Whisper flow"));
    // SAFETY: both strings are null-terminated and outlive the call.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}

/// The window, its focused control and its process: where a dictation started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub window: HWND,
    pub focus: HWND,
    pub process: u32,
}

pub fn focus_target() -> Option<Target> {
    // SAFETY: plain Win32 queries with out-parameters sized as Windows expects.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() {
            return None;
        }
        let mut process = 0;
        let thread = GetWindowThreadProcessId(window, &mut process);
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        if thread == 0 || GetGUIThreadInfo(thread, &mut info) == 0 {
            return None;
        }
        Some(Target { window, focus: info.hwndFocus, process })
    }
}

pub fn key_down(vk: i32) -> bool {
    // SAFETY: plain value call.
    unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 }
}

pub fn modifiers_down() -> bool {
    [0x10, 0x11, 0x12, 0x5B, 0x5C].into_iter().any(key_down)
}

pub fn caps_lock() -> bool {
    // SAFETY: plain value call.
    unsafe { GetKeyState(0x14) & 1 != 0 }
}

pub fn layout_of(window: HWND) -> HKL {
    // SAFETY: plain value calls; a stale window gives thread 0, which means this thread's layout.
    unsafe { GetKeyboardLayout(GetWindowThreadProcessId(window, null_mut())) }
}

/// Put `text` on the clipboard, marked so Windows clipboard history and cloud sync skip it.
pub fn set_clipboard(owner: HWND, text: &str) -> bool {
    let units = clipboard_units(text);
    // SAFETY: memory handed to SetClipboardData belongs to the clipboard afterwards; on failure it is
    // freed here. The clipboard is always closed once opened.
    unsafe {
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(owner) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return false;
        }
        let mut ok = EmptyClipboard() != 0;
        ok = ok && put(CF_UNICODETEXT, units.as_ptr().cast(), units.len() * 2);
        let exclude = wide("ExcludeClipboardContentFromMonitorProcessing");
        let format = RegisterClipboardFormatW(exclude.as_ptr());
        if ok && format != 0 {
            put(format, [0u8].as_ptr(), 1);
        }
        CloseClipboard();
        ok
    }
}

fn clipboard_units(text: &str) -> Vec<u16> {
    if text.contains('\r') {
        wide(&text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"))
    } else if text.contains('\n') {
        wide(&text.replace('\n', "\r\n"))
    } else {
        wide(text)
    }
}

/// Copy `size` bytes into movable global memory and hand it to the open clipboard.
unsafe fn put(format: u32, data: *const u8, size: usize) -> bool {
    // SAFETY: the caller holds the clipboard open and `data` is valid for `size` bytes.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size);
        if memory.is_null() {
            return false;
        }
        let target = GlobalLock(memory);
        if target.is_null() {
            GlobalFree(memory);
            return false;
        }
        std::ptr::copy_nonoverlapping(data, target.cast::<u8>(), size);
        GlobalUnlock(memory);
        if SetClipboardData(format, memory).is_null() {
            GlobalFree(memory);
            return false;
        }
        true
    }
}

/// This process's private working set in bytes: what Task Manager shows as its memory.
/// The private working set of process `id`: the memory it alone holds in RAM.
pub fn process_memory(id: u32) -> Option<u64> {
    // SAFETY: the handle is closed before returning; the structure size is passed in so Windows writes
    // only what fits.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let read = K32GetProcessMemoryInfo(process, (&raw mut counters).cast(), counters.cb) != 0;
        CloseHandle(process);
        read.then_some(counters.PrivateWorkingSetSize as u64)
    }
}

pub fn cursor() -> POINT {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: out-parameter.
    unsafe { GetCursorPos(&mut point) };
    point
}

/// The work area (screen minus taskbar) of the monitor holding `point`.
pub fn work_area(point: POINT) -> RECT {
    // SAFETY: out-parameter sized as Windows expects.
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTOPRIMARY);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut info);
        info.rcWork
    }
}

/// Ask for a media file to transcribe. Returns `None` when the user cancels.
pub fn open_media_file(owner: HWND) -> Option<PathBuf> {
    file_dialog(
        owner,
        true,
        "Media files\0*.wav;*.mp3;*.m4a;*.flac;*.ogg;*.opus;*.mp4;*.mkv;*.webm;*.mov\0WAV\0*.wav\0All files\0*.*\0\0",
        "",
        OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
    )
}

/// Ask where to write a UTF-8 transcript. Returns `None` when the user cancels.
pub fn save_text_file(owner: HWND, suggested: &str) -> Option<PathBuf> {
    file_dialog(
        owner,
        false,
        "Text file\0*.txt\0All files\0*.*\0\0",
        suggested,
        OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
    )
}

fn file_dialog(owner: HWND, open: bool, filter: &str, suggested: &str, flags: u32) -> Option<PathBuf> {
    let mut filter: Vec<u16> = filter.encode_utf16().collect();
    let mut file = wide(suggested);
    file.resize(32768, 0);
    let title = wide(if open { "Choose a file to transcribe" } else { "Save transcript" });
    let mut info = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter.as_mut_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: flags,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: pointers stay alive for the dialog call; COMDLG32 writes into `file`.
    let accepted = unsafe { (if open { GetOpenFileNameW(&mut info) } else { GetSaveFileNameW(&mut info) }) != 0 };
    if !accepted {
        return None;
    }
    let end = file.iter().position(|&unit| unit == 0).unwrap_or(file.len());
    let path = String::from_utf16_lossy(&file[..end]);
    if path.is_empty() { None } else { Some(PathBuf::from(path)) }
}

/// A recording file stem in local time, such as `20261204-101500-1a2b3c4d`.
pub fn recording_stem() -> String {
    // SAFETY: out-parameter.
    let time = unsafe {
        let mut time = std::mem::zeroed();
        GetLocalTime(&mut time);
        time
    };
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.subsec_nanos());
    let noise = nanos ^ std::process::id().rotate_left(16);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:08x}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond, noise
    )
}

#[cfg(test)]
mod tests {
    use super::clipboard_units;

    #[test]
    fn clipboard_text_uses_windows_line_endings_and_a_terminator() {
        let input = "First\nSecond\r\nThird\rFourth";
        let expected: Vec<_> = "First\r\nSecond\r\nThird\r\nFourth\0".encode_utf16().collect();
        assert_eq!(clipboard_units(input), expected);
    }
}
