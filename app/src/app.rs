//! The dictation controller: shortcuts start and stop a recording, Whisper transcribes it on this PC, and
//! the transcript is pasted, typed or copied. Everything here runs on the UI thread; slow work runs on
//! threads that post an `Event` back.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value, json};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use whisper_flow::engine::{self, Engine, ProcessRunner, Setup, Transcription};
use whisper_flow::history::{History, remove_recording};
use whisper_flow::recordings::{self, RETENTION_DAYS};
use whisper_flow::settings::{self, CTRL_WINDOWS, MODELS, MOUSE4, Settings};
use whisper_flow::typing::{Keys, Stop, Typer, TypingTarget, Win32Keyboard, send_input};

use crate::audio::{self, Capture, Recorded};
use crate::hotkeys::{Action, CHORDS, Hotkeys};
use crate::overlay::{self, Overlay};
use crate::win::{self, Target};
use crate::{Deferred, post_event, webui};

pub const TIMER_TICK: usize = 1;
pub const TIMER_DELIVER: usize = 2;
pub const TIMER_TYPE: usize = 3;
pub const TIMER_NOTICE: usize = 5;
pub const TIMER_IDLE: usize = 6;
/// Whisper leaves memory after this long without a dictation. It loads again as the next one starts.
const IDLE_MILLISECONDS: u32 = 3 * 60 * 1000;

/// Work finished on another thread.
pub enum Event {
    Recorded(Result<Recorded, String>),
    Transcribed { job: u64, result: Result<Transcription, engine::Error>, audio: Option<PathBuf>, again: Option<i64> },
    Page(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Ready,
    Recording,
    Processing,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Hold,
    Toggle,
    Button,
}

/// Remote-desktop typing in progress, one key per timer step.
struct Typing {
    text: String,
    copied: bool,
    typer: Typer,
    target: Target,
    layout: Win32Keyboard,
    caps_lock: bool,
}

struct Window(Target, Win32Keyboard, bool);

impl TypingTarget for Window {
    fn focused(&self) -> bool {
        win::focus_target() == Some(self.0)
    }
    fn modifiers_down(&self) -> bool {
        win::modifiers_down()
    }
    fn layout_unchanged(&self) -> bool {
        win::layout_of(self.0.window) == self.1.0 && win::caps_lock() == self.2
    }
    fn send(&mut self, events: &[whisper_flow::typing::KeyEvent]) -> usize {
        send_input(events)
    }
}

pub struct App {
    main: HWND,
    data: PathBuf,
    repo: PathBuf,
    pub settings: Settings,
    source: Settings,
    history: History,
    phase: Phase,
    mode: Mode,
    hold_action: Option<Action>,
    target: Option<Target>,
    capture: Option<Capture>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    job: u64,
    /// Whisper in its own process, shared with the transcription threads.
    engine: Arc<Mutex<Engine>>,
    backend: String,
    latest: String,
    pending_paste: Option<(String, Instant)>,
    pending_audio: Option<String>,
    typing: Option<Typing>,
    overlay: Overlay,
    overlay_point: POINT,
    hotkeys: Hotkeys,
    pub deferred: Vec<Deferred>,
    pub closing: bool,
    feedback: (String, bool),
    ticks: u32,
}

impl App {
    pub fn new(main: HWND, data: PathBuf, repo: PathBuf) -> App {
        let settings = settings::load(&data);
        let history = History::new(&data);
        recordings::purge(history.recordings(), SystemTime::now());
        let latest = if settings.keep_history {
            history.transcripts().ok().and_then(|rows| rows.into_iter().next()).map(|row| row.body).unwrap_or_default()
        } else {
            String::new()
        };
        let mut app = App {
            main,
            data: data.clone(),
            repo,
            source: settings.clone(),
            settings,
            history,
            phase: Phase::Ready,
            mode: Mode::Button,
            hold_action: None,
            target: None,
            capture: None,
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            job: 0,
            engine: Arc::new(Mutex::new(Engine::new(Some(data.join("whisper.log"))))),
            backend: String::new(),
            latest,
            pending_paste: None,
            pending_audio: None,
            typing: None,
            overlay: Overlay::new(),
            overlay_point: POINT { x: 0, y: 0 },
            hotkeys: Hotkeys::new(main),
            deferred: Vec::new(),
            closing: false,
            feedback: (String::new(), false),
            ticks: 0,
        };
        let settings = app.settings.clone();
        let problems = app.hotkeys.install(&settings.hold, &settings.toggle, settings.ctrl_windows_hold);
        if !problems.is_empty() {
            app.feedback = (problems.join(" "), true);
        }
        app
    }

    pub fn busy(&self) -> bool {
        self.phase != Phase::Ready || self.typing.is_some()
    }

    pub fn tooltip(&self) -> String {
        format!("Whisper flow · {}", self.texts().0)
    }

    pub fn latest(&self) -> &str {
        &self.latest
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data.clone()
    }

    // ---- Shortcuts ----------------------------------------------------------------------------

    pub fn hotkey(&mut self, id: usize) {
        if let Some(action) = self.hotkeys.action_for(id) {
            self.shortcut(action);
        }
    }

    pub fn mouse4(&mut self) {
        self.shortcut(Action::Hold);
    }

    pub fn ctrl_windows_timer(&mut self) {
        if self.hotkeys.ctrl_windows_started() {
            self.shortcut(Action::HoldCtrlWindows);
        }
    }

    pub fn ctrl_windows_cancel(&mut self) {
        if self.hold_action == Some(Action::HoldCtrlWindows) {
            self.cancel();
        }
    }

    fn shortcut(&mut self, action: Action) {
        if action == Action::Cancel {
            self.cancel();
            return;
        }
        match self.phase {
            Phase::Ready => {
                let hold = matches!(action, Action::Hold | Action::HoldCtrlWindows);
                if !hold || self.hotkeys.hold_down(action, &self.settings.hold) {
                    self.start_recording(Some(action));
                }
            }
            Phase::Recording if action == Action::Toggle && self.mode == Mode::Toggle => self.stop_recording(),
            _ => {}
        }
    }

    // ---- Recording ----------------------------------------------------------------------------

    fn start_recording(&mut self, action: Option<Action>) {
        self.timer_stop(TIMER_NOTICE);
        self.overlay.hide();
        self.hold_action = action.filter(|action| matches!(action, Action::Hold | Action::HoldCtrlWindows));
        self.mode = match action {
            None => Mode::Button,
            Some(Action::Toggle) => Mode::Toggle,
            Some(_) => Mode::Hold,
        };
        self.target = if self.mode == Mode::Button {
            None
        } else {
            win::focus_target().filter(|target| target.process != std::process::id())
        };
        self.overlay_point = win::cursor();
        self.source = self.settings.clone();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.started = Instant::now();
        self.hotkeys.enable_cancel();
        self.set_feedback("", false, false);
        self.set_phase(Phase::Recording);
        self.capture = Some(Capture::start(
            self.source.microphone.clone(),
            self.history.recordings().to_path_buf(),
            win::recording_stem(),
            move |result| post_event(Event::Recorded(result)),
        ));
        self.warm_up();
    }

    /// Start Whisper loading while the user speaks, so it is ready when the recording ends. Setup that
    /// needs installing waits for the transcription, which reports its progress and failures.
    fn warm_up(&mut self) {
        let Some(python) = Setup::discover(&self.repo).ready() else {
            return;
        };
        let launch = engine::worker_command(&python, &self.repo, &self.source);
        let Ok(mut engine) = self.engine.try_lock() else {
            return;
        };
        if let Err(error) = engine.start(&launch) {
            whisper_flow::log::warn(&format!("Whisper could not start ahead of the transcription: {error}"));
        }
    }

    fn stop_recording(&mut self) {
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        self.set_phase(Phase::Processing);
    }

    pub fn cancel(&mut self) {
        if !matches!(self.phase, Phase::Recording | Phase::Processing) || self.cancel.load(Ordering::SeqCst) {
            return;
        }
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        if self.pending_paste.take().is_some() {
            self.discard_audio();
            self.finish("Dictation canceled.", false, "");
        } else if self.typing.is_some() {
            self.typing_finished(Err(Stop::Input), true);
        } else {
            // The transcription sees the flag and stops Whisper's process.
            self.set_feedback("Canceling dictation…", false, false);
        }
    }

    pub fn tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        if self.phase == Phase::Recording
            && let Some(action) = self.hold_action
            && !self.hotkeys.hold_down(action, &self.settings.hold)
        {
            self.stop_recording();
        }
        let level = match (&self.capture, self.phase) {
            (Some(capture), Phase::Recording) => capture.level(),
            _ => 0.0,
        };
        if self.ticks.is_multiple_of(3) && webui::is_open() && self.phase == Phase::Recording {
            webui::send(&json!({"type": "level", "value": level}));
        }
        if self.phase != Phase::Ready && self.mode != Mode::Button && self.source.show_indicator {
            let title = if self.cancel.load(Ordering::SeqCst) {
                "Canceling…".to_string()
            } else if self.phase == Phase::Processing {
                if self.typing.is_some() { "Typing…" } else { "Transcribing…" }.to_string()
            } else {
                let seconds = self.started.elapsed().as_secs();
                format!("Listening · {:02}:{:02}", seconds / 60, seconds % 60)
            };
            let mode =
                if self.phase == Phase::Recording { overlay::Mode::Recording } else { overlay::Mode::Processing };
            self.overlay.update(&title, mode, level, self.overlay_point);
        }
    }

    fn on_recorded(&mut self, result: Result<Recorded, String>) {
        self.capture = None;
        let recorded = match result {
            Err(error) if self.cancel.load(Ordering::SeqCst) || self.closing => {
                let _ = error;
                return self.finish("Dictation canceled.", false, "");
            }
            Err(error) => {
                whisper_flow::log::error(&format!("Microphone capture failed: {error}"));
                return self.finish(&error, true, "");
            }
            Ok(recorded) => recorded,
        };
        if self.cancel.load(Ordering::SeqCst) || self.closing {
            remove_recording(&recorded.path);
            return self.finish("Dictation canceled.", false, "");
        }
        if recorded.seconds < 0.28 {
            remove_recording(&recorded.path);
            return self.finish(
                "No speech captured. Try holding the shortcut a little longer.",
                false,
                "No speech captured",
            );
        }
        if self.phase == Phase::Recording {
            // The microphone stopped by itself (for example, it was unplugged after the last block).
            self.set_phase(Phase::Processing);
        }
        recordings::purge(self.history.recordings(), SystemTime::now());
        self.transcribe(recorded.path, None);
    }

    /// Transcribe `audio` on a thread. A re-transcription (`again`) leaves the stored recording alone.
    fn transcribe(&mut self, audio: PathBuf, again: Option<i64>) {
        self.job += 1;
        let job = self.job;
        let setup = Setup::discover(&self.repo);
        let (settings, cancel, engine) = (self.source.clone(), self.cancel.clone(), self.engine.clone());
        thread::spawn(move || {
            let result = transcribe(&setup, &settings, &audio, &engine, &cancel);
            let audio = if again.is_some() { None } else { Some(audio) };
            post_event(Event::Transcribed { job, result, audio, again });
        });
    }

    fn on_transcribed(
        &mut self,
        job: u64,
        result: Result<Transcription, engine::Error>,
        audio: Option<PathBuf>,
        again: Option<i64>,
    ) {
        if job != self.job {
            return;
        }
        if again.is_some() {
            return self.on_transcribed_again(again.unwrap_or_default(), result);
        }
        self.pending_audio =
            audio.as_ref().and_then(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned());
        if self.cancel.load(Ordering::SeqCst) || self.closing {
            self.discard_audio();
            return self.finish("Dictation canceled.", false, "");
        }
        let transcription = match result {
            Ok(transcription) => transcription,
            Err(engine::Error::Canceled) => {
                self.discard_audio();
                return self.finish("Dictation canceled.", false, "");
            }
            Err(engine::Error::Failed(reason)) => {
                whisper_flow::log::error(&format!("Transcription failed: {reason}"));
                self.discard_audio();
                return self.finish(&format!("Transcription failed. {reason}"), true, "Transcription failed");
            }
        };
        self.backend = transcription.backend;
        if transcription.text.is_empty() {
            self.discard_audio();
            return self.finish("No speech detected. Check the microphone and try again.", false, "No speech detected");
        }
        self.pending_paste = Some((transcription.text, Instant::now() + std::time::Duration::from_millis(800)));
        self.deliver();
    }

    fn discard_audio(&mut self) {
        if let Some(name) = self.pending_audio.take() {
            remove_recording(&self.history.recordings().join(name));
        }
    }

    // ---- Delivery -----------------------------------------------------------------------------

    pub fn deliver(&mut self) {
        self.timer_stop(TIMER_DELIVER);
        let Some((text, deadline)) = self.pending_paste.clone() else {
            return;
        };
        let eligible = self.source.auto_paste && self.target.is_some() && win::focus_target() == self.target;
        if eligible && win::modifiers_down() && Instant::now() < deadline {
            // Wait for the shortcut's modifier keys to come up, or Ctrl+V becomes another shortcut.
            self.timer_start(TIMER_DELIVER, 30);
            return;
        }
        self.pending_paste = None;
        let copied = win::set_clipboard(self.main, &text);
        let target = self.target.filter(|_| eligible);
        if let Some(target) = target
            && self.source.remote_typing
        {
            let layout = Win32Keyboard(win::layout_of(target.window));
            let caps_lock = win::caps_lock();
            match Keys::plan(&text, &layout, caps_lock) {
                Ok(batches) => {
                    self.typing = Some(Typing { text, copied, typer: Typer::new(&batches), target, layout, caps_lock });
                    self.show_state_override("Typing transcript", "Keep the text field focused. Press Esc to stop.");
                    self.timer_start(TIMER_TYPE, 10);
                }
                Err(_) => self.complete_delivery(&text, copied, false, Some("unsupported")),
            }
            return;
        }
        let inserted = copied && target.is_some_and(paste);
        self.complete_delivery(&text, copied, inserted, None);
    }

    pub fn type_step(&mut self) {
        let Some(typing) = &mut self.typing else {
            self.timer_stop(TIMER_TYPE);
            return;
        };
        let mut window = Window(typing.target, typing.layout, typing.caps_lock);
        if let Some(result) = typing.typer.step(&mut window) {
            self.typing_finished(result, false);
        }
    }

    fn typing_finished(&mut self, result: Result<(), Stop>, canceled: bool) {
        self.timer_stop(TIMER_TYPE);
        let Some(typing) = self.typing.take() else {
            return;
        };
        let error = match (canceled, result) {
            (true, _) => Some("canceled"),
            (false, Ok(())) => None,
            (false, Err(Stop::Focus)) => Some("focus"),
            (false, Err(Stop::Modifiers)) => Some("modifiers"),
            (false, Err(Stop::Layout)) => Some("layout"),
            (false, Err(Stop::Input)) => Some("input"),
        };
        self.complete_delivery(&typing.text, typing.copied, error.is_none(), error);
    }

    fn complete_delivery(&mut self, text: &str, copied: bool, inserted: bool, typing_error: Option<&str>) {
        let mut saved = true;
        self.set_latest(text);
        if self.source.keep_history {
            if self.history.add(text, self.pending_audio.as_deref()).is_err() {
                whisper_flow::log::error("Could not save transcript history.");
                saved = false;
                self.discard_audio();
            } else {
                self.send_history();
            }
        } else {
            // With history off, the recording was only kept until Whisper read it.
            self.discard_audio();
        }
        self.pending_audio = None;
        let message = delivery_message(copied, inserted, typing_error, self.source.remote_typing, saved);
        let notice = if typing_error.is_some() {
            "Typing stopped"
        } else if inserted {
            ""
        } else if copied {
            "Copied · Ctrl + V"
        } else {
            "Clipboard busy"
        };
        self.finish(&message, typing_error.is_some() || !saved || !copied, notice);
    }

    fn finish(&mut self, message: &str, error: bool, notice: &str) {
        self.hotkeys.release(Action::Cancel);
        self.set_phase(Phase::Ready);
        self.set_feedback(message, error, false);
        if !notice.is_empty() && self.mode != Mode::Button && self.source.show_indicator {
            self.overlay.update(notice, overlay::Mode::Notice, 0.0, self.overlay_point);
            self.timer_start(TIMER_NOTICE, 1600);
        }
    }

    pub fn notice_done(&mut self) {
        self.timer_stop(TIMER_NOTICE);
        if self.phase == Phase::Ready {
            self.overlay.hide();
        }
    }

    // ---- Transcribe again ---------------------------------------------------------------------

    fn transcribe_again(&mut self, id: i64) {
        if self.phase != Phase::Ready {
            return;
        }
        let audio = self.history.recording(id).ok().flatten();
        let Some(audio) = audio else {
            return self.set_feedback(
                &format!("No stored recording for this transcript. Recordings are kept for {RETENTION_DAYS} days."),
                true,
                false,
            );
        };
        if recordings::read(&audio).is_err() {
            return self.set_feedback("The stored recording could not be read.", true, false);
        }
        self.mode = Mode::Button;
        self.source = self.settings.clone();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.hotkeys.enable_cancel();
        self.set_phase(Phase::Processing);
        self.transcribe(audio, Some(id));
    }

    fn on_transcribed_again(&mut self, id: i64, result: Result<Transcription, engine::Error>) {
        if self.cancel.load(Ordering::SeqCst) || self.closing {
            return self.finish("Re-transcription canceled.", false, "");
        }
        let transcription = match result {
            Ok(transcription) => transcription,
            Err(engine::Error::Canceled) => {
                return self.finish("Re-transcription canceled.", false, "");
            }
            Err(engine::Error::Failed(reason)) => {
                whisper_flow::log::error(&format!("Re-transcription failed: {reason}"));
                return self.finish(&format!("Re-transcription failed. {reason}"), true, "");
            }
        };
        self.backend = transcription.backend.clone();
        if transcription.text.is_empty() {
            return self.finish("No speech detected in the stored recording.", true, "");
        }
        let updated = match self.history.update(id, &transcription.text) {
            Ok(updated) => updated,
            Err(_) => {
                return self.finish("The new transcript could not be saved to history.", true, "");
            }
        };
        self.send_history();
        self.set_latest(&transcription.text);
        let message = if updated {
            format!("Transcribed again on {}. The history entry was updated.", self.backend)
        } else {
            format!(
                "Transcribed again on {}. The history entry was deleted meanwhile, so the text is only in Latest transcript.",
                self.backend
            )
        };
        self.finish(&message, false, "");
    }

    // ---- Whisper's memory ---------------------------------------------------------------------

    /// Stop Whisper after a quiet spell. A transcription in progress keeps it.
    pub fn idle(&mut self) {
        self.timer_stop(TIMER_IDLE);
        if self.phase == Phase::Ready
            && let Ok(mut engine) = self.engine.try_lock()
        {
            engine.stop();
        }
        self.send_usage();
    }

    fn unload(&mut self) {
        if let Ok(mut engine) = self.engine.try_lock() {
            engine.stop();
        }
    }

    // ---- State and the window -----------------------------------------------------------------

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        if phase == Phase::Ready {
            self.timer_stop(TIMER_TICK);
            if self.typing.is_none() {
                self.overlay.hide();
            }
            self.timer_start(TIMER_IDLE, IDLE_MILLISECONDS);
        } else {
            self.timer_start(TIMER_TICK, 33);
            self.timer_stop(TIMER_IDLE);
        }
        self.deferred.push(Deferred::Tooltip);
        self.send_state(None);
    }

    /// Title, details and status line for the current phase.
    fn texts(&self) -> (String, String, String) {
        let stop = match self.mode {
            Mode::Hold => "Release the shortcut to finish. Press Esc to cancel.",
            Mode::Toggle => "Use the same shortcut to finish. Press Esc to cancel.",
            Mode::Button => "Click stop when you’re done speaking.",
        };
        let (title, details) = match self.phase {
            Phase::Ready => (
                "Ready to dictate".to_string(),
                "Put your cursor where you want the text, then use a shortcut below.".to_string(),
            ),
            Phase::Recording => ("Listening".to_string(), stop.to_string()),
            Phase::Processing => {
                ("Transcribing".to_string(), "Whisper is turning your recording into text on this PC.".to_string())
            }
        };
        let place = if self.backend.is_empty() { "this PC".to_string() } else { format!("this PC ({})", self.backend) };
        (title, details, format!("{} · {place}", self.settings.model_name()))
    }

    fn send_state(&self, custom: Option<(&str, &str)>) {
        if !webui::is_open() {
            return;
        }
        let (title, details, status) = self.texts();
        let (title, details) =
            custom.map_or((title, details), |(title, details)| (title.to_string(), details.to_string()));
        let phase = match self.phase {
            Phase::Ready => "ready",
            Phase::Recording => "recording",
            Phase::Processing => "processing",
        };
        webui::send(&json!({"type": "state", "phase": phase, "title": title, "details": details, "status": status}));
    }

    fn show_state_override(&mut self, title: &str, details: &str) {
        self.send_state(Some((title, details)));
    }

    fn set_feedback(&mut self, message: &str, error: bool, settings: bool) {
        self.feedback = (message.to_string(), error);
        webui::send(&json!({"type": "feedback", "message": message, "error": error, "settings": settings}));
    }

    fn set_latest(&mut self, text: &str) {
        self.latest = text.to_string();
        webui::send(&json!({"type": "latest", "text": text}));
    }

    fn send_history(&self) {
        if !webui::is_open() {
            return;
        }
        let rows: Vec<Value> = self
            .history
            .transcripts()
            .unwrap_or_default()
            .into_iter()
            .map(|row| json!({"id": row.id, "created_at": row.created_at, "body": row.body}))
            .collect();
        webui::send(&json!({"type": "history", "rows": rows}));
    }

    fn send_usage(&self) {
        if !webui::is_open() {
            return;
        }
        // A busy engine is transcribing, so Whisper is loaded.
        let whisper = match self.engine.try_lock() {
            Ok(mut engine) => engine.running().then(|| engine.pid()).flatten(),
            Err(_) => None,
        };
        let loaded = whisper.is_some() || self.engine.try_lock().is_err();
        let engine = if loaded {
            let memory = whisper
                .and_then(win::process_memory)
                .map_or(String::new(), |bytes| format!(", {}", readable_size(bytes)));
            format!("Loaded ({}{memory}). Unloads after 3 idle minutes.", self.settings.model_name())
        } else {
            "Not loaded. Loads when you start dictating.".to_string()
        };
        let memory = win::process_memory(std::process::id()).map_or("Unavailable".into(), readable_size);
        webui::send(&json!({"type": "usage", "engine": engine, "memory": memory}));
    }

    fn send_shortcuts(&self) {
        let (hold, toggle, ctrl_windows) = self.hotkeys.active();
        let mut holds = Vec::new();
        if hold && !self.settings.hold.is_empty() {
            holds.push(self.settings.hold.replace('+', " + "));
        }
        if ctrl_windows {
            holds.push(CTRL_WINDOWS.to_string());
        }
        let hold = if holds.is_empty() { "Disabled".to_string() } else { holds.join(" or ") };
        let toggle = if toggle && !self.settings.toggle.is_empty() {
            self.settings.toggle.replace('+', " + ")
        } else {
            "Disabled".into()
        };
        webui::send(&json!({"type": "shortcuts", "hold": hold, "toggle": toggle}));
    }

    /// Everything the page needs after it loads.
    fn send_all(&self) {
        let chords: Vec<Value> = CHORDS.iter().map(|(name, _, _)| json!([name, name.replace('+', " + ")])).collect();
        let mut microphones = audio::microphones();
        if !self.settings.microphone.is_empty() && !microphones.contains(&self.settings.microphone) {
            microphones.push(self.settings.microphone.clone());
        }
        webui::send(&json!({
            "type": "init",
            "settings": self.settings,
            "microphones": microphones,
            "models": MODELS.iter().map(|(key, name)| json!([key, name])).collect::<Vec<_>>(),
            "chords": chords,
            "mouse4": MOUSE4,
            "retention": RETENTION_DAYS,
        }));
        self.send_state(None);
        self.send_shortcuts();
        webui::send(&json!({"type": "latest", "text": self.latest}));
        webui::send(
            &json!({"type": "feedback", "message": self.feedback.0, "error": self.feedback.1, "settings": false}),
        );
        self.send_history();
        self.send_usage();
    }

    fn on_page(&mut self, text: String) {
        let Ok(message) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let kind = message.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = message.get("id").and_then(Value::as_i64);
        match kind {
            "ready" => self.send_all(),
            "record" => match self.phase {
                Phase::Ready => self.start_recording(None),
                Phase::Recording => self.stop_recording(),
                Phase::Processing => {}
            },
            "cancel" => self.cancel(),
            "copy" => {
                let text = message.get("text").and_then(Value::as_str).unwrap_or_default();
                if !text.is_empty() {
                    let copied = win::set_clipboard(self.main, text);
                    self.set_feedback(
                        if copied { "Copied to clipboard." } else { "The clipboard was busy. Try again." },
                        !copied,
                        false,
                    );
                }
            }
            "settings" => {
                if let Some(values) = message.get("values").and_then(Value::as_object) {
                    self.apply_settings(values);
                }
            }
            "vocabulary" => {
                let text = message.get("text").and_then(Value::as_str).unwrap_or_default();
                let updated = Settings { vocabulary: text.to_string(), ..self.settings.clone() };
                let status = if settings::save(&self.data, &updated).is_ok() {
                    self.settings = updated;
                    "Dictionary saved."
                } else {
                    "Dictionary could not be saved."
                };
                webui::send(&json!({"type": "dictionary", "message": status}));
            }
            "delete" => {
                if let Some(id) = id {
                    if self.history.delete(id).is_err() {
                        self.set_feedback("Couldn’t delete the selected transcript.", true, false);
                    }
                    let latest =
                        self.history.transcripts().ok().and_then(|rows| rows.into_iter().next()).map(|row| row.body);
                    self.set_latest(&latest.unwrap_or_default());
                    self.send_history();
                }
            }
            "clear" => {
                if self.history.clear().is_err() {
                    self.set_feedback("Couldn’t clear local history.", true, false);
                }
                self.set_latest("");
                self.send_history();
            }
            "again" => {
                if let Some(id) = id {
                    self.transcribe_again(id);
                }
            }
            "usage" => self.send_usage(),
            _ => {}
        }
    }

    fn apply_settings(&mut self, values: &Map<String, Value>) {
        if self.phase != Phase::Ready {
            return;
        }
        let updated = self.settings.merged(values);
        if !updated.hold.is_empty() && updated.hold == updated.toggle {
            return self.set_feedback("Choose different shortcuts for hold to talk and hands-free.", true, true);
        }
        let previous = self.settings.clone();
        let hotkeys_changed = (&updated.hold, &updated.toggle, updated.ctrl_windows_hold)
            != (&previous.hold, &previous.toggle, previous.ctrl_windows_hold);
        if hotkeys_changed {
            let problems = self.hotkeys.install(&updated.hold, &updated.toggle, updated.ctrl_windows_hold);
            if !problems.is_empty() {
                self.hotkeys.install(&previous.hold, &previous.toggle, previous.ctrl_windows_hold);
                self.send_shortcuts();
                return self.set_feedback(&problems.join(" "), true, true);
            }
        }
        if settings::save(&self.data, &updated).is_err() {
            if hotkeys_changed {
                self.hotkeys.install(&previous.hold, &previous.toggle, previous.ctrl_windows_hold);
            }
            self.send_shortcuts();
            return self.set_feedback("Settings could not be saved.", true, true);
        }
        self.settings = updated;
        self.send_shortcuts();
        self.set_feedback("Settings saved.", false, true);
        if (&previous.model, &previous.device) != (&self.settings.model, &self.settings.device) {
            // Free the old model now; the next dictation loads the new one.
            self.unload();
        }
        self.set_phase(self.phase);
        self.send_usage();
    }

    // ---- Events, timers and shutdown ----------------------------------------------------------

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Recorded(result) => self.on_recorded(result),
            Event::Transcribed { job, result, audio, again } => self.on_transcribed(job, result, audio, again),
            Event::Page(text) => self.on_page(text),
        }
    }

    fn timer_start(&self, id: usize, milliseconds: u32) {
        // SAFETY: timers on our own window.
        unsafe { SetTimer(self.main, id, milliseconds, None) };
    }

    fn timer_stop(&self, id: usize) {
        // SAFETY: timers on our own window.
        unsafe { KillTimer(self.main, id) };
    }

    pub fn shutdown(&mut self) {
        self.closing = true;
        self.cancel.store(true, Ordering::SeqCst);
        for timer in [TIMER_TICK, TIMER_DELIVER, TIMER_TYPE, TIMER_NOTICE, TIMER_IDLE] {
            self.timer_stop(timer);
        }
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        self.typing = None;
        self.overlay.hide();
        self.hotkeys.close();
        // A transcription thread holding the engine sees the cancel flag and stops Whisper itself.
        if let Ok(mut engine) = self.engine.try_lock() {
            engine.stop();
        }
    }
}

/// Set up Python if needed, then have Whisper transcribe the WAV at `audio`.
fn transcribe(
    setup: &Setup,
    settings: &Settings,
    audio: &std::path::Path,
    engine: &Mutex<Engine>,
    cancel: &AtomicBool,
) -> Result<Transcription, engine::Error> {
    let python = engine::prepare(setup, &ProcessRunner, cancel)?;
    let launch = engine::worker_command(&python, &setup.repo, settings);
    let unreadable = |error: std::io::Error| engine::Error::Failed(format!("The recording could not be read: {error}"));
    let wav = recordings::read(audio).map_err(unreadable)?;
    let body = engine::request(settings, audio).map_err(unreadable)?;
    // The first run may download the model; after that Whisper runs far faster than real time.
    let seconds = wav.frames / u64::from(wav.sample_rate.max(1));
    let timeout = Duration::from_secs(600 + 3 * seconds);
    let mut engine = engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    engine.transcribe(body, &launch, timeout, cancel)
}

fn paste(target: Target) -> bool {
    if win::focus_target() != Some(target) || win::modifiers_down() {
        return false;
    }
    let events = Keys::paste(&Win32Keyboard(win::layout_of(target.window)));
    send_input(&events) == events.len()
}

fn delivery_message(copied: bool, inserted: bool, typing_error: Option<&str>, typed: bool, saved: bool) -> String {
    let mut message = if inserted {
        if typed { "Text sent as keyboard input." } else { "Paste sent to the active app." }.to_string()
    } else {
        "Copied to clipboard. Press Ctrl + V to paste.".to_string()
    };
    if !copied {
        message = if inserted {
            message + " The clipboard was busy."
        } else {
            "The clipboard was busy. Use Copy next to Latest transcript to try again.".into()
        };
    }
    if let Some(error) = typing_error {
        message = match error {
            "unsupported" => {
                "This transcript contains characters that cannot be typed with the current keyboard layout."
            }
            "focus" => "Typing stopped because the focused app changed.",
            "modifiers" => "Typing stopped because a modifier key was pressed.",
            "layout" => "Typing stopped because the keyboard layout or Caps Lock changed.",
            "input" => "Windows could not send all keyboard input.",
            _ => "Typing canceled.",
        }
        .to_string()
            + " The full transcript is available in Latest transcript.";
        if error != "unsupported" {
            message += " Some text may already have been inserted; check before trying again.";
        }
    }
    if !saved {
        message += " Local history could not save this transcript.";
    }
    message
}

fn readable_size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / f64::from(1 << 30))
    } else {
        format!("{:.0} MB", bytes as f64 / f64::from(1 << 20))
    }
}
