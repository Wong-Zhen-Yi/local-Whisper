//! Global shortcuts: registered hotkeys for keyboard chords, a low-level mouse hook for Mouse 4, and a
//! low-level keyboard hook for holding Ctrl + Windows. The hooks run on the UI thread and only post
//! messages, so they never delay other input.

use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, KillTimer, MSLLHOOKSTRUCT, PostMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::win;
use whisper_flow::settings::{CTRL_WINDOWS, MOUSE4};

/// The keyboard chords offered in Settings, with their key and modifier.
pub const CHORDS: [(&str, u32, u32); 6] = [
    ("Ctrl+F8", 0x77, MOD_CONTROL),
    ("Ctrl+F9", 0x78, MOD_CONTROL),
    ("Ctrl+F10", 0x79, MOD_CONTROL),
    ("Alt+F8", 0x77, MOD_ALT),
    ("Alt+F9", 0x78, MOD_ALT),
    ("Alt+F10", 0x79, MOD_ALT),
];

pub const WM_MOUSE4: u32 = 0x8000 + 10;
pub const WM_CTRL_WINDOWS_CANCEL: u32 = 0x8000 + 11;
pub const TIMER_CTRL_WINDOWS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Hold,
    Toggle,
    Cancel,
    HoldCtrlWindows,
}

impl Action {
    fn id(self) -> i32 {
        match self {
            Action::Hold => 0x41,
            Action::Toggle => 0x42,
            Action::Cancel => 0x43,
            Action::HoldCtrlWindows => 0x44,
        }
    }
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HELD: AtomicBool = AtomicBool::new(false);
/// Bits: 1 Ctrl, 2 left Ctrl, 4 right Ctrl, 8 left Windows, 16 right Windows.
static CTRL_WINDOWS_KEYS: AtomicU8 = AtomicU8::new(0);
static CTRL_WINDOWS_ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct Hotkeys {
    window: HWND,
    registered: HashMap<i32, Action>,
    mouse_hook: HHOOK,
    keyboard_hook: HHOOK,
}

impl Hotkeys {
    pub fn new(window: HWND) -> Hotkeys {
        WINDOW.store(window as isize, Ordering::SeqCst);
        Hotkeys { window, registered: HashMap::new(), mouse_hook: null_mut(), keyboard_hook: null_mut() }
    }

    /// Install the shortcuts. Returns a sentence for each one Windows refused.
    pub fn install(&mut self, hold: &str, toggle: &str, ctrl_windows: bool) -> Vec<String> {
        let mut problems = Vec::new();
        self.release(Action::Hold);
        self.release(Action::Toggle);
        for (action, chord) in [(Action::Hold, hold), (Action::Toggle, toggle)] {
            if chord.is_empty() {
                continue;
            }
            if action == Action::Hold && chord == MOUSE4 {
                // SAFETY: the hook procedure is a plain function that lives for the whole program.
                self.mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), win::instance(), 0) };
                if self.mouse_hook.is_null() {
                    problems.push("Mouse 4 could not be registered. Pick another shortcut in Settings.".into());
                }
                continue;
            }
            let Some((_, key, modifiers)) = CHORDS.iter().find(|(name, _, _)| *name == chord) else {
                problems.push(format!("Unknown shortcut {chord}."));
                continue;
            };
            if !self.register(action, *modifiers, *key) {
                problems.push(format!("{} is in use. Pick another shortcut in Settings.", chord.replace('+', " + ")));
            }
        }
        if ctrl_windows && self.keyboard_hook.is_null() {
            // SAFETY: as above.
            self.keyboard_hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), win::instance(), 0) };
            if self.keyboard_hook.is_null() {
                problems.push(format!("{CTRL_WINDOWS} could not be registered."));
            }
        } else if !ctrl_windows {
            self.release_ctrl_windows();
        }
        problems
    }

    /// The shortcuts actually working, for the shortcut cards.
    pub fn active(&self) -> (bool, bool, bool) {
        let registered = |action| self.registered.values().any(|value| *value == action);
        (
            registered(Action::Hold) || !self.mouse_hook.is_null(),
            registered(Action::Toggle),
            !self.keyboard_hook.is_null(),
        )
    }

    /// Whether a hold shortcut is still held down.
    pub fn hold_down(&self, action: Action, chord: &str) -> bool {
        match action {
            Action::HoldCtrlWindows => CTRL_WINDOWS_ACTIVE.load(Ordering::SeqCst),
            _ if chord == MOUSE4 => MOUSE_HELD.load(Ordering::SeqCst),
            _ => CHORDS.iter().find(|(name, _, _)| *name == chord).is_some_and(|(_, key, modifiers)| {
                let modifier = if *modifiers == MOD_ALT { 0x12 } else { 0x11 };
                win::key_down(*key as i32) && win::key_down(modifier)
            }),
        }
    }

    pub fn enable_cancel(&mut self) {
        self.register(Action::Cancel, 0, 0x1B);
    }

    pub fn action_for(&self, id: usize) -> Option<Action> {
        self.registered.get(&(id as i32)).copied()
    }

    /// Ctrl + Windows has been held for 130 ms without Shift or Alt: a real hold, not a shortcut.
    pub fn ctrl_windows_started(&self) -> bool {
        // SAFETY: plain call on our own window.
        unsafe { KillTimer(self.window, TIMER_CTRL_WINDOWS) };
        CTRL_WINDOWS_ACTIVE.load(Ordering::SeqCst) && !win::key_down(0x10) && !win::key_down(0x12)
    }

    fn register(&mut self, action: Action, modifiers: u32, key: u32) -> bool {
        // SAFETY: plain call on our own window.
        if unsafe { RegisterHotKey(self.window, action.id(), modifiers | MOD_NOREPEAT, key) } != 0 {
            self.registered.insert(action.id(), action);
            return true;
        }
        false
    }

    pub fn release(&mut self, action: Action) {
        if action == Action::Hold && !self.mouse_hook.is_null() {
            // SAFETY: unhooking the hook this value installed.
            unsafe { UnhookWindowsHookEx(self.mouse_hook) };
            self.mouse_hook = null_mut();
            MOUSE_HELD.store(false, Ordering::SeqCst);
        }
        if self.registered.remove(&action.id()).is_some() {
            // SAFETY: plain call on our own window.
            unsafe { UnregisterHotKey(self.window, action.id()) };
        }
    }

    fn release_ctrl_windows(&mut self) {
        if !self.keyboard_hook.is_null() {
            // SAFETY: unhooking the hook this value installed.
            unsafe { UnhookWindowsHookEx(self.keyboard_hook) };
            self.keyboard_hook = null_mut();
        }
        // SAFETY: plain call on our own window.
        unsafe { KillTimer(self.window, TIMER_CTRL_WINDOWS) };
        CTRL_WINDOWS_KEYS.store(0, Ordering::SeqCst);
        CTRL_WINDOWS_ACTIVE.store(false, Ordering::SeqCst);
    }

    pub fn close(&mut self) {
        for action in [Action::Hold, Action::Toggle, Action::Cancel] {
            self.release(action);
        }
        self.release_ctrl_windows();
    }
}

fn window() -> HWND {
    WINDOW.load(Ordering::SeqCst) as HWND
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == 0 && (message as u32 == WM_XBUTTONDOWN || message as u32 == WM_XBUTTONUP) {
        // SAFETY: for these messages Windows passes an MSLLHOOKSTRUCT.
        let info = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        if info.mouseData >> 16 == 1 {
            let pressed = message as u32 == WM_XBUTTONDOWN;
            let was_held = MOUSE_HELD.swap(pressed, Ordering::SeqCst);
            if pressed && !was_held {
                // Start recording after the hook returns so other mouse input stays responsive.
                // SAFETY: posting to our own window.
                unsafe { PostMessageW(window(), WM_MOUSE4, 0, 0) };
            }
            // Mouse 4 belongs to dictation while it is the shortcut, so the app below never sees Back.
            return 1;
        }
    }
    // SAFETY: passing the event on unchanged.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn keyboard_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == 0 {
        // SAFETY: for keyboard hooks Windows passes a KBDLLHOOKSTRUCT.
        let key = unsafe { (*(data as *const KBDLLHOOKSTRUCT)).vkCode };
        let pressed = message as u32 == WM_KEYDOWN || message as u32 == WM_SYSKEYDOWN;
        let bit = match key {
            0x11 => 1,
            0xA2 => 2,
            0xA3 => 4,
            0x5B => 8,
            0x5C => 16,
            _ => 0,
        };
        if bit != 0 {
            let before = CTRL_WINDOWS_KEYS.load(Ordering::SeqCst);
            let after = if pressed { before | bit } else { before & !bit };
            CTRL_WINDOWS_KEYS.store(after, Ordering::SeqCst);
            let both = |keys: u8| keys & 0b111 != 0 && keys & 0b11000 != 0;
            if both(before) != both(after) {
                CTRL_WINDOWS_ACTIVE.store(both(after), Ordering::SeqCst);
                // SAFETY: timers on our own window.
                unsafe {
                    if both(after) {
                        SetTimer(window(), TIMER_CTRL_WINDOWS, 130, None);
                    } else {
                        KillTimer(window(), TIMER_CTRL_WINDOWS);
                    }
                }
            }
        } else if pressed && CTRL_WINDOWS_ACTIVE.swap(false, Ordering::SeqCst) {
            // A third key belongs to a Windows shortcut and passes through to the system.
            // SAFETY: as above.
            unsafe {
                KillTimer(window(), TIMER_CTRL_WINDOWS);
                PostMessageW(window(), WM_CTRL_WINDOWS_CANCEL, 0, 0);
            }
        }
    }
    // SAFETY: passing the event on unchanged.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}
