//! Typing a transcript as physical key presses, for remote-desktop clients (such as Chrome Remote
//! Desktop) whose clipboard would paste stale text. The whole transcript is checked against the target's
//! keyboard layout before the first key goes out, and typing stops the moment anything changes.

pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_SCANCODE: u32 = 0x0008;
const VK_SHIFT_LEFT: u16 = 0xA0;
const VK_CONTROL_LEFT: u16 = 0xA2;
const VK_RETURN: u16 = 0x0D;
const VK_V: u16 = 0x56;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyEvent {
    pub vk: u16,
    pub scan: u16,
    pub flags: u32,
}

/// A keyboard layout: which key types a character, and what a key types.
pub trait Keyboard {
    /// The key and whether Shift is needed, or None when the character needs Ctrl or Alt or isn't on
    /// this layout.
    fn key_for(&self, character: char) -> Option<(u16, bool)>;
    /// The text the key produces with the given Shift and Caps Lock state, without disturbing dead keys.
    fn produces(&self, vk: u16, shift: bool, caps_lock: bool) -> Option<String>;
    fn scan_code(&self, vk: u16) -> u16;
}

#[derive(Debug, PartialEq)]
pub struct Unsupported;

pub struct Keys;

impl Keys {
    /// One batch of key events per character, or Unsupported if any character can't be typed exactly.
    /// Never substitutes characters: a partial transcript is worse than a copied one.
    pub fn plan(text: &str, keyboard: &dyn Keyboard, caps_lock: bool) -> Result<Vec<Vec<KeyEvent>>, Unsupported> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut batches = Vec::new();
        for character in text.chars() {
            let (vk, shift) = if character == '\n' {
                (VK_RETURN, true)
            } else {
                if character.is_control() || (character.is_whitespace() && character != ' ') {
                    return Err(Unsupported);
                }
                let (vk, mut shift) = keyboard.key_for(character).ok_or(Unsupported)?;
                if character.is_ascii_alphabetic() && caps_lock {
                    shift = !shift;
                }
                if keyboard.produces(vk, shift, caps_lock).as_deref() != Some(character.encode_utf8(&mut [0; 4])) {
                    return Err(Unsupported);
                }
                (vk, shift)
            };
            let mut keys = Vec::with_capacity(4);
            if shift {
                keys.push((VK_SHIFT_LEFT, 0));
            }
            keys.extend([(vk, 0), (vk, KEYEVENTF_KEYUP)]);
            if shift {
                keys.push((VK_SHIFT_LEFT, KEYEVENTF_KEYUP));
            }
            batches.push(keys.into_iter().map(|(vk, flags)| event(keyboard, vk, flags)).collect());
        }
        Ok(batches)
    }

    /// Ctrl+V. Chromium needs scan codes to expose physical keys to Chrome Remote Desktop.
    pub fn paste(keyboard: &dyn Keyboard) -> Vec<KeyEvent> {
        [(VK_CONTROL_LEFT, 0), (VK_V, 0), (VK_V, KEYEVENTF_KEYUP), (VK_CONTROL_LEFT, KEYEVENTF_KEYUP)]
            .into_iter()
            .map(|(vk, flags)| event(keyboard, vk, flags))
            .collect()
    }
}

fn event(keyboard: &dyn Keyboard, vk: u16, flags: u32) -> KeyEvent {
    let scan = keyboard.scan_code(vk);
    KeyEvent { vk, scan, flags: if scan != 0 { flags | KEYEVENTF_SCANCODE } else { flags } }
}

/// Why typing stopped early.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stop {
    Focus,
    Modifiers,
    Layout,
    Input,
}

/// The window being typed into.
pub trait TypingTarget {
    fn focused(&self) -> bool;
    fn modifiers_down(&self) -> bool;
    /// The keyboard layout and Caps Lock state are the ones the transcript was planned for.
    fn layout_unchanged(&self) -> bool;
    /// Send key events; returns how many Windows accepted.
    fn send(&mut self, events: &[KeyEvent]) -> usize;
}

/// Sends a batch, and if Windows takes only part of it, releases any of our keys left held down.
pub fn send_batch(target: &mut dyn TypingTarget, events: &[KeyEvent]) -> bool {
    let sent = target.send(events);
    if sent == events.len() {
        return true;
    }
    let mut held: Vec<KeyEvent> = Vec::new();
    for event in &events[..sent] {
        held.retain(|key| key.vk != event.vk);
        if event.flags & KEYEVENTF_KEYUP == 0 {
            held.push(*event);
        }
    }
    let releases: Vec<KeyEvent> =
        held.iter().rev().map(|key| KeyEvent { flags: key.flags | KEYEVENTF_KEYUP, ..*key }).collect();
    if !releases.is_empty() {
        target.send(&releases);
    }
    false
}

/// Types one character per step, so the caller can pace it with a timer and check focus in between.
pub struct Typer {
    batches: Vec<Vec<KeyEvent>>,
    position: usize,
}

impl Typer {
    pub fn new(batches: &[Vec<KeyEvent>]) -> Typer {
        Typer { batches: batches.to_vec(), position: 0 }
    }

    /// Type the next character. Returns None while there is more, or the outcome when finished.
    pub fn step(&mut self, target: &mut dyn TypingTarget) -> Option<Result<(), Stop>> {
        if self.position == self.batches.len() {
            return Some(Ok(()));
        }
        let stop = if !target.focused() {
            Some(Stop::Focus)
        } else if target.modifiers_down() {
            Some(Stop::Modifiers)
        } else if !target.layout_unchanged() {
            Some(Stop::Layout)
        } else if !send_batch(target, &self.batches[self.position]) {
            Some(Stop::Input)
        } else {
            None
        };
        if let Some(stop) = stop {
            self.position = self.batches.len();
            return Some(Err(stop));
        }
        self.position += 1;
        None
    }
}

#[cfg(windows)]
pub use win32::{Win32Keyboard, send_input};

#[cfg(windows)]
mod win32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, LoadKeyboardLayoutW, MAPVK_VK_TO_VSC, MapVirtualKeyExW,
        SendInput, ToUnicodeEx, VkKeyScanExW,
    };

    use super::{KeyEvent, Keyboard};

    /// A Windows keyboard layout handle.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Win32Keyboard(pub HKL);

    impl Win32Keyboard {
        /// Load a layout by its identifier, such as "00000409" for US English.
        pub fn load(id: &str) -> Option<Win32Keyboard> {
            let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
            // SAFETY: `wide` is a null-terminated UTF-16 string that outlives the call.
            let layout = unsafe { LoadKeyboardLayoutW(wide.as_ptr(), 0) };
            (!layout.is_null()).then_some(Win32Keyboard(layout))
        }
    }

    impl Keyboard for Win32Keyboard {
        fn key_for(&self, character: char) -> Option<(u16, bool)> {
            let unit = u16::try_from(u32::from(character)).ok()?;
            // SAFETY: plain value call.
            let mapping = unsafe { VkKeyScanExW(unit, self.0) };
            // The high byte holds the modifiers: anything beyond Shift (Ctrl, Alt) can't be typed safely.
            if mapping == -1 || (mapping >> 8) & !1 != 0 {
                return None;
            }
            Some(((mapping & 0xFF) as u16, mapping & 0x100 != 0))
        }

        fn produces(&self, vk: u16, shift: bool, caps_lock: bool) -> Option<String> {
            let mut state = [0u8; 256];
            state[0x10] = if shift { 0x80 } else { 0 };
            state[0x14] = u8::from(caps_lock);
            let mut buffer = [0u16; 8];
            // SAFETY: the state and buffer arrays are valid for the sizes passed. Flag 4 leaves the
            // keyboard's dead-key state untouched (Windows 10 and later).
            let count = unsafe {
                ToUnicodeEx(u32::from(vk), self.scan_code(vk).into(), state.as_ptr(), buffer.as_mut_ptr(), 8, 4, self.0)
            };
            (count == 1).then(|| String::from_utf16_lossy(&buffer[..1]))
        }

        fn scan_code(&self, vk: u16) -> u16 {
            // SAFETY: plain value call.
            unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC, self.0) as u16 }
        }
    }

    /// Send key events with SendInput. Returns how many Windows accepted.
    pub fn send_input(events: &[KeyEvent]) -> usize {
        let inputs: Vec<INPUT> = events
            .iter()
            .map(|event| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT { wVk: event.vk, wScan: event.scan, dwFlags: event.flags, time: 0, dwExtraInfo: 0 },
                },
            })
            .collect();
        // SAFETY: `inputs` holds `len` initialised INPUT structures.
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) as usize }
    }
}
