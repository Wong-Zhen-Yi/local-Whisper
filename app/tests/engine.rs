use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use whisper_flow::engine::{
    Command, Engine, Error, Frame, Output, Progress, RunError, Runner, Setup, frame, longform_request,
    longform_wav_request, parse_frame, parse_reply, prepare, request, worker_command,
};
use whisper_flow::settings::Settings;

/// Records each command and answers from a script.
struct Script {
    replies: RefCell<Vec<Result<Output, RunError>>>,
    calls: RefCell<Vec<Command>>,
}

impl Script {
    fn new(replies: Vec<Result<Output, RunError>>) -> Script {
        Script { replies: RefCell::new(replies), calls: RefCell::new(Vec::new()) }
    }
}

impl Runner for Script {
    fn run(
        &self,
        command: &Command,
        _stdin: Option<&Path>,
        _timeout: Duration,
        _cancel: &AtomicBool,
    ) -> Result<Output, RunError> {
        self.calls.borrow_mut().push(command.clone());
        self.replies.borrow_mut().remove(0)
    }
}

fn ok() -> Result<Output, RunError> {
    Ok(Output { code: 0, stdout: Vec::new(), stderr: Vec::new() })
}

/// A repository whose Python environment is ready.
fn repo() -> (tempfile::TempDir, Setup) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join(".venv/Scripts")).unwrap();
    fs::write(repo.join(".venv/Scripts/python.exe"), b"").unwrap();
    fs::write(repo.join("uv.lock"), b"lock v1").unwrap();
    fs::write(repo.join(".venv/.local-dictation-ready"), b"lock v1").unwrap();
    let setup = Setup { repo, uv: Some(PathBuf::from("uv.exe")), nvidia: false };
    (dir, setup)
}

#[test]
fn header_carries_only_the_settings_whisper_uses() {
    let settings = Settings { vocabulary: "Yeti Orb".into(), microphone: "secret mic".into(), ..Settings::default() };
    let wav = tempfile::NamedTempFile::new().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&request(&settings, wav.path()).unwrap()).unwrap();
    assert_eq!(value["version"], 1);
    let mut keys: Vec<_> = value["settings"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["auto_gain", "clean_fillers", "device", "model", "noise_reduction", "spoken_breaks", "vocabulary"]
    );
    assert_eq!(value["settings"]["vocabulary"], "Yeti Orb");
}

#[test]
fn request_names_the_wav_by_absolute_path_and_frames_carry_their_length() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("take.wav");
    fs::write(&wav, b"RIFF....WAVEdata").unwrap();
    let body = request(&Settings::default(), &wav).unwrap();
    assert_eq!(body.last(), Some(&b'\n'), "one header line and nothing else");
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let named = PathBuf::from(value["audio"].as_str().unwrap());
    assert!(named.is_absolute() && !named.to_string_lossy().starts_with(r"\\?\"), "{named:?}");
    assert_eq!(fs::read(&named).unwrap(), b"RIFF....WAVEdata");
    assert_eq!(value["settings"]["model"], Settings::default().model);
    assert!(request(&Settings::default(), &dir.path().join("missing.wav")).is_err());

    assert_eq!(frame(b"abc"), [3, 0, 0, 0, 0, 0, 0, 0, b'a', b'b', b'c']);
}

#[test]
fn replies_give_the_text_and_backend_or_the_worker_error() {
    let reply = parse_reply(br#"{"text": "Hello there.", "backend": "NVIDIA GPU", "host": "pc"}"#).unwrap();
    assert_eq!((reply.text.as_str(), reply.backend.as_str()), ("Hello there.", "NVIDIA GPU"));
    assert_eq!(parse_reply(br#"{"text": "x"}"#).unwrap().backend, "Unknown");
    assert_eq!(parse_reply(br#"{"error": "CUDA out of memory"}"#), Err(Error::Failed("CUDA out of memory".into())));
    assert!(matches!(parse_reply(b"{garbled"), Err(Error::Failed(_))));
}

#[test]
fn frames_carry_progress_before_the_final_reply() {
    assert_eq!(
        parse_frame(br#"{"progress": {"done_seconds": 12.5, "total_seconds": 60.0}}"#).unwrap(),
        Frame::Progress(Progress { done_seconds: 12.5, total_seconds: 60.0 })
    );
    let done = parse_frame(br#"{"text": "Hello", "backend": "CPU"}"#).unwrap();
    assert!(matches!(done, Frame::Done(reply) if reply.text == "Hello" && reply.backend == "CPU"));
    assert!(matches!(
        parse_reply(br#"{"progress": {"done_seconds": 1.0, "total_seconds": 2.0}}"#),
        Err(Error::Failed(_))
    ));
}

#[test]
fn longform_request_names_source_and_destination_wav() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("talk.mp3");
    fs::write(&source, b"not really mp3").unwrap();
    let save = dir.path().join("pending").join("keep.wav");
    let body = longform_request(&Settings::default(), &source, &save).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["mode"], "longform");
    assert!(PathBuf::from(value["audio"].as_str().unwrap()).ends_with("talk.mp3"));
    assert!(PathBuf::from(value["save_wav"].as_str().unwrap()).ends_with("keep.wav"));
    assert!(save.parent().unwrap().is_dir());
}

#[test]
fn longform_wav_request_marks_a_stored_recording_without_copying_it() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("meeting.wav");
    fs::write(&wav, b"RIFF").unwrap();
    let body = longform_wav_request(&Settings::default(), &wav).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["mode"], "longform");
    assert!(value.get("save_wav").is_none());
    assert!(PathBuf::from(value["audio"].as_str().unwrap()).ends_with("meeting.wav"));
}

#[test]
fn worker_runs_the_stdio_mode_with_the_chosen_model_from_the_repository() {
    let (_dir, setup) = repo();
    let settings = Settings { model: "base".into(), device: "cpu".into(), ..Settings::default() };
    let command = worker_command(&setup.repo.join(".venv/Scripts/python.exe"), &setup.repo, &settings);
    assert_eq!(command.args, ["-m", "local_dictation.worker", "--stdio", "base", "cpu"]);
    assert_eq!(command.cwd.as_deref(), Some(setup.repo.as_path()));
}

#[test]
fn a_ready_environment_needs_no_setup() {
    let (_dir, setup) = repo();
    let script = Script::new(vec![]);
    assert_eq!(prepare(&setup, &script, &AtomicBool::new(false)).unwrap(), setup.repo.join(".venv/Scripts/python.exe"));
    assert!(script.calls.borrow().is_empty());
}

#[test]
fn a_stale_environment_is_synced_and_marked_ready() {
    let (_dir, setup) = repo();
    fs::write(setup.repo.join("uv.lock"), b"lock v2").unwrap();
    let setup = Setup { nvidia: true, ..setup };
    let script = Script::new(vec![ok()]);
    prepare(&setup, &script, &AtomicBool::new(false)).unwrap();
    assert_eq!(script.calls.borrow()[0].to_string(), "uv.exe sync --locked --extra nvidia");
    assert_eq!(fs::read(setup.repo.join(".venv/.local-dictation-ready")).unwrap(), b"lock v2");
}

#[test]
fn missing_uv_with_no_environment_explains_the_setup() {
    let (_dir, setup) = repo();
    fs::remove_file(setup.repo.join(".venv/.local-dictation-ready")).unwrap();
    let setup = Setup { uv: None, ..setup };
    let Err(Error::Failed(message)) = prepare(&setup, &Script::new(vec![]), &AtomicBool::new(false)) else {
        panic!("expected a failure")
    };
    assert!(message.contains("uv"), "{message}");
}

/// The repository's own Python, which runs a stand-in worker speaking the same framed protocol.
fn python() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.venv/Scripts/python.exe");
    path.is_file().then_some(path)
}

/// Replies with the request's length, sleeps on "slow", exits on "die", and emits progress on "progress".
const STAND_IN: &str = r#"
import json, struct, sys, time
read, write = sys.stdin.buffer, sys.stdout.buffer
while True:
    head = read.read(8)
    if len(head) < 8:
        sys.exit(0)
    body = read.read(struct.unpack("<Q", head)[0])
    if body == b"die":
        sys.exit(3)
    if body == b"slow":
        time.sleep(30)
    if body == b"progress":
        for done in (0.0, 5.0, 10.0):
            reply = json.dumps({"progress": {"done_seconds": done, "total_seconds": 10.0}}).encode()
            write.write(struct.pack("<Q", len(reply)) + reply)
            write.flush()
    reply = json.dumps({"text": str(len(body)), "backend": "Stand-in"}).encode()
    write.write(struct.pack("<Q", len(reply)) + reply)
    write.flush()
"#;

#[test]
fn engine_keeps_one_process_for_many_requests_and_recovers_when_it_dies() {
    let Some(python) = python() else {
        return eprintln!("skipped: no repository Python");
    };
    let launch = Command::new(&python, &["-c", STAND_IN]);
    let mut engine = Engine::new(None);
    let never = AtomicBool::new(false);
    engine.start(&launch).unwrap();
    assert!(engine.running());
    let first = engine.transcribe(b"hello".to_vec(), &launch, Duration::from_secs(20), &never).unwrap();
    assert_eq!((first.text.as_str(), first.backend.as_str()), ("5", "Stand-in"));
    assert_eq!(engine.transcribe(vec![7; 300_000], &launch, Duration::from_secs(20), &never).unwrap().text, "300000");

    let died = engine.transcribe(b"die".to_vec(), &launch, Duration::from_secs(20), &never);
    assert!(matches!(died, Err(Error::Failed(_))), "{died:?}");
    assert!(!engine.running());
    // The next request starts a fresh process.
    assert_eq!(engine.transcribe(b"again".to_vec(), &launch, Duration::from_secs(20), &never).unwrap().text, "5");

    engine.stop();
    assert!(!engine.running());
}

#[test]
fn engine_forwards_progress_frames_before_the_final_reply() {
    let Some(python) = python() else {
        return eprintln!("skipped: no repository Python");
    };
    let launch = Command::new(&python, &["-c", STAND_IN]);
    let mut engine = Engine::new(None);
    let never = AtomicBool::new(false);
    let mut seen = Vec::new();
    let reply = engine
        .transcribe_with_progress(b"progress".to_vec(), &launch, Duration::from_secs(20), &never, |progress| {
            seen.push(progress);
        })
        .unwrap();
    assert_eq!(reply.text, "8");
    assert_eq!(
        seen,
        [
            Progress { done_seconds: 0.0, total_seconds: 10.0 },
            Progress { done_seconds: 5.0, total_seconds: 10.0 },
            Progress { done_seconds: 10.0, total_seconds: 10.0 },
        ]
    );
}

#[test]
fn engine_stops_its_process_on_cancel_and_timeout() {
    let Some(python) = python() else {
        return eprintln!("skipped: no repository Python");
    };
    let launch = Command::new(&python, &["-c", STAND_IN]);
    let mut engine = Engine::new(None);
    let started = Instant::now();
    let timed_out = engine.transcribe(b"slow".to_vec(), &launch, Duration::from_millis(500), &AtomicBool::new(false));
    assert!(matches!(timed_out, Err(Error::Failed(_))), "{timed_out:?}");
    assert!(!engine.running());
    let canceled = engine.transcribe(b"slow".to_vec(), &launch, Duration::from_secs(20), &AtomicBool::new(true));
    assert_eq!(canceled, Err(Error::Canceled));
    assert!(!engine.running());
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn process_runner_feeds_stdin_captures_output_and_stops_slow_programs() {
    use whisper_flow::engine::ProcessRunner;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.txt");
    fs::write(&input, "fed through stdin\r\n").unwrap();
    let cmd = PathBuf::from(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
    let output = ProcessRunner
        .run(
            &Command::new(&cmd, &["/c", "findstr", "fed"]),
            Some(&input),
            Duration::from_secs(10),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(output.code, 0);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "fed through stdin");

    let slow = Command::new(&cmd, &["/c", "ping", "-n", "6", "127.0.0.1"]);
    let started = Instant::now();
    assert_eq!(
        ProcessRunner.run(&slow, None, Duration::from_millis(300), &AtomicBool::new(false)),
        Err(RunError::TimedOut)
    );
    assert_eq!(
        ProcessRunner.run(&slow, None, Duration::from_secs(30), &AtomicBool::new(true)),
        Err(RunError::Canceled)
    );
    assert!(started.elapsed() < Duration::from_secs(4));
}
