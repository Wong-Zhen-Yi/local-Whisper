//! Typing a transcript as physical keys (for Chrome Remote Desktop), ported from the Python TextTyper tests.
//! Key mapping uses the real US keyboard layout.

use whisper_flow::typing::{
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KeyEvent, Keys, Stop, Typer, TypingTarget, Win32Keyboard,
};

/// The target window, with switches for the conditions that must stop typing.
#[derive(Default)]
struct Target {
    focus_moved: bool,
    modifiers: bool,
    layout_changed: bool,
    sent: Vec<Vec<KeyEvent>>,
    /// How many events each SendInput call accepts, front first. Empty means all of them.
    accept: Vec<usize>,
}

impl TypingTarget for Target {
    fn focused(&self) -> bool {
        !self.focus_moved
    }
    fn modifiers_down(&self) -> bool {
        self.modifiers
    }
    fn layout_unchanged(&self) -> bool {
        !self.layout_changed
    }
    fn send(&mut self, events: &[KeyEvent]) -> usize {
        let count = if self.accept.is_empty() { events.len() } else { self.accept.remove(0).min(events.len()) };
        self.sent.push(events[..count].to_vec());
        count
    }
}

fn us() -> Win32Keyboard {
    Win32Keyboard::load("00000409").expect("US keyboard layout")
}

fn type_all(typer: &mut Typer, target: &mut Target) -> Result<(), Stop> {
    loop {
        if let Some(result) = typer.step(target) {
            return result;
        }
    }
}

fn keys(batch: &[KeyEvent]) -> Vec<u16> {
    batch.iter().map(|event| event.vk).collect()
}

#[test]
fn successive_transcripts_send_current_text_without_paste() {
    let keyboard = us();
    for text in ["Old words.", "Fresh speech: ABC xyz 123!? @#$%&*()_+-=[]{};:'\",./<>\\|`~\nNext line."] {
        let mut target = Target::default();
        let mut typer = Typer::new(&Keys::plan(text, &keyboard, false).unwrap());
        assert_eq!(type_all(&mut typer, &mut target), Ok(()));
        assert_eq!(target.sent.len(), text.chars().count());
        // Every character goes out as physical scan codes. Ctrl and Alt never appear, so neither a
        // clipboard paste nor an app shortcut can run.
        assert!(target.sent.iter().flatten().all(|event| event.scan != 0 && event.flags & KEYEVENTF_SCANCODE != 0));
        assert!(!target.sent.iter().flatten().any(|event| [0x11, 0x12, 0xA2, 0xA3, 0xA4, 0xA5].contains(&event.vk)));
        if text.contains('\n') {
            // Shift+Enter avoids submitting chat forms.
            assert_eq!(keys(&target.sent[text.chars().count() - 11]), [0xA0, 0x0D, 0x0D, 0xA0]);
        }
    }
}

#[test]
fn caps_lock_preserves_case() {
    let mut target = Target::default();
    let mut typer = Typer::new(&Keys::plan("Aa!", &us(), true).unwrap());
    assert_eq!(type_all(&mut typer, &mut target), Ok(()));
    assert_eq!(keys(&target.sent[0]), [0x41, 0x41]);
    assert_eq!(keys(&target.sent[1]), [0xA0, 0x41, 0x41, 0xA0]);
    assert!(target.sent[0][1].flags & KEYEVENTF_KEYUP != 0);
}

#[test]
fn unsupported_text_is_rejected_before_any_input() {
    for text in ["Valid prefix \u{1F600}", "Valid prefix\tmore", "Valid prefix é"] {
        assert!(Keys::plan(text, &us(), false).is_err(), "{text:?}");
    }
}

#[test]
fn focus_change_stops_mid_transcript() {
    let mut target = Target::default();
    let mut typer = Typer::new(&Keys::plan("abc", &us(), false).unwrap());
    assert_eq!(typer.step(&mut target), None);
    target.focus_moved = true;
    assert_eq!(typer.step(&mut target), Some(Err(Stop::Focus)));
    assert_eq!(target.sent.len(), 1);
}

#[test]
fn modifier_stops_input() {
    let mut target = Target { modifiers: true, ..Target::default() };
    let mut typer = Typer::new(&Keys::plan("abc", &us(), false).unwrap());
    assert_eq!(typer.step(&mut target), Some(Err(Stop::Modifiers)));
    assert!(target.sent.is_empty());
}

#[test]
fn caps_or_layout_change_stops_input() {
    let mut target = Target { layout_changed: true, ..Target::default() };
    let mut typer = Typer::new(&Keys::plan("abc", &us(), false).unwrap());
    assert_eq!(typer.step(&mut target), Some(Err(Stop::Layout)));
    assert!(target.sent.is_empty());
}

#[test]
fn partial_input_releases_our_held_keys() {
    let mut target = Target { accept: vec![2, 2], ..Target::default() };
    let mut typer = Typer::new(&Keys::plan("A", &us(), false).unwrap());
    assert_eq!(typer.step(&mut target), Some(Err(Stop::Input)));
    let cleanup = &target.sent[1];
    assert_eq!(keys(cleanup), [0x41, 0xA0]);
    assert!(cleanup.iter().all(|event| event.flags & KEYEVENTF_KEYUP != 0));
}

#[test]
fn paste_is_ctrl_v_with_scan_codes() {
    let events = Keys::paste(&us());
    assert_eq!(keys(&events), [0xA2, 0x56, 0x56, 0xA2]);
    assert_eq!(
        events.iter().map(|event| event.flags & KEYEVENTF_KEYUP != 0).collect::<Vec<_>>(),
        [false, false, true, true]
    );
    assert!(events.iter().all(|event| event.scan != 0 && event.flags & KEYEVENTF_SCANCODE != 0));
}
