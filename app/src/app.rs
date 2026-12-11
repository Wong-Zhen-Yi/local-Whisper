//! The dictation controller: shortcuts start and stop a recording, Whisper transcribes it on this PC, and
//! the transcript is pasted, typed or copied. Everything here runs on the UI thread; slow work runs on
//! threads that post an `Event` back.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value, json};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use whisper_flow::engine::{self, Engine, ProcessRunner, Progress, Setup, Transcription};
use whisper_flow::history::{History, Transcript};
use whisper_flow::recordings::{self, PendingRecording, RETENTION_DAYS};
use whisper_flow::settings::{self, CTRL_WINDOWS, MODELS, MOUSE4, Settings};
use whisper_flow::typing::{Keys, Stop, Typer, TypingTarget, Win32Keyboard, send_batch, send_input};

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

/// Work finished on another thread.
pub enum Event {
    Recorded(Result<Recorded, String>),
    Transcribed(TranscriptionJob, Result<Transcription, engine::Error>),
    Progress(Progress),
    StoredAudio {
        id: i64,
        audio: Option<PathBuf>,
        session: bool,
    },
    Saved {
        copied: bool,
        inserted: bool,
        typing_error: Option<&'static str>,
        saved: bool,
    },
    LongformSaved {
        saved: bool,
    },
    /// A meeting recording was moved into history, or discarded while it was being saved.
    SessionKept {
        id: Option<i64>,
        seconds: f64,
        file: Option<String>,
    },
    LiveText(String),
    Updated {
        text: String,
        result: rusqlite::Result<bool>,
        session: bool,
    },
    History(Vec<Transcript>),
    Latest(String),
    HistoryChanged {
        latest: String,
        error: Option<&'static str>,
    },
    Usage,
    Quit,
    Page(String),
}

pub enum TranscriptionJob {
    Dictation(PendingRecording),
    Again(i64, PathBuf),
    /// A stored meeting recording or earlier long-form file. Updates that history row. Does not paste.
    Session(i64, PathBuf),
    /// Imported media normalized into this WAV, always kept with history for later analysis.
    Longform(PendingRecording),
}

impl TranscriptionJob {
    fn path(&self) -> &std::path::Path {
        match self {
            Self::Dictation(audio) | Self::Longform(audio) => audio.path(),
            Self::Again(_, path) | Self::Session(_, path) => path,
        }
    }
}

type HistoryTask = Box<dyn FnOnce(&History) + Send>;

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

/// Which surface owns the microphone or Whisper. Dictation pastes; the others stay on the Transcribe page.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Activity {
    Dictation,
    /// Live capture for a meeting, podcast, or earnings call.
    Session,
    /// A file chosen on the Transcribe page.
    Import,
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
    recordings: PathBuf,
    history: mpsc::Sender<HistoryTask>,
    phase: Phase,
    mode: Mode,
    hold_action: Option<Action>,
    target: Option<Target>,
    capture: Option<Capture>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// Whisper in its own process, shared with the transcription threads.
    engine: Arc<Mutex<Engine>>,
    backend: String,
    latest: String,
    pending_paste: Option<(String, Instant)>,
    pending_audio: Option<PendingRecording>,
    typing: Option<Typing>,
    overlay: Overlay,
    overlay_point: POINT,
    hotkeys: Hotkeys,
    pub deferred: Vec<Deferred>,
    closing: bool,
    feedback: (String, bool),
    ticks: u32,
    /// File chosen on the Transcribe page. Preferred over `session_id` when both are set.
    longform_source: Option<PathBuf>,
    /// Meeting recording kept in history, waiting to be transcribed or already transcribed.
    session_id: Option<i64>,
    session_seconds: f64,
    /// Transcript produced while a session is still recording. Shown on the tray indicator.
    live_text: String,
    activity: Activity,
    /// The session WAV is being moved into history, before transcription.
    saving_session: bool,
}

impl App {
    pub fn new(main: HWND, data: PathBuf, repo: PathBuf) -> App {
        let settings = settings::load(&data);
        let history = History::new(&data);
        let recordings = history.recordings().to_path_buf();
        recordings::purge_pending(&recordings.join("pending"));
        let (history_tasks, tasks) = mpsc::channel::<HistoryTask>();
        let keep_history = settings.keep_history;
        thread::spawn(move || {
            recordings::purge(history.recordings(), SystemTime::now());
            if keep_history {
                post_event(Event::Latest(history.latest().ok().flatten().unwrap_or_default()));
            }
            for task in tasks {
                task(&history);
            }
        });
        let mut app = App {
            main,
            data: data.clone(),
            repo,
            source: settings.clone(),
            settings,
            recordings,
            history: history_tasks,
            phase: Phase::Ready,
            mode: Mode::Button,
            hold_action: None,
            target: None,
            capture: None,
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            engine: Arc::new(Mutex::new(Engine::new(Some(data.join("whisper.log"))))),
            backend: String::new(),
            latest: String::new(),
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
            longform_source: None,
            session_id: None,
            session_seconds: 0.0,
            live_text: String::new(),
            activity: Activity::Dictation,
            saving_session: false,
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
        if self.activity == Activity::Session && self.phase != Phase::Ready {
            let tail = transcript_tail(&self.live_text, 110);
            if tail.is_empty() {
                format!("Live · {}", format_clock(self.started.elapsed().as_secs_f64()))
            } else {
                format!("Live · {tail}")
            }
        } else {
            format!("Whisper flow · {}", self.texts().0)
        }
    }

    pub fn latest(&self) -> &str {
        &self.latest
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data.clone()
    }

    fn history_task(&self, task: impl FnOnce(&History) + Send + 'static) {
        self.history.send(Box::new(task)).expect("history thread is running");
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
        if self.closing {
            return;
        }
        self.timer_stop(TIMER_NOTICE);
        self.overlay.hide();
        self.activity = Activity::Dictation;
        self.saving_session = false;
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
            self.recordings.join("pending"),
            win::recording_stem(),
            move |result| post_event(Event::Recorded(result)),
        ));
        self.warm_up();
    }

    /// Start Whisper loading while the user speaks, so it is ready when the recording ends. Setup that
    /// needs installing waits for the transcription, which reports its progress and failures.
    fn warm_up(&self) {
        let (repo, settings, cancel, engine) =
            (self.repo.clone(), self.source.clone(), self.cancel.clone(), self.engine.clone());
        thread::spawn(move || {
            let Some(python) = Setup::discover(&repo).ready() else { return };
            if let Ok(mut engine) = engine.try_lock()
                && !cancel.load(Ordering::SeqCst)
            {
                let launch = engine::worker_command(&python, &repo, &settings);
                if let Err(error) = engine.start(&launch) {
                    whisper_flow::log::warn(&format!("Whisper could not start ahead of the transcription: {error}"));
                }
            }
            post_event(Event::Usage);
        });
    }

    fn stop_recording(&mut self) {
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        if self.activity == Activity::Session {
            self.saving_session = true;
            self.set_feedback("Saving the recording…", false, false);
        }
        self.set_phase(Phase::Processing);
    }

    /// Record a meeting, podcast, or call from the chosen microphones and computer outputs.
    /// Whisper loads while the recording starts so text can appear before it stops.
    fn start_session(&mut self, microphones: Vec<String>, outputs: Vec<String>, input_auto: bool, output_auto: bool) {
        if self.closing || self.phase != Phase::Ready {
            return;
        }
        self.timer_stop(TIMER_NOTICE);
        self.overlay.hide();
        self.hold_action = None;
        self.mode = Mode::Button;
        self.activity = Activity::Session;
        self.saving_session = false;
        self.target = None;
        self.session_id = None;
        self.session_seconds = 0.0;
        self.live_text.clear();
        self.longform_source = None;
        self.overlay_point = win::cursor();
        self.source = self.settings.clone();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.started = Instant::now();
        self.hotkeys.enable_cancel();
        self.set_feedback("", false, false);
        self.warm_up();
        self.set_phase(Phase::Recording);
        self.publish_file();
        webui::send(&json!({"type": "session-clock", "text": "00:00"}));
        webui::send(&json!({"type": "live-text", "text": ""}));
        webui::send(&json!({"type": "playback", "file": ""}));
        let (engine, settings, repo, cancel) =
            (self.engine.clone(), self.source.clone(), self.repo.clone(), self.cancel.clone());
        let transcribe = Box::new(move |path: &std::path::Path| {
            match transcribe_session(&Setup::discover(&repo), &settings, path, &engine, &cancel) {
                Ok(transcription) => transcription.text,
                Err(engine::Error::Canceled) => String::new(),
                Err(error) => {
                    whisper_flow::log::warn(&format!("Live transcription failed: {error}"));
                    String::new()
                }
            }
        });
        let publish = Box::new(|text: &str| post_event(Event::LiveText(text.to_string())));
        self.capture = Some(Capture::start_session(
            audio::SessionJob {
                checked_microphones: microphones,
                checked_outputs: outputs,
                input_auto,
                output_auto,
                directory: self.recordings.join("pending"),
                stem: win::recording_stem(),
                transcribe,
                publish,
            },
            move |result| post_event(Event::Recorded(result)),
        ));
    }

    pub fn cancel(&mut self) {
        if !matches!(self.phase, Phase::Recording | Phase::Processing) || self.cancel.load(Ordering::SeqCst) {
            return;
        }
        self.cancel.store(true, Ordering::SeqCst);
        let recording = self.capture.is_some();
        if let Some(capture) = &self.capture {
            capture.stop();
        }
        if self.pending_paste.take().is_some() {
            self.pending_audio = None;
            self.finish("Dictation canceled.", false, "");
        } else if self.typing.is_some() {
            if self.closing {
                self.typing = None;
                self.pending_audio = None;
                self.finish("Dictation canceled.", false, "");
            } else {
                self.typing_finished(Err(Stop::Input), true);
            }
        } else if self.activity == Activity::Session && (recording || self.saving_session) {
            self.set_feedback("Discarding the recording…", false, false);
        } else if recording {
            self.set_feedback("Canceling dictation…", false, false);
        } else {
            // The transcription sees the flag and stops Whisper's process.
            self.set_feedback("Canceling transcription…", false, false);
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
        if self.activity == Activity::Session
            && self.phase == Phase::Recording
            && webui::is_open()
            && self.ticks.is_multiple_of(30)
        {
            let clock = format_clock(self.started.elapsed().as_secs_f64());
            webui::send(&json!({"type": "session-clock", "text": clock}));
        }
        if self.activity == Activity::Session && self.phase != Phase::Ready {
            self.show_live_overlay(level);
        }
        let indicate = self.activity != Activity::Session
            && self.source.show_indicator
            && self.phase != Phase::Ready
            && self.mode != Mode::Button;
        if indicate {
            let title = if self.cancel.load(Ordering::SeqCst) {
                "Canceling…".to_string()
            } else if self.saving_session {
                "Saving recording…".to_string()
            } else if self.phase == Phase::Processing {
                if self.typing.is_some() { "Typing…" } else { "Transcribing…" }.to_string()
            } else {
                format!("Listening · {}", format_clock(self.started.elapsed().as_secs_f64()))
            };
            let mode =
                if self.phase == Phase::Recording { overlay::Mode::Recording } else { overlay::Mode::Processing };
            self.overlay.update(&title, mode, level, self.overlay_point);
        }
    }

    /// The tray indicator keeps the live transcript up after the window is closed.
    fn show_live_overlay(&mut self, level: f32) {
        let title = if self.cancel.load(Ordering::SeqCst) {
            "Canceling…".to_string()
        } else {
            let tail = transcript_tail(&self.live_text, 96);
            if tail.is_empty() {
                format!("Live · {}", format_clock(self.started.elapsed().as_secs_f64()))
            } else {
                format!("Live · {tail}")
            }
        };
        let mode = if self.phase == Phase::Recording { overlay::Mode::Recording } else { overlay::Mode::Processing };
        self.overlay.update(&title, mode, level, self.overlay_point);
    }

    fn on_recorded(&mut self, result: Result<Recorded, String>) {
        self.capture = None;
        let session = self.activity == Activity::Session;
        if self.cancel.load(Ordering::SeqCst) {
            drop(result);
            if session {
                self.live_text.clear();
                webui::send(&json!({"type": "live-text", "text": ""}));
                webui::send(&json!({"type": "playback", "file": ""}));
            }
            let message = if session { "Recording discarded." } else { "Dictation canceled." };
            return self.finish(message, false, "");
        }
        let recorded = match result {
            Err(error) => {
                whisper_flow::log::error(&format!("Microphone capture failed: {error}"));
                return self.finish(&error, true, "");
            }
            Ok(recorded) => recorded,
        };
        if recorded.seconds < 0.28 {
            let message = if session {
                "No speech captured."
            } else {
                "No speech captured. Try holding the shortcut a little longer."
            };
            return self.finish(message, false, "No speech captured");
        }
        if session {
            return self.keep_session(recorded);
        }
        if self.phase == Phase::Recording {
            // The microphone stopped by itself (for example, it was unplugged after the last block).
            self.set_phase(Phase::Processing);
        }
        self.history_task(|history| recordings::purge(history.recordings(), SystemTime::now()));
        self.transcribe(TranscriptionJob::Dictation(recorded.audio));
    }

    fn keep_session(&mut self, recorded: Recorded) {
        let seconds = recorded.seconds;
        let text = recorded.text;
        self.saving_session = true;
        if self.phase != Phase::Processing {
            self.set_phase(Phase::Processing);
        }
        self.set_feedback("Saving the recording…", false, false);
        self.history_task(move |history| {
            let id = match history.add_session(&text, recorded.audio) {
                Ok(id) => Some(id),
                Err(error) => {
                    whisper_flow::log::error(&format!("Could not save the session recording: {error}"));
                    None
                }
            };
            let file = id.and_then(|id| {
                history.recording(id).ok().flatten().and_then(|path| path.file_name()?.to_str().map(str::to_string))
            });
            post_event(Event::SessionKept { id, seconds, file });
        });
    }

    fn on_session_kept(&mut self, id: Option<i64>, seconds: f64, file: Option<String>) {
        if self.cancel.load(Ordering::SeqCst) {
            if let Some(id) = id {
                self.history_task(move |history| {
                    let _ = history.delete(id);
                });
            }
            self.send_history();
            return self.finish("Recording discarded.", false, "");
        }
        let Some(id) = id else {
            return self.finish("The recording could not be saved.", true, "");
        };
        self.session_id = Some(id);
        self.session_seconds = seconds;
        self.longform_source = None;
        self.saving_session = false;
        self.publish_file();
        self.send_history();
        if let Some(file) = file {
            webui::send(&json!({"type": "playback", "file": file}));
        }
        self.finish(
            &format!("Recorded {}. It is in History. Click Transcribe now or later.", format_clock(seconds)),
            false,
            "",
        );
    }

    fn transcribe(&self, job: TranscriptionJob) {
        let repo = self.repo.clone();
        let (settings, cancel, engine) = (self.source.clone(), self.cancel.clone(), self.engine.clone());
        let source = match &job {
            TranscriptionJob::Longform(_) => self.longform_source.clone(),
            _ => None,
        };
        thread::spawn(move || {
            let result = if matches!(job, TranscriptionJob::Longform(_)) {
                match source {
                    Some(source) => {
                        transcribe_longform(&Setup::discover(&repo), &settings, &source, job.path(), &engine, &cancel)
                    }
                    None => Err(engine::Error::Failed("Choose a media file first.".into())),
                }
            } else if matches!(job, TranscriptionJob::Session(..)) {
                transcribe_session(&Setup::discover(&repo), &settings, job.path(), &engine, &cancel)
            } else {
                transcribe(&Setup::discover(&repo), &settings, job.path(), &engine, &cancel)
            };
            post_event(Event::Transcribed(job, result));
        });
    }

    fn on_transcribed(&mut self, job: TranscriptionJob, result: Result<Transcription, engine::Error>) {
        let again = matches!(job, TranscriptionJob::Again(..));
        let session = matches!(job, TranscriptionJob::Session(..));
        let longform = matches!(job, TranscriptionJob::Longform(_));
        let label = if again { "Re-transcription" } else { "Transcription" };
        let canceled = if session {
            "Transcription canceled. The recording is still in History."
        } else if again {
            "Re-transcription canceled."
        } else if longform {
            "Transcription canceled."
        } else {
            "Dictation canceled."
        };
        if self.cancel.load(Ordering::SeqCst) {
            return self.finish(canceled, false, "");
        }
        let transcription = match result {
            Ok(transcription) => transcription,
            Err(engine::Error::Canceled) => return self.finish(canceled, false, ""),
            Err(engine::Error::Failed(reason)) => {
                whisper_flow::log::error(&format!("{label} failed: {reason}"));
                let notice = if again || session || longform { "" } else { "Transcription failed" };
                return self.finish(&format!("{label} failed. {reason}"), true, notice);
            }
        };
        self.backend = transcription.backend;
        match job {
            TranscriptionJob::Again(id, _) => self.save_transcribed_again(id, transcription.text),
            TranscriptionJob::Session(id, _) => {
                if transcription.text.is_empty() {
                    self.finish("No speech detected in the recording.", true, "")
                } else {
                    self.save_session_transcript(id, transcription.text);
                }
            }
            TranscriptionJob::Longform(audio) => self.finish_longform(transcription.text, audio),
            TranscriptionJob::Dictation(_) if transcription.text.is_empty() => {
                self.finish("No speech detected. Check the microphone and try again.", false, "No speech detected")
            }
            TranscriptionJob::Dictation(audio) => {
                self.pending_audio = Some(audio);
                self.pending_paste = Some((transcription.text, Instant::now() + Duration::from_millis(800)));
                self.deliver();
            }
        }
    }

    // ---- Long-form file transcription ---------------------------------------------------------

    pub fn longform_picked(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else {
            return;
        };
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("Selected file").to_string();
        self.longform_source = Some(path);
        webui::send(&json!({"type": "longform-file", "name": name}));
        self.set_feedback(&format!("Ready to transcribe {name}."), false, false);
    }

    pub fn longform_save_picked(&mut self, path: Option<PathBuf>, text: String) {
        let Some(path) = path else {
            return;
        };
        let path = if path.extension().is_none() { path.with_extension("txt") } else { path };
        match fs::write(&path, text.as_bytes()) {
            Ok(()) => self.set_feedback(&format!("Saved {}", path.display()), false, false),
            Err(error) => self.set_feedback(&format!("Could not save the transcript: {error}"), true, false),
        }
    }

    fn start_longform(&mut self) {
        if self.closing || self.phase != Phase::Ready {
            return;
        }
        if self.longform_source.is_some() {
            self.start_import();
        } else if let Some(id) = self.session_id {
            self.start_session_transcription(id);
        } else {
            self.set_feedback("Record a session or choose a file first.", true, false);
        }
    }

    fn start_import(&mut self) {
        let Some(source) = self.longform_source.clone() else {
            return;
        };
        if !source.is_file() {
            self.longform_source = None;
            self.publish_file();
            return self.set_feedback("The selected file could not be found.", true, false);
        }
        self.activity = Activity::Import;
        self.begin_processing();
        self.set_feedback("Preparing audio for transcription…", false, false);
        webui::send(&json!({"type": "longform-result", "text": ""}));
        webui::send(&json!({"type": "longform-progress", "done": 0.0, "total": 0.0, "message": "Preparing audio…"}));
        let pending = self.recordings.join("pending");
        let save = pending.join(format!("{}.wav", win::recording_stem()));
        // Create the parent folder now; the worker writes the WAV, which history then keeps.
        let _ = fs::create_dir_all(&pending);
        self.transcribe(TranscriptionJob::Longform(PendingRecording::new(save)));
    }

    fn start_session_transcription(&mut self, id: i64) {
        self.activity = Activity::Session;
        self.begin_processing();
        self.set_feedback("Transcribing the recording…", false, false);
        webui::send(&json!({"type": "longform-result", "text": ""}));
        webui::send(&json!({"type": "longform-progress", "done": 0.0, "total": 0.0, "message": "Preparing audio…"}));
        self.history_task(move |history| {
            let audio = history.recording(id).ok().flatten();
            post_event(Event::StoredAudio { id, audio, session: true });
        });
    }

    fn begin_processing(&mut self) {
        self.mode = Mode::Button;
        self.source = self.settings.clone();
        self.target = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.hotkeys.enable_cancel();
        self.started = Instant::now();
        self.saving_session = false;
        self.set_phase(Phase::Processing);
    }

    fn finish_longform(&mut self, text: String, audio: PendingRecording) {
        if text.is_empty() {
            return self.finish("No speech detected in the selected file.", true, "");
        }
        webui::send(&json!({"type": "longform-result", "text": text}));
        // Always keep the normalized WAV with history so the file can be analyzed or transcribed again.
        self.history_task(move |history| {
            let saved = history.add_longform(&text, audio).is_ok();
            post_event(Event::LongformSaved { saved });
        });
    }

    fn on_longform_saved(&mut self, saved: bool) {
        if saved {
            self.send_history();
            self.finish(
                &format!(
                    "Transcribed on {}. Transcript and audio are saved in History for {RETENTION_DAYS} days.",
                    self.backend
                ),
                false,
                "",
            );
        } else {
            whisper_flow::log::error("Could not save long-form transcript history.");
            self.finish("Transcribed, but the audio and history entry could not be saved.", true, "");
        }
    }

    fn on_progress(&mut self, progress: Progress) {
        if self.phase != Phase::Processing || self.activity == Activity::Dictation || !webui::is_open() {
            return;
        }
        let message = if progress.total_seconds <= 0.0 {
            "Transcribing…".to_string()
        } else {
            format!("Transcribing · {} / {}", format_clock(progress.done_seconds), format_clock(progress.total_seconds))
        };
        webui::send(&json!({
            "type": "longform-progress",
            "done": progress.done_seconds,
            "total": progress.total_seconds,
            "message": message,
        }));
    }

    // ---- Delivery -----------------------------------------------------------------------------

    pub fn deliver(&mut self) {
        self.timer_stop(TIMER_DELIVER);
        let Some((_, deadline)) = self.pending_paste.as_ref() else {
            return;
        };
        let eligible = self.source.auto_paste && self.target.is_some() && win::focus_target() == self.target;
        if eligible && win::modifiers_down() && Instant::now() < *deadline {
            // Wait for the shortcut's modifier keys to come up, or Ctrl+V becomes another shortcut.
            self.timer_start(TIMER_DELIVER, 30);
            return;
        }
        let (text, _) = self.pending_paste.take().expect("pending transcript");
        let copied = win::set_clipboard(self.main, &text);
        let target = self.target.filter(|_| eligible);
        if let Some(target) = target
            && self.source.remote_typing
        {
            let layout = Win32Keyboard(win::layout_of(target.window));
            let caps_lock = win::caps_lock();
            match Keys::plan(&text, &layout, caps_lock) {
                Ok(batches) => {
                    self.typing = Some(Typing { text, copied, typer: Typer::new(batches), target, layout, caps_lock });
                    self.send_state(Some(("Typing transcript", "Keep the text field focused. Press Esc to stop.")));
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

    fn complete_delivery(&mut self, text: &str, copied: bool, inserted: bool, typing_error: Option<&'static str>) {
        self.set_latest(text);
        let audio = self.pending_audio.take();
        if self.source.keep_history {
            let text = text.to_owned();
            self.history_task(move |history| {
                let saved = audio.is_some_and(|audio| history.add_recording(&text, audio).is_ok());
                post_event(Event::Saved { copied, inserted, typing_error, saved });
            });
        } else {
            drop(audio);
            self.delivery_finished(copied, inserted, typing_error, true);
        }
    }

    fn delivery_finished(&mut self, copied: bool, inserted: bool, typing_error: Option<&str>, saved: bool) {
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
        self.activity = Activity::Dictation;
        self.saving_session = false;
        self.set_phase(Phase::Ready);
        self.set_feedback(message, error, false);
        if self.closing {
            return self.stop_after_history();
        }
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

    fn transcribe_again(&mut self, id: i64, session: bool) {
        if self.phase != Phase::Ready {
            return;
        }
        self.activity = if session { Activity::Session } else { Activity::Dictation };
        if session {
            // The Transcribe page follows this recording, not a file picked earlier.
            self.longform_source = None;
            self.session_id = Some(id);
        }
        self.begin_processing();
        if session {
            self.publish_file();
            webui::send(&json!({"type": "longform-result", "text": ""}));
            webui::send(
                &json!({"type": "longform-progress", "done": 0.0, "total": 0.0, "message": "Preparing audio…"}),
            );
        }
        self.history_task(move |history| {
            let session = history.is_session(id).unwrap_or(session);
            let audio = history.recording(id).ok().flatten();
            post_event(Event::StoredAudio { id, audio, session });
        });
    }

    fn on_stored_audio(&mut self, id: i64, audio: Option<PathBuf>, session: bool) {
        self.activity = if session { Activity::Session } else { Activity::Dictation };
        if self.cancel.load(Ordering::SeqCst) {
            let message = if session {
                "Transcription canceled. The recording is still in History."
            } else {
                "Re-transcription canceled."
            };
            return self.finish(message, false, "");
        }
        let Some(audio) = audio else {
            if session {
                self.session_id = None;
            }
            return self.finish(
                &format!("No stored recording for this transcript. Recordings are kept for {RETENTION_DAYS} days."),
                true,
                "",
            );
        };
        if session {
            self.session_id = Some(id);
            self.session_seconds = recordings::read(&audio).map(|info| info.seconds()).unwrap_or(self.session_seconds);
            self.longform_source = None;
            self.publish_file();
            self.send_state(None);
            self.transcribe(TranscriptionJob::Session(id, audio));
        } else {
            if self.session_id == Some(id) {
                self.session_id = None;
                self.publish_file();
            }
            self.transcribe(TranscriptionJob::Again(id, audio));
        }
    }

    fn save_transcribed_again(&mut self, id: i64, text: String) {
        if text.is_empty() {
            return self.finish("No speech detected in the stored recording.", true, "");
        }
        self.history_task(move |history| {
            let updated = history.update(id, &text);
            post_event(Event::Updated { text, result: updated, session: false });
        });
    }

    fn save_session_transcript(&mut self, id: i64, text: String) {
        webui::send(&json!({"type": "longform-result", "text": text}));
        self.history_task(move |history| {
            let updated = history.update(id, &text);
            post_event(Event::Updated { text, result: updated, session: true });
        });
    }

    fn on_transcript_updated(&mut self, text: String, result: rusqlite::Result<bool>, session: bool) {
        let updated = match result {
            Ok(updated) => updated,
            Err(_) => {
                return self.finish("The new transcript could not be saved to history.", true, "");
            }
        };
        self.send_history();
        if session {
            let message = if updated {
                format!(
                    "Transcribed on {}. The transcript and recording are in History for {RETENTION_DAYS} days.",
                    self.backend
                )
            } else {
                format!(
                    "Transcribed on {}. The history entry was deleted meanwhile, so use Copy or Save as text.",
                    self.backend
                )
            };
            return self.finish(&message, false, "");
        }
        self.set_latest(&text);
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
        if self.phase == Phase::Ready && !self.unload() {
            self.restart_idle_timer();
        }
        self.send_usage();
    }

    /// Whisper leaves memory after this long without a dictation. It loads again as the next one starts.
    fn restart_idle_timer(&self) {
        match self.settings.unload_minutes {
            0 => self.timer_stop(TIMER_IDLE),
            minutes => self.timer_start(TIMER_IDLE, minutes * 60 * 1000),
        }
    }

    /// Whether Whisper is loaded and nothing is using it.
    pub fn can_unload(&self) -> bool {
        self.phase == Phase::Ready && self.engine.try_lock().is_ok_and(|mut engine| engine.running())
    }

    /// Unload Whisper because the user asked to, from the window or the tray.
    pub fn unload_now(&mut self) {
        if self.phase == Phase::Ready && self.unload() {
            self.timer_stop(TIMER_IDLE);
            self.set_feedback("Whisper unloaded. It loads again when you next use it.", false, false);
        } else {
            self.set_feedback("Whisper is busy. Try again when it finishes.", true, false);
        }
        self.send_usage();
    }

    /// Save a new idle time. Unlike the other settings, it may change during a dictation.
    fn set_unload_minutes(&mut self, values: &Map<String, Value>) {
        let unload_minutes = self.settings.merged(values).unload_minutes;
        let updated = Settings { unload_minutes, ..self.settings.clone() };
        if settings::save(&self.data, &updated).is_err() {
            return self.set_feedback("The unload time could not be saved.", true, false);
        }
        self.settings = updated;
        if self.phase == Phase::Ready {
            self.restart_idle_timer();
        }
        self.set_feedback("Unload time saved.", false, false);
        self.send_usage();
    }

    /// Stop Whisper's process, freeing the model's memory. False when a transcription is using it.
    fn unload(&mut self) -> bool {
        let Ok(mut engine) = self.engine.try_lock() else { return false };
        engine.unload();
        true
    }

    // ---- State and the window -----------------------------------------------------------------

    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        if phase == Phase::Ready {
            self.timer_stop(TIMER_TICK);
            if self.typing.is_none() {
                self.overlay.hide();
            }
            self.restart_idle_timer();
        } else {
            self.timer_start(TIMER_TICK, 33);
            self.timer_stop(TIMER_IDLE);
        }
        self.deferred.push(Deferred::Tooltip);
        self.send_state(None);
        self.send_usage();
    }

    /// Title, details and status line for the current phase.
    fn texts(&self) -> (String, String, String) {
        let stop = match self.mode {
            Mode::Hold => "Release the shortcut to finish. Press Esc to cancel.",
            Mode::Toggle => "Use the same shortcut to finish. Press Esc to cancel.",
            Mode::Button => "Click stop when you’re done speaking.",
        };
        let (title, details) = match (self.phase, self.activity) {
            (Phase::Recording, Activity::Session) => {
                ("Recording".to_string(), "Stop keeps this recording. Discard throws it away.".to_string())
            }
            (Phase::Processing, Activity::Session | Activity::Import) if self.saving_session => (
                "Saving recording".to_string(),
                "The audio stays on this PC so you can transcribe it now or later.".to_string(),
            ),
            (Phase::Processing, Activity::Session | Activity::Import) => {
                ("Transcribing".to_string(), "Whisper is turning the recording into text on this PC.".to_string())
            }
            (Phase::Ready, _) => (
                "Ready to dictate".to_string(),
                "Put your cursor where you want the text, then use a shortcut below.".to_string(),
            ),
            (Phase::Recording, _) => ("Listening".to_string(), stop.to_string()),
            (Phase::Processing, _) => {
                ("Transcribing".to_string(), "Whisper is turning your recording into text on this PC.".to_string())
            }
        };
        let place = if self.backend.is_empty() { "this PC".to_string() } else { format!("this PC ({})", self.backend) };
        (title, details, format!("{} · {place}", self.settings.model_name()))
    }

    fn activity_name(&self) -> &'static str {
        match self.activity {
            Activity::Dictation => "dictation",
            Activity::Session => "session",
            Activity::Import => "import",
        }
    }

    fn session_label(&self) -> String {
        if self.session_id.is_some() {
            format!("Recording · {}", format_clock(self.session_seconds))
        } else {
            String::new()
        }
    }

    fn publish_file(&self) {
        if !webui::is_open() {
            return;
        }
        let name = self
            .longform_source
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("");
        webui::send(&json!({"type": "longform-file", "name": name}));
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
        webui::send(&json!({
            "type": "state",
            "phase": phase,
            "activity": self.activity_name(),
            "saving": self.saving_session,
            "sessionId": self.session_id,
            "sessionLabel": self.session_label(),
            "title": title,
            "details": details,
            "status": status,
        }));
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
        if webui::is_open() {
            self.history_task(|history| post_event(Event::History(history.transcripts().unwrap_or_default())));
        }
    }

    fn send_usage(&self) {
        if !webui::is_open() {
            return;
        }
        // A busy engine is transcribing, so Whisper is loaded.
        let (whisper, loaded) = match self.engine.try_lock() {
            Ok(engine) => {
                let pid = engine.pid();
                (pid, pid.is_some())
            }
            Err(_) => (None, true),
        };
        let engine = if loaded {
            let memory = whisper
                .and_then(win::process_memory)
                .map_or(String::new(), |bytes| format!(", {}", readable_size(bytes)));
            let unloads = match self.settings.unload_minutes {
                0 => "Stays loaded until you unload it.".to_string(),
                1 => "Unloads after 1 idle minute.".to_string(),
                minutes => format!("Unloads after {minutes} idle minutes."),
            };
            format!("Loaded ({}{memory}). {unloads}", self.settings.model_name())
        } else {
            "Not loaded. Loads when you start dictating.".to_string()
        };
        let memory = win::process_memory(std::process::id()).map_or("Unavailable".into(), readable_size);
        let can_unload = loaded && self.phase == Phase::Ready;
        webui::send(&json!({"type": "usage", "engine": engine, "memory": memory, "canUnload": can_unload}));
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
        let catalog = audio::capture_catalog(&self.settings.microphone);
        webui::send(&json!({
            "type": "init",
            "settings": self.settings,
            "microphones": microphones,
            "sources": {
                "microphones": catalog.microphones,
                "outputs": catalog.outputs,
                "microphone": catalog.microphone,
                "output": catalog.output,
            },
            "models": MODELS.iter().map(|(key, name)| json!([key, name])).collect::<Vec<_>>(),
            "chords": chords,
            "mouse4": MOUSE4,
            "retention": RETENTION_DAYS,
        }));
        self.send_state(None);
        self.publish_file();
        self.send_shortcuts();
        webui::send(&json!({"type": "latest", "text": self.latest}));
        webui::send(
            &json!({"type": "feedback", "message": self.feedback.0, "error": self.feedback.1, "settings": false}),
        );
        self.send_history();
        self.send_usage();
    }

    fn on_page(&mut self, text: String) {
        if self.closing {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let kind = message.get("type").and_then(Value::as_str).unwrap_or_default();
        let id = message.get("id").and_then(Value::as_i64);
        match kind {
            "ready" => self.send_all(),
            "record" => match (self.phase, self.activity) {
                (Phase::Ready, _) => self.start_recording(None),
                (Phase::Recording, Activity::Dictation) => self.stop_recording(),
                _ => {}
            },
            "session-record" => match (self.phase, self.activity) {
                (Phase::Ready, _) => self.start_session(
                    string_list(&message, "microphones"),
                    string_list(&message, "outputs"),
                    message.get("inputAuto").and_then(Value::as_bool).unwrap_or(false),
                    message.get("outputAuto").and_then(Value::as_bool).unwrap_or(false),
                ),
                (Phase::Recording, Activity::Session) => self.stop_recording(),
                _ => {}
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
                    self.history_task(move |history| {
                        let error = history.delete(id).err().map(|_| "Couldn’t delete the selected transcript.");
                        let latest = history.latest().ok().flatten().unwrap_or_default();
                        post_event(Event::HistoryChanged { latest, error });
                    });
                }
            }
            "clear" => self.history_task(|history| {
                let error = history.clear().err().map(|_| "Couldn’t clear local history.");
                post_event(Event::HistoryChanged { latest: String::new(), error });
            }),
            "again" => {
                if let Some(id) = id {
                    let session = message.get("session").and_then(Value::as_bool).unwrap_or(false);
                    self.transcribe_again(id, session);
                }
            }
            "longform-pick" => {
                if self.phase == Phase::Ready {
                    self.deferred.push(Deferred::PickLongform);
                }
            }
            "longform-start" => self.start_longform(),
            "longform-save" => {
                let text = message.get("text").and_then(Value::as_str).unwrap_or_default();
                if !text.is_empty() {
                    self.deferred.push(Deferred::SaveLongform(text.to_string()));
                }
            }
            "usage" => self.send_usage(),
            "unload" => self.unload_now(),
            "unload-minutes" => {
                if let Some(values) = message.as_object() {
                    self.set_unload_minutes(values);
                }
            }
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
            Event::Transcribed(job, result) => self.on_transcribed(job, result),
            Event::Progress(progress) => self.on_progress(progress),
            Event::StoredAudio { id, audio, session } => self.on_stored_audio(id, audio, session),
            Event::Saved { copied, inserted, typing_error, saved } => {
                if saved {
                    self.send_history();
                } else {
                    whisper_flow::log::error("Could not save transcript history.");
                }
                self.delivery_finished(copied, inserted, typing_error, saved);
            }
            Event::LongformSaved { saved } => self.on_longform_saved(saved),
            Event::SessionKept { id, seconds, file } => self.on_session_kept(id, seconds, file),
            Event::LiveText(text) => {
                self.live_text = text.clone();
                webui::send(&json!({"type": "live-text", "text": text}));
                let level = self.capture.as_ref().map(Capture::level).unwrap_or(0.0);
                self.show_live_overlay(level);
                self.deferred.push(Deferred::Tooltip);
            }
            Event::Updated { text, result, session } => self.on_transcript_updated(text, result, session),
            Event::History(rows) => webui::send(&json!({"type": "history", "rows": rows})),
            Event::Latest(text) => self.set_latest(&text),
            Event::HistoryChanged { latest, error } => {
                if let Some(error) = error {
                    self.set_feedback(error, true, false);
                }
                self.set_latest(&latest);
                self.send_history();
            }
            Event::Usage => self.send_usage(),
            Event::Quit => self.deferred.push(Deferred::Quit),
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

    pub fn request_quit(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        if self.busy() {
            self.cancel();
        } else {
            self.stop_after_history();
        }
    }

    fn stop_after_history(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let engine = self.engine.clone();
        self.history_task(move |_| {
            engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner).stop();
            post_event(Event::Quit);
        });
    }

    pub fn shutdown(&mut self) {
        for timer in [TIMER_TICK, TIMER_DELIVER, TIMER_TYPE, TIMER_NOTICE, TIMER_IDLE] {
            self.timer_stop(timer);
        }
        self.overlay.hide();
        self.hotkeys.close();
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
    if cancel.load(Ordering::SeqCst) {
        return Err(engine::Error::Canceled);
    }
    engine.start(&launch)?;
    post_event(Event::Usage);
    engine.transcribe(body, &launch, timeout, cancel)
}

/// Transcribe a WAV that history already keeps, with long-form paragraphs and progress.
fn transcribe_session(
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
    let body = engine::longform_wav_request(settings, audio).map_err(unreadable)?;
    let seconds = wav.frames / u64::from(wav.sample_rate.max(1));
    let timeout = Duration::from_secs(600 + 3 * seconds);
    let mut engine = engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cancel.load(Ordering::SeqCst) {
        return Err(engine::Error::Canceled);
    }
    engine.start(&launch)?;
    post_event(Event::Usage);
    engine.transcribe_with_progress(body, &launch, timeout, cancel, |progress| {
        post_event(Event::Progress(progress));
    })
}

/// Normalize imported media into `save_wav`, then transcribe it with progress updates.
fn transcribe_longform(
    setup: &Setup,
    settings: &Settings,
    source: &std::path::Path,
    save_wav: &std::path::Path,
    engine: &Mutex<Engine>,
    cancel: &AtomicBool,
) -> Result<Transcription, engine::Error> {
    let python = engine::prepare(setup, &ProcessRunner, cancel)?;
    let launch = engine::worker_command(&python, &setup.repo, settings);
    let unreadable =
        |error: std::io::Error| engine::Error::Failed(format!("The media file could not be read: {error}"));
    let body = engine::longform_request(settings, source, save_wav).map_err(unreadable)?;
    // Duration is unknown until the worker finishes normalizing; budget from file size as a stand-in.
    let estimate = fs::metadata(source).map(|meta| (meta.len() / 16_000).max(1)).unwrap_or(3_600).min(12 * 3_600);
    let timeout = Duration::from_secs(600 + 3 * estimate);
    let mut engine = engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cancel.load(Ordering::SeqCst) {
        return Err(engine::Error::Canceled);
    }
    engine.start(&launch)?;
    post_event(Event::Usage);
    engine.transcribe_with_progress(body, &launch, timeout, cancel, |progress| {
        post_event(Event::Progress(progress));
    })
}

fn string_list(message: &Value, key: &str) -> Vec<String> {
    message
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The end of a live transcript, collapsed to one line for the tray indicator.
fn transcript_tail(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = flat.chars().count();
    if count <= max_chars {
        return flat;
    }
    let mut tail: String = flat.chars().skip(count - max_chars).collect();
    if let Some(space) = tail.find(' ') {
        tail.replace_range(..space, "");
    }
    format!("…{}", tail.trim_start())
}

fn format_clock(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 { format!("{hours}:{minutes:02}:{secs:02}") } else { format!("{minutes:02}:{secs:02}") }
}

fn paste(target: Target) -> bool {
    if win::focus_target() != Some(target) || win::modifiers_down() {
        return false;
    }
    let layout = Win32Keyboard(win::layout_of(target.window));
    send_batch(&mut Window(target, layout, win::caps_lock()), &Keys::paste(&layout))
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
