//! Transcription on this PC. Whisper runs in a Python process (`local_dictation/worker.py --stdio`) that
//! starts when a recording starts, so the model loads while the user is still speaking, and that the app
//! stops after the idle time the user chose, so the model's memory is only held around dictations.
//!
//! Protocol: each request is a frame on the worker's stdin (an 8-byte little-endian length, then one JSON
//! header line naming the 16-bit mono WAV file in `audio`; Whisper streams the file from disk, so a long
//! dictation never sits in memory). Long-form requests also set `"mode": "longform"` and `"save_wav"` so
//! the worker normalizes imported media into a WAV kept for history. Each reply is a frame on its stdout
//! holding either progress (`{"progress": {"done_seconds": N, "total_seconds": T}}`), a final
//! `{"text": ..., "backend": ...}`, or `{"error": ...}`. Closing stdin ends the worker.

use std::env;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::settings::Settings;

const READY_MARKER: &str = ".venv/.local-dictation-ready";
const PYTHON: &str = ".venv/Scripts/python.exe";
const MAX_REPLY: u64 = 64 << 20;
/// Start the Whisper log afresh past this size.
const MAX_LOG: u64 = 1 << 20;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

impl Command {
    pub fn new(program: &Path, args: &[&str]) -> Command {
        Command { program: program.to_path_buf(), args: args.iter().map(|arg| arg.to_string()).collect(), cwd: None }
    }

    fn process(&self) -> std::process::Command {
        let mut process = std::process::Command::new(&self.program);
        process.args(&self.args);
        if let Some(cwd) = &self.cwd {
            process.current_dir(cwd);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            process.creation_flags(CREATE_NO_WINDOW);
        }
        process
    }
}

impl fmt::Display for Command {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}", self.program.display())?;
        for arg in &self.args {
            write!(formatter, " {arg}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    /// The last non-empty stderr line, which is where a failing program puts the reason.
    fn reason(&self) -> Option<String> {
        String::from_utf8_lossy(&self.stderr).lines().map(str::trim).rfind(|line| !line.is_empty()).map(str::to_string)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunError {
    Canceled,
    TimedOut,
    Failed(String),
}

/// Runs a program to completion, feeding it `stdin`, and stops it when `cancel` is set or time runs out.
pub trait Runner {
    fn run(
        &self,
        command: &Command,
        stdin: Option<&Path>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Output, RunError>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    Canceled,
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Canceled => formatter.write_str("canceled"),
            Error::Failed(reason) => formatter.write_str(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transcription {
    pub text: String,
    /// What Whisper ran on, for the status line: "CPU" or "NVIDIA GPU".
    pub backend: String,
}

/// Where the Python environment lives and how to install it.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    /// The repository holding `local_dictation` and its `uv.lock`.
    pub repo: PathBuf,
    pub uv: Option<PathBuf>,
    /// Install the NVIDIA libraries too.
    pub nvidia: bool,
}

impl Setup {
    pub fn discover(repo: &Path) -> Setup {
        Setup { repo: repo.to_path_buf(), uv: which("uv.exe"), nvidia: which("nvidia-smi.exe").is_some() }
    }

    /// The interpreter, when the environment matches `uv.lock` and needs no setup.
    pub fn ready(&self) -> Option<PathBuf> {
        let python = self.repo.join(PYTHON);
        let lock = fs::read(self.repo.join("uv.lock")).ok()?;
        (python.is_file() && fs::read(self.repo.join(READY_MARKER)).is_ok_and(|ready| ready == lock)).then_some(python)
    }
}

/// Find an executable on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).map(|directory| directory.join(name)).find(|path| path.is_file())
}

fn header(settings: &Settings, path: &str) -> Value {
    json!({
        "version": 1,
        "audio": path,
        "settings": {
            "model": settings.model,
            "device": settings.device,
            "vocabulary": settings.vocabulary,
            "clean_fillers": settings.clean_fillers,
            "spoken_breaks": settings.spoken_breaks,
            "noise_reduction": settings.noise_reduction,
            "auto_gain": settings.auto_gain,
        }
    })
}

fn portable_path(path: &Path) -> io::Result<String> {
    display_path(&fs::canonicalize(path)?)
}

/// Absolute path suitable for the worker. Creates parent folders when the file does not exist yet.
fn portable_path_for_output(path: &Path) -> io::Result<String> {
    if let Ok(path) = fs::canonicalize(path) {
        return display_path(&path);
    }
    let absolute = if path.is_absolute() { path.to_path_buf() } else { env::current_dir()?.join(path) };
    let parent = absolute.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unreadable path"))?;
    fs::create_dir_all(parent)?;
    let name = absolute.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unreadable path"))?;
    display_path(&fs::canonicalize(parent)?.join(name))
}

fn display_path(path: &Path) -> io::Result<String> {
    let path = path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unreadable path"))?;
    // Python opens the plain path, without the `\\?\` prefix canonicalize adds on Windows.
    Ok(path.strip_prefix(r"\\?\").unwrap_or(path).to_string())
}

/// A request body naming the WAV file in its JSON header line.
pub fn request(settings: &Settings, wav: &Path) -> io::Result<Vec<u8>> {
    let mut body = serde_json::to_vec(&header(settings, &portable_path(wav)?))?;
    body.push(b'\n');
    Ok(body)
}

/// A long-form request: import `source` media, write a keepable WAV to `save_wav`, then transcribe it.
pub fn longform_request(settings: &Settings, source: &Path, save_wav: &Path) -> io::Result<Vec<u8>> {
    let mut value = header(settings, &portable_path(source)?);
    value["mode"] = json!("longform");
    value["save_wav"] = json!(portable_path_for_output(save_wav)?);
    let mut body = serde_json::to_vec(&value)?;
    body.push(b'\n');
    Ok(body)
}

/// Transcribe a WAV that is already stored, with long-form paragraphs and progress, without copying it.
pub fn longform_wav_request(settings: &Settings, wav: &Path) -> io::Result<Vec<u8>> {
    let mut value = header(settings, &portable_path(wav)?);
    value["mode"] = json!("longform");
    let mut body = serde_json::to_vec(&value)?;
    body.push(b'\n');
    Ok(body)
}

/// `data` behind its 8-byte little-endian length.
pub fn frame(data: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(8 + data.len());
    framed.extend_from_slice(&(data.len() as u64).to_le_bytes());
    framed.extend_from_slice(data);
    framed
}

#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub done_seconds: f64,
    pub total_seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Progress(Progress),
    Done(Transcription),
}

pub fn parse_reply(reply: &[u8]) -> Result<Transcription, Error> {
    match parse_frame(reply)? {
        Frame::Done(transcription) => Ok(transcription),
        Frame::Progress(_) => Err(Error::Failed("Whisper sent progress instead of a final reply.".into())),
    }
}

pub fn parse_frame(reply: &[u8]) -> Result<Frame, Error> {
    let unreadable = || Error::Failed("Whisper sent an unreadable reply.".into());
    let reply: Value = serde_json::from_slice(reply).map_err(|_| unreadable())?;
    if let Some(error) = reply.get("error").and_then(Value::as_str) {
        return Err(Error::Failed(error.to_string()));
    }
    if let Some(progress) = reply.get("progress") {
        let done_seconds = progress.get("done_seconds").and_then(Value::as_f64).ok_or_else(unreadable)?;
        let total_seconds = progress.get("total_seconds").and_then(Value::as_f64).ok_or_else(unreadable)?;
        return Ok(Frame::Progress(Progress { done_seconds, total_seconds }));
    }
    let text = reply.get("text").and_then(Value::as_str).ok_or_else(unreadable)?;
    let backend = reply.get("backend").and_then(Value::as_str).unwrap_or("Unknown");
    Ok(Frame::Done(Transcription { text: text.to_string(), backend: backend.to_string() }))
}

/// The worker in its persistent mode, loading `settings`' model as it starts.
pub fn worker_command(python: &Path, repo: &Path, settings: &Settings) -> Command {
    let mut command =
        Command::new(python, &["-m", "local_dictation.worker", "--stdio", &settings.model, &settings.device]);
    command.cwd = Some(repo.to_path_buf());
    command
}

/// The Python interpreter, installing or updating its environment first when `uv.lock` changed since
/// the last install.
pub fn prepare(setup: &Setup, runner: &dyn Runner, cancel: &AtomicBool) -> Result<PathBuf, Error> {
    if let Some(python) = setup.ready() {
        return Ok(python);
    }
    let lock = fs::read(setup.repo.join("uv.lock")).map_err(|_| {
        Error::Failed(format!("Transcription needs the Whisper flow repository at {}.", setup.repo.display()))
    })?;
    let Some(uv) = &setup.uv else {
        return Err(Error::Failed("Transcription needs setup. Install uv, then run Start Local Dictation.cmd.".into()));
    };
    let mut args = vec!["sync", "--locked"];
    if setup.nvidia {
        args.extend(["--extra", "nvidia"]);
    }
    let mut command = Command::new(uv, &args);
    command.cwd = Some(setup.repo.clone());
    match runner.run(&command, None, Duration::from_secs(30 * 60), cancel) {
        Ok(output) if output.code == 0 => {}
        Ok(output) => {
            return Err(Error::Failed(format!(
                "Setting up transcription failed: {}",
                output.reason().unwrap_or_default()
            )));
        }
        Err(RunError::Canceled) => return Err(Error::Canceled),
        Err(error) => {
            return Err(Error::Failed(format!("Setting up transcription failed: {error:?}")));
        }
    }
    let _ = fs::write(setup.repo.join(READY_MARKER), &lock);
    Ok(setup.repo.join(PYTHON))
}

/// The persistent worker process, when one is running.
pub struct Engine {
    log: Option<PathBuf>,
    /// Where the current worker's output starts in the log.
    log_start: u64,
    worker: Option<Worker>,
}

struct Worker {
    child: Child,
    /// Requests for the writer thread; dropping it closes the worker's stdin.
    requests: Sender<Vec<u8>>,
    replies: Receiver<io::Result<Vec<u8>>>,
    /// Declared last so the process tree is killed after the pipes are released.
    tree: ProcessTree,
}

impl Engine {
    /// `log` receives the worker's stderr.
    pub fn new(log: Option<PathBuf>) -> Engine {
        Engine { log, log_start: 0, worker: None }
    }

    pub fn running(&mut self) -> bool {
        if let Some(worker) = &mut self.worker
            && !matches!(worker.child.try_wait(), Ok(None))
        {
            self.worker = None;
        }
        self.worker.is_some()
    }

    /// The worker's process id, while it runs.
    pub fn pid(&self) -> Option<u32> {
        self.worker.as_ref().map(|worker| worker.child.id())
    }

    /// Start the worker unless it is already running.
    pub fn start(&mut self, launch: &Command) -> Result<(), Error> {
        if self.running() {
            return Ok(());
        }
        let mut process = launch.process();
        process.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(self.stderr());
        let mut child = process.spawn().map_err(|error| Error::Failed(format!("Whisper could not start: {error}")))?;
        // Killing the job ends the worker and anything it started, such as a stuck download.
        let tree = ProcessTree::new(&child);
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            tree.kill();
            return Err(Error::Failed("Whisper could not start.".into()));
        };
        let (requests, pending) = mpsc::channel::<Vec<u8>>();
        // A separate writer, so a worker that stops reading can still be canceled.
        thread::spawn(move || {
            for request in pending {
                if stdin.write_all(&request).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        let (sender, replies) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let reply = read_frame(&mut stdout);
                let failed = reply.is_err();
                if sender.send(reply).is_err() || failed {
                    return;
                }
            }
        });
        self.worker = Some(Worker { child, requests, replies, tree });
        Ok(())
    }

    /// Transcribe one request body, starting the worker with `launch` if it is not running. Canceling
    /// or running out of time stops the worker, so the next request starts a fresh one. Intermediate
    /// progress frames call `on_progress` and are otherwise ignored.
    pub fn transcribe(
        &mut self,
        body: Vec<u8>,
        launch: &Command,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Transcription, Error> {
        self.transcribe_with_progress(body, launch, timeout, cancel, |_| {})
    }

    pub fn transcribe_with_progress(
        &mut self,
        body: Vec<u8>,
        launch: &Command,
        timeout: Duration,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<Transcription, Error> {
        // Canceled or quitting before the request: don't start a worker only to kill it.
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Canceled);
        }
        self.start(launch)?;
        let worker = self.worker.as_mut().expect("started above");
        if worker.requests.send(frame(&body)).is_err() {
            self.stop();
            return Err(self.stopped());
        }
        drop(body);
        let deadline = Instant::now() + timeout;
        loop {
            let worker = self.worker.as_mut().expect("running until stopped");
            match worker.replies.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(reply)) => match parse_frame(&reply)? {
                    Frame::Done(transcription) => return Ok(transcription),
                    Frame::Progress(progress) => on_progress(progress),
                },
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                    self.stop();
                    return Err(self.stopped());
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.load(Ordering::SeqCst) {
                self.stop();
                return Err(Error::Canceled);
            }
            if Instant::now() > deadline {
                self.stop();
                return Err(Error::Failed("Whisper took too long to respond.".into()));
            }
        }
    }

    /// Stop the worker and free the model's memory.
    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
    }

    /// Release the worker on a background thread when called from the UI.
    pub fn unload(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.terminate();
            thread::spawn(move || worker.child.wait());
        }
    }

    fn stopped(&self) -> Error {
        // Only this worker's output: the log also holds earlier runs.
        let start = usize::try_from(self.log_start).unwrap_or(usize::MAX);
        let reason = self.log.as_deref().and_then(|log| fs::read(log).ok()).and_then(|bytes| {
            String::from_utf8_lossy(bytes.get(start..).unwrap_or_default())
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .map(str::to_string)
        });
        Error::Failed(match reason {
            Some(line) => format!("Whisper stopped unexpectedly: {line}"),
            None => "Whisper stopped unexpectedly.".into(),
        })
    }

    fn stderr(&mut self) -> Stdio {
        self.log_start = 0;
        let Some(log) = &self.log else {
            return Stdio::null();
        };
        if fs::metadata(log).is_ok_and(|meta| meta.len() > MAX_LOG) {
            let _ = fs::remove_file(log);
        }
        self.log_start = fs::metadata(log).map_or(0, |meta| meta.len());
        match OpenOptions::new().create(true).append(true).open(log) {
            Ok(file) => Stdio::from(file),
            Err(_) => Stdio::null(),
        }
    }
}

impl Worker {
    fn terminate(&mut self) {
        self.tree.kill();
        let _ = self.child.kill();
    }

    fn stop(mut self) {
        self.terminate();
        let _ = self.child.wait();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_frame(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 8];
    stream.read_exact(&mut length)?;
    let length = u64::from_le_bytes(length);
    if length > MAX_REPLY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "reply too large"));
    }
    let mut reply = vec![0; length as usize];
    stream.read_exact(&mut reply)?;
    Ok(reply)
}

/// Runs real processes without a console window, draining their pipes so a full pipe never stalls them.
pub struct ProcessRunner;

impl Runner for ProcessRunner {
    fn run(
        &self,
        command: &Command,
        stdin: Option<&Path>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Output, RunError> {
        let mut process = command.process();
        process.stdout(Stdio::piped()).stderr(Stdio::piped());
        match stdin {
            Some(path) => process.stdin(File::open(path).map_err(|error| RunError::Failed(error.to_string()))?),
            None => process.stdin(Stdio::null()),
        };
        let mut child = process
            .spawn()
            .map_err(|error| RunError::Failed(format!("{} could not start: {error}", command.program.display())))?;
        // Stopping must stop the whole tree: a child left behind keeps the pipes open.
        let tree = ProcessTree::new(&child);
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let stdout = drain(child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
        let stderr = drain(child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => break Err(RunError::Failed(error.to_string())),
            }
            let stop = if cancel.load(Ordering::SeqCst) {
                Some(RunError::Canceled)
            } else if Instant::now() > deadline {
                Some(RunError::TimedOut)
            } else {
                None
            };
            if let Some(reason) = stop {
                tree.kill();
                let _ = child.kill();
                let _ = child.wait();
                break Err(reason);
            }
            thread::sleep(Duration::from_millis(50));
        };
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        let status = status?;
        Ok(Output { code: status.code().unwrap_or(-1), stdout, stderr })
    }
}

/// A Windows job holding a child process and everything it starts.
struct ProcessTree {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a job handle may be used and closed from any thread.
#[cfg(windows)]
unsafe impl Send for ProcessTree {}

#[cfg(windows)]
impl ProcessTree {
    fn new(child: &std::process::Child) -> ProcessTree {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: plain Win32 calls on a handle this function owns; a null job makes later calls no-ops.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !job.is_null() {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                AssignProcessToJobObject(job, child.as_raw_handle());
            }
            ProcessTree { job }
        }
    }

    fn kill(&self) {
        if !self.job.is_null() {
            // SAFETY: the job handle is owned by this value and still open.
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1) };
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        if !self.job.is_null() {
            // SAFETY: closing the handle this value owns; KILL_ON_JOB_CLOSE ends any leftovers.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
        }
    }
}

#[cfg(not(windows))]
impl ProcessTree {
    fn new(_child: &std::process::Child) -> ProcessTree {
        ProcessTree {}
    }
    fn kill(&self) {}
}
