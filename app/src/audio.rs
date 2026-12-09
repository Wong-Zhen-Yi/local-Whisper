//! Microphone and computer-audio capture with WASAPI (through cpal). Samples are mixed to mono
//! 16-bit and streamed to a WAV file, so a long recording never sits in memory.
//!
//! Dictation uses one microphone. A Transcribe session can record any combination of microphones
//! and computer outputs at once. An output device opened for input is a WASAPI loopback of what
//! that device is playing. The sources are averaged into one WAV when the recording stops.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, SupportedStreamConfig};

use whisper_flow::recordings::{PendingRecording, WavWriter};

/// A finished capture: the WAV file and its length.
/// What the Transcribe page asked to record, plus the hooks for live text.
pub struct SessionJob {
    pub checked_microphones: Vec<String>,
    pub checked_outputs: Vec<String>,
    pub input_auto: bool,
    pub output_auto: bool,
    pub directory: PathBuf,
    pub stem: String,
    pub transcribe: Box<dyn Fn(&std::path::Path) -> String + Send>,
    pub publish: Box<dyn Fn(&str) + Send>,
}

struct SessionRun {
    job: SessionJob,
    plan: Vec<PlannedSource>,
    stop: Arc<AtomicBool>,
    levels: Vec<Arc<AtomicU32>>,
}

pub struct Recorded {
    pub audio: PendingRecording,
    pub seconds: f64,
    /// Text already produced while the session was recording. Empty for dictation.
    pub text: String,
}

/// Microphones and playback devices the Transcribe page can record, alone or together.
pub struct CaptureCatalog {
    pub microphones: Vec<String>,
    pub outputs: Vec<String>,
    /// The Settings microphone when it is connected, otherwise the Windows default input.
    pub microphone: Option<String>,
    /// The Windows default playback device, used for computer audio.
    pub output: Option<String>,
}

pub fn capture_catalog(preferred_microphone: &str) -> CaptureCatalog {
    let host = cpal::default_host();
    let microphones = inputs();
    let outputs = outputs();
    let microphone =
        if !preferred_microphone.is_empty() && microphones.iter().any(|(name, _)| name == preferred_microphone) {
            Some(preferred_microphone.to_string())
        } else {
            shown_name(host.default_input_device().as_ref(), &microphones)
        };
    let output = shown_name(host.default_output_device().as_ref(), &outputs);
    CaptureCatalog {
        microphones: microphones.into_iter().map(|(name, _)| name).collect(),
        outputs: outputs.into_iter().map(|(name, _)| name).collect(),
        microphone,
        output,
    }
}

/// Input device names, numbered when two share a name.
pub fn microphones() -> Vec<String> {
    inputs().into_iter().map(|(name, _)| name).collect()
}

fn inputs() -> Vec<(String, cpal::Device)> {
    let devices = cpal::default_host()
        .input_devices()
        .map(|devices| devices.filter_map(|device| Some((device_name(&device)?, device))).collect())
        .unwrap_or_default();
    label_devices(devices)
}

fn outputs() -> Vec<(String, cpal::Device)> {
    let devices = cpal::default_host()
        .output_devices()
        .map(|devices| devices.filter_map(|device| Some((device_name(&device)?, device))).collect())
        .unwrap_or_default();
    label_devices(devices)
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|description| description.name().to_string())
}

fn shown_name(device: Option<&cpal::Device>, labeled: &[(String, cpal::Device)]) -> Option<String> {
    let raw = device_name(device?)?;
    labeled
        .iter()
        .find(|(_, candidate)| device_name(candidate).as_deref() == Some(raw.as_str()))
        .map(|(name, _)| name.clone())
}

fn label_devices(devices: Vec<(String, cpal::Device)>) -> Vec<(String, cpal::Device)> {
    let mut seen: Vec<String> = Vec::new();
    let names: Vec<String> = devices.iter().map(|(name, _)| name.clone()).collect();
    devices
        .into_iter()
        .map(|(name, device)| {
            seen.push(name.clone());
            let total = names.iter().filter(|other| **other == name).count();
            let index = seen.iter().filter(|other| **other == name).count();
            let shown = if total > 1 { format!("{name} [{index}]") } else { name };
            (shown, device)
        })
        .collect()
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    levels: Vec<Arc<AtomicU32>>,
}

impl Capture {
    /// Start recording one microphone on a background thread. `done` runs on that thread when the capture ends.
    pub fn start(
        microphone: String,
        directory: PathBuf,
        stem: String,
        done: impl FnOnce(Result<Recorded, String>) + Send + 'static,
    ) -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (thread_stop, thread_level) = (stop.clone(), level.clone());
        thread::spawn(move || done(record(&microphone, directory, &stem, &thread_stop, &thread_level)));
        Capture { stop, levels: vec![level] }
    }

    /// Record microphones and computer outputs. Auto, on either side, also captures every device
    /// on that side and keeps the clearest one. A device the user checked is always kept.
    /// `transcribe` turns each live slice into text. `publish` receives the transcript so far.
    pub fn start_session(job: SessionJob, done: impl FnOnce(Result<Recorded, String>) + Send + 'static) -> Capture {
        let plan = session_plan(&job.checked_microphones, &job.checked_outputs, job.input_auto, job.output_auto);
        let stop = Arc::new(AtomicBool::new(false));
        let levels: Vec<_> = (0..plan.len().max(1)).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let (thread_stop, thread_levels) = (stop.clone(), levels.clone());
        thread::spawn(move || done(record_session(SessionRun { job, plan, stop: thread_stop, levels: thread_levels })));
        Capture { stop, levels }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// The loudest current source level from 0 to 1, for the waveform.
    pub fn level(&self) -> f32 {
        self.levels.iter().map(|level| f32::from_bits(level.load(Ordering::Relaxed))).fold(0.0, f32::max)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Microphone,
    Output,
}

struct PlannedSource {
    kind: SourceKind,
    name: String,
    /// The user checked this device, so it stays in the mix even when Auto picks another.
    required: bool,
}

fn record(
    microphone: &str,
    directory: PathBuf,
    stem: &str,
    stop: &AtomicBool,
    level: &AtomicU32,
) -> Result<Recorded, String> {
    let (device, config) = resolve(SourceKind::Microphone, microphone)?;
    let label = source_label(SourceKind::Microphone, microphone);
    let (path, seconds) = capture_device(
        CaptureJob { device, config, directory, stem, stop, level, label: &label, keep_partial: false, growing: None },
        |_| {},
    )?;
    Ok(Recorded { audio: PendingRecording::new(path), seconds, text: String::new() })
}

fn session_plan(
    checked_microphones: &[String],
    checked_outputs: &[String],
    input_auto: bool,
    output_auto: bool,
) -> Vec<PlannedSource> {
    let mut plan = Vec::new();
    let microphones: Vec<String> = inputs().into_iter().map(|(name, _)| name).collect();
    let outputs: Vec<String> = outputs().into_iter().map(|(name, _)| name).collect();
    push_side(&mut plan, SourceKind::Microphone, &microphones, checked_microphones, input_auto);
    push_side(&mut plan, SourceKind::Output, &outputs, checked_outputs, output_auto);
    plan
}

fn push_side(plan: &mut Vec<PlannedSource>, kind: SourceKind, available: &[String], checked: &[String], auto: bool) {
    let names = if auto { available } else { checked };
    for name in names {
        let required = checked.iter().any(|chosen| chosen == name);
        if !plan.iter().any(|source| source.kind == kind && source.name == *name) {
            plan.push(PlannedSource { kind, name: name.clone(), required });
        }
    }
    for name in checked {
        if !plan.iter().any(|source| source.kind == kind && source.name == *name) {
            plan.push(PlannedSource { kind, name: name.clone(), required: true });
        }
    }
}

struct Boot {
    index: usize,
    result: Result<(), String>,
}

struct Finished {
    index: usize,
    path: Result<PathBuf, String>,
}

struct Captured {
    index: usize,
    kind: SourceKind,
    required: bool,
    path: PathBuf,
}

struct Growing {
    tmp: PathBuf,
    wav: PathBuf,
    rate: AtomicU32,
    frames: AtomicU64,
    ready: AtomicBool,
    finished: AtomicBool,
}

fn record_session(run: SessionRun) -> Result<Recorded, String> {
    let SessionRun { job, plan, stop, levels } = run;
    let SessionJob {
        input_auto,
        output_auto,
        directory,
        stem,
        transcribe,
        publish,
        checked_microphones: _,
        checked_outputs: _,
    } = job;
    let stem = stem.as_str();
    let stop = &stop;
    if plan.is_empty() {
        return Err("Turn on Auto or choose an input or an output.".into());
    }
    let count = plan.len();
    let growings: Vec<Arc<Growing>> = (0..count)
        .map(|index| {
            let part = format!("{stem}-src-{index}");
            Arc::new(Growing {
                tmp: directory.join(format!("{part}.tmp")),
                wav: directory.join(format!("{part}.wav")),
                rate: AtomicU32::new(0),
                frames: AtomicU64::new(0),
                ready: AtomicBool::new(false),
                finished: AtomicBool::new(false),
            })
        })
        .collect();
    let live_sources = growings.clone();
    let live_directory = directory.clone();
    let live_stem = stem.to_string();
    let live_stop = stop.clone();
    let live =
        thread::spawn(move || live_transcript(live_sources, live_directory, live_stem, live_stop, transcribe, publish));
    let (started_sender, started_receiver) = mpsc::channel::<Boot>();
    let (done_sender, done_receiver) = mpsc::channel::<Finished>();
    for (index, (source, level)) in plan.iter().zip(levels.iter().cloned()).enumerate() {
        let directory = directory.clone();
        let part = format!("{stem}-src-{index}");
        let stop = stop.clone();
        let started_sender = started_sender.clone();
        let done_sender = done_sender.clone();
        let kind = source.kind;
        let name = source.name.clone();
        let growing = growings[index].clone();
        thread::spawn(move || {
            let outcome = match resolve(kind, &name) {
                Ok((device, config)) => {
                    let label = source_label(kind, &name);
                    capture_device(
                        CaptureJob {
                            device,
                            config,
                            directory,
                            stem: &part,
                            stop: &stop,
                            level: &level,
                            label: &label,
                            keep_partial: true,
                            growing: Some(growing),
                        },
                        |result| {
                            let _ = started_sender.send(Boot { index, result });
                        },
                    )
                }
                Err(error) => {
                    let _ = started_sender.send(Boot { index, result: Err(error.clone()) });
                    Err(error)
                }
            };
            let _ = done_sender.send(Finished { index, path: outcome.map(|(path, _)| path) });
        });
    }
    drop(started_sender);
    drop(done_sender);
    let mut boots = vec![None; count];
    let deadline = Instant::now() + Duration::from_secs(8);
    while boots.iter().any(Option::is_none) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match started_receiver.recv_timeout(remaining) {
            Ok(Boot { index, result }) => {
                if index < boots.len() {
                    boots[index] = Some(result);
                }
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    for (index, boot) in boots.iter().enumerate() {
        if plan[index].required {
            continue;
        }
        if let Some(Err(error)) = boot {
            whisper_flow::log::warn(&format!(
                "{} was skipped: {error}",
                source_label(plan[index].kind, &plan[index].name)
            ));
        }
    }
    let required_error = plan.iter().enumerate().find_map(|(index, source)| {
        if !source.required {
            return None;
        }
        match boots.get(index).and_then(Option::as_ref) {
            Some(Ok(())) => None,
            Some(Err(error)) => Some(error.clone()),
            None => Some(format!("{} did not start.", source_label(source.kind, &source.name))),
        }
    });
    if required_error.is_some() {
        stop.store(true, Ordering::SeqCst);
    }
    let mut captured = Vec::new();
    for _ in 0..count {
        if let Ok(Finished { index, path: Ok(path) }) = done_receiver.recv()
            && let Some(source) = plan.get(index)
        {
            captured.push(Captured { index, kind: source.kind, required: source.required, path });
        }
    }
    // Captures have finished writing. Let the live transcript read the tail before those files are removed.
    let text = live.join().unwrap_or_default();
    if let Some(error) = required_error {
        for item in captured {
            drop(PendingRecording::new(item.path));
        }
        return Err(error);
    }
    if let Some((_, source)) = plan
        .iter()
        .enumerate()
        .find(|(index, source)| source.required && !captured.iter().any(|item| item.index == *index))
    {
        for item in captured {
            drop(PendingRecording::new(item.path));
        }
        return Err(format!("{} produced no audio.", source_label(source.kind, &source.name)));
    }
    let wavs = match sources_to_keep(&captured, input_auto, output_auto) {
        Ok(wavs) => wavs,
        Err(error) => {
            for item in captured {
                drop(PendingRecording::new(item.path));
            }
            return Err(error);
        }
    };
    let mixed = whisper_flow::recordings::mix_mono(&wavs, &directory, stem)
        .map_err(|error| format!("The recording could not be saved: {error}"))?;
    for item in captured {
        drop(PendingRecording::new(item.path));
    }
    let seconds = whisper_flow::recordings::read(&mixed).map(|info| info.seconds()).unwrap_or(0.0);
    Ok(Recorded { audio: PendingRecording::new(mixed), seconds, text })
}

/// Auto keeps the clearest recording on that side. Every device the user checked is kept too.
fn sources_to_keep(captured: &[Captured], input_auto: bool, output_auto: bool) -> Result<Vec<PathBuf>, String> {
    let mut keep = Vec::new();
    keep.extend(side_to_keep(captured, SourceKind::Microphone, input_auto)?);
    keep.extend(side_to_keep(captured, SourceKind::Output, output_auto)?);
    if keep.is_empty() {
        return Err("The recording sources produced no audio.".into());
    }
    Ok(keep)
}

fn side_to_keep(captured: &[Captured], kind: SourceKind, auto: bool) -> Result<Vec<PathBuf>, String> {
    let group: Vec<&Captured> = captured.iter().filter(|item| item.kind == kind).collect();
    if group.is_empty() {
        return Ok(Vec::new());
    }
    let mut chosen = Vec::new();
    if auto {
        let paths: Vec<PathBuf> = group.iter().map(|item| item.path.clone()).collect();
        let index = whisper_flow::recordings::clearest(&paths)
            .map_err(|error| format!("The clearest source could not be chosen: {error}"))?;
        if let Some(path) = paths.get(index) {
            chosen.push(path.clone());
        }
        for item in &group {
            if item.required && chosen.iter().all(|path| path != &item.path) {
                chosen.push(item.path.clone());
            }
        }
    } else {
        for item in &group {
            chosen.push(item.path.clone());
        }
    }
    Ok(chosen)
}

fn source_label(kind: SourceKind, name: &str) -> String {
    match kind {
        SourceKind::Microphone if name.is_empty() => "The microphone".to_string(),
        SourceKind::Microphone => format!("The microphone \"{name}\""),
        SourceKind::Output if name.is_empty() => "Computer audio".to_string(),
        SourceKind::Output => format!("Computer audio \"{name}\""),
    }
}

fn resolve(kind: SourceKind, name: &str) -> Result<(cpal::Device, SupportedStreamConfig), String> {
    let host = cpal::default_host();
    let (device, missing) = match kind {
        SourceKind::Microphone => {
            let device = if name.is_empty() {
                host.default_input_device()
            } else {
                inputs().into_iter().find_map(|(shown, device)| (shown == name).then_some(device))
            };
            let missing = if name.is_empty() {
                "Connect a microphone and try again.".to_string()
            } else {
                format!("The microphone \"{name}\" is unavailable.")
            };
            (device, missing)
        }
        SourceKind::Output => {
            let device = if name.is_empty() {
                host.default_output_device()
            } else {
                outputs().into_iter().find_map(|(shown, device)| (shown == name).then_some(device))
            };
            let missing = if name.is_empty() {
                "Computer audio is unavailable.".to_string()
            } else {
                format!("Computer audio \"{name}\" is unavailable.")
            };
            (device, missing)
        }
    };
    let device = device.ok_or(missing)?;
    let config = match kind {
        SourceKind::Microphone => device.default_input_config(),
        SourceKind::Output => device.default_output_config(),
    };
    config.map(|config| (device, config)).map_err(|_| match kind {
        SourceKind::Microphone => format!("The microphone \"{name}\" could not be opened."),
        SourceKind::Output => format!("Computer audio \"{name}\" could not be opened."),
    })
}

struct CaptureJob<'a> {
    device: cpal::Device,
    config: SupportedStreamConfig,
    directory: PathBuf,
    stem: &'a str,
    stop: &'a AtomicBool,
    level: &'a AtomicU32,
    label: &'a str,
    keep_partial: bool,
    growing: Option<Arc<Growing>>,
}

fn capture_device(job: CaptureJob<'_>, on_started: impl FnOnce(Result<(), String>)) -> Result<(PathBuf, f64), String> {
    let CaptureJob { device, config, directory, stem, stop, level, label, keep_partial, growing } = job;
    let channels = usize::from(config.channels()).max(1);
    let rate = config.sample_rate();
    let sample_format = config.sample_format();
    let stream_config = config.config();
    let (sender, receiver) = mpsc::sync_channel::<Vec<i16>>(512);
    let failed = Arc::new(AtomicBool::new(false));
    let unsupported = || format!("{label} uses an audio format that isn't supported.");
    let built = match sample_format {
        SampleFormat::F32 => build_stream::<f32>(&device, stream_config, channels, sender.clone(), failed.clone()),
        SampleFormat::I16 => build_stream::<i16>(&device, stream_config, channels, sender.clone(), failed.clone()),
        SampleFormat::U16 => build_stream::<u16>(&device, stream_config, channels, sender.clone(), failed.clone()),
        SampleFormat::I32 => build_stream::<i32>(&device, stream_config, channels, sender.clone(), failed.clone()),
        SampleFormat::F64 => build_stream::<f64>(&device, stream_config, channels, sender, failed.clone()),
        _ => {
            let error = unsupported();
            on_started(Err(error.clone()));
            return Err(error);
        }
    };
    let stream = match built {
        Ok(stream) => stream,
        Err(_) => {
            let error = format!("{label} could not be opened.");
            on_started(Err(error.clone()));
            return Err(error);
        }
    };
    let mut writer = match WavWriter::create(&directory, stem, rate) {
        Ok(writer) => writer,
        Err(error) => {
            let error = format!("The recording could not be saved: {error}");
            on_started(Err(error.clone()));
            return Err(error);
        }
    };
    if stream.play().is_err() {
        let error = format!("{label} could not be started.");
        on_started(Err(error.clone()));
        close_growing(&growing, 0);
        writer.discard();
        return Err(error);
    }
    on_started(Ok(()));
    let write = |block: Vec<i16>, writer: &mut WavWriter| -> Result<(), String> {
        writer.write(&block).map_err(|error| format!("The recording could not be saved: {error}"))?;
        let _ = writer.flush();
        if let Some(growing) = &growing {
            growing.frames.store(writer.frames(), Ordering::Release);
            growing.rate.store(writer.sample_rate(), Ordering::Release);
            growing.ready.store(true, Ordering::Release);
        }
        if !block.is_empty() {
            let power: f64 = block.iter().map(|sample| f64::from(*sample).powi(2)).sum::<f64>() / block.len() as f64;
            let rms = (power.sqrt() / 32768.0) as f32;
            level.store((rms.powf(0.55) * 3.5).min(1.0).to_bits(), Ordering::Relaxed);
        }
        Ok(())
    };
    let outcome = loop {
        if failed.load(Ordering::SeqCst) {
            break Err("Audio capture was interrupted.".to_string());
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(block) => {
                if let Err(error) = write(block, &mut writer) {
                    break Err(error);
                }
            }
            Err(RecvTimeoutError::Timeout) if stop.load(Ordering::SeqCst) => break Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Err("Audio capture stopped.".to_string()),
        }
        if stop.load(Ordering::SeqCst) {
            break Ok(());
        }
    };
    drop(stream);
    level.store(0, Ordering::Relaxed);
    if let Err(error) = outcome {
        if keep_partial && writer.frames() > 0 {
            whisper_flow::log::warn(&format!("{label} stopped early: {error}"));
            let frames = writer.frames();
            let seconds = writer.seconds();
            let path = writer.finish().map_err(|error| format!("The recording could not be saved: {error}"))?;
            close_growing(&growing, frames);
            return Ok((path, seconds));
        }
        close_growing(&growing, writer.frames());
        writer.discard();
        return Err(error);
    }
    while let Ok(block) = receiver.try_recv() {
        write(block, &mut writer)?;
    }
    let frames = writer.frames();
    let seconds = writer.seconds();
    let path = writer.finish().map_err(|error| format!("The recording could not be saved: {error}"))?;
    close_growing(&growing, frames);
    Ok((path, seconds))
}

fn close_growing(growing: &Option<Arc<Growing>>, frames: u64) {
    if let Some(growing) = growing {
        growing.frames.store(frames, Ordering::Release);
        growing.finished.store(true, Ordering::Release);
    }
}

/// Transcribe new audio every few seconds while the sources are still recording.
fn live_transcript(
    sources: Vec<Arc<Growing>>,
    directory: PathBuf,
    stem: String,
    stop: Arc<AtomicBool>,
    transcribe: Box<dyn Fn(&std::path::Path) -> String + Send>,
    publish: Box<dyn Fn(&str) + Send>,
) -> String {
    let mut cursor = 0.0;
    let mut text = String::new();
    let mut slice = 0u32;
    let mut stopped_at = None;
    loop {
        if stop.load(Ordering::SeqCst) {
            stopped_at.get_or_insert_with(Instant::now);
        }
        let ready: Vec<_> = sources
            .iter()
            .filter(|source| source.ready.load(Ordering::Acquire) && source.rate.load(Ordering::Acquire) > 0)
            .collect();
        let durations: Vec<(f64, bool)> = ready
            .iter()
            .map(|source| {
                let rate = source.rate.load(Ordering::Acquire).max(1);
                let frames = source.frames.load(Ordering::Acquire);
                (frames as f64 / f64::from(rate), source.finished.load(Ordering::Acquire))
            })
            .collect();
        let longest = durations.iter().map(|(duration, _)| *duration).fold(0.0, f64::max);
        let available = durations
            .iter()
            .filter(|(duration, finished)| !finished || *duration + 1.0 >= longest)
            .map(|(duration, _)| *duration)
            .fold(longest, f64::min);
        let available = if durations.is_empty() { 0.0 } else { available };
        let pending = (available - cursor).max(0.0);
        let all_finished = ready.iter().all(|source| source.finished.load(Ordering::Acquire));
        let stopped_for = stopped_at.map(|time| time.elapsed()).unwrap_or(Duration::ZERO);
        let drain = stop.load(Ordering::SeqCst) && (all_finished || stopped_for > Duration::from_secs(3));
        if pending >= 12.0 || (drain && pending >= 0.35) {
            let span = if drain { pending } else { pending.min(30.0) };
            if let Some(piece) = transcribe_slice(&sources, &directory, &stem, cursor, span, slice, &transcribe) {
                append_live(&mut text, &piece);
                publish(&text);
            }
            cursor += span;
            slice += 1;
            if !drain {
                continue;
            }
        }
        if drain {
            break;
        }
        thread::sleep(Duration::from_millis(400));
    }
    text
}

fn transcribe_slice(
    sources: &[Arc<Growing>],
    directory: &std::path::Path,
    stem: &str,
    cursor: f64,
    span: f64,
    slice: u32,
    transcribe: &dyn Fn(&std::path::Path) -> String,
) -> Option<String> {
    let mut spans = Vec::new();
    for source in sources {
        if !source.ready.load(Ordering::Acquire) {
            continue;
        }
        let rate = source.rate.load(Ordering::Acquire).max(1);
        let frames = source.frames.load(Ordering::Acquire);
        let start = (cursor * f64::from(rate)).round() as u64;
        let mut end = ((cursor + span) * f64::from(rate)).round() as u64;
        end = end.min(frames);
        if end <= start {
            continue;
        }
        let path = if source.finished.load(Ordering::Acquire) && source.wav.is_file() {
            source.wav.clone()
        } else {
            source.tmp.clone()
        };
        spans.push(whisper_flow::recordings::AudioSpan { path, rate, start, end });
    }
    if spans.is_empty() {
        return None;
    }
    let wav = whisper_flow::recordings::mix_spans(&spans, directory, &format!("{stem}-live-{slice}")).ok()?;
    let text = transcribe(&wav);
    let _ = std::fs::remove_file(wav);
    Some(text)
}

fn append_live(text: &mut String, piece: &str) {
    let piece = piece.trim();
    if piece.is_empty() {
        return;
    }
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(piece);
}

fn build_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    sender: mpsc::SyncSender<Vec<i16>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    i16: FromSample<T>,
{
    let overflow = failed.clone();
    device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _| {
            let mono: Vec<i16> = data
                .chunks(channels)
                .map(|frame| {
                    let sum: i32 = frame.iter().map(|sample| i32::from(i16::from_sample(*sample))).sum();
                    (sum / frame.len() as i32) as i16
                })
                .collect();
            if let Err(TrySendError::Full(_)) = sender.try_send(mono) {
                overflow.store(true, Ordering::SeqCst);
            }
        },
        move |error| report_stream_error(&failed, error),
        None,
    )
}

fn report_stream_error(failed: &AtomicBool, error: cpal::Error) {
    // WASAPI keeps delivering audio after a buffer discontinuity.
    if error.kind() != cpal::ErrorKind::Xrun {
        failed.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wasapi_discontinuity_keeps_capture_running() {
        let failed = AtomicBool::new(false);
        report_stream_error(&failed, cpal::ErrorKind::Xrun.into());
        assert!(!failed.load(Ordering::SeqCst));
        report_stream_error(&failed, cpal::ErrorKind::DeviceNotAvailable.into());
        assert!(failed.load(Ordering::SeqCst));
    }
}
