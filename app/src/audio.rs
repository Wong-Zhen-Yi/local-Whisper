//! Microphone and computer-audio capture with WASAPI (through cpal). Samples are mixed to mono
//! 16-bit and streamed to a WAV file, so a long recording never sits in memory.
//!
//! Dictation uses one microphone. A Transcribe session can record any combination of microphones
//! and computer outputs at once. An output device opened for input is a WASAPI loopback of what
//! that device is playing. The sources are averaged into one WAV when the recording stops.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, SupportedStreamConfig};

use whisper_flow::recordings::{PendingRecording, WavWriter};

/// A finished capture: the WAV file and its length.
pub struct Recorded {
    pub audio: PendingRecording,
    pub seconds: f64,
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

    /// Record the chosen microphones and computer outputs together. At least one source is required.
    pub fn start_session(
        microphones: Vec<String>,
        outputs: Vec<String>,
        directory: PathBuf,
        stem: String,
        done: impl FnOnce(Result<Recorded, String>) + Send + 'static,
    ) -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let count = (microphones.len() + outputs.len()).max(1);
        let levels: Vec<_> = (0..count).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let (thread_stop, thread_levels) = (stop.clone(), levels.clone());
        thread::spawn(move || {
            done(record_session(&microphones, &outputs, directory, &stem, &thread_stop, &thread_levels))
        });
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

#[derive(Clone, Copy)]
enum SourceKind {
    Microphone,
    Output,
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
        CaptureJob { device, config, directory, stem, stop, level, label: &label, keep_partial: false },
        |_| {},
    )?;
    Ok(Recorded { audio: PendingRecording::new(path), seconds })
}

fn record_session(
    microphones: &[String],
    outputs: &[String],
    directory: PathBuf,
    stem: &str,
    stop: &Arc<AtomicBool>,
    levels: &[Arc<AtomicU32>],
) -> Result<Recorded, String> {
    if microphones.is_empty() && outputs.is_empty() {
        return Err("Choose a microphone, computer audio, or both.".into());
    }
    let mut sources = Vec::new();
    for name in microphones {
        sources.push((SourceKind::Microphone, name.clone()));
    }
    for name in outputs {
        sources.push((SourceKind::Output, name.clone()));
    }
    let count = sources.len();
    let (started_sender, started_receiver) = mpsc::channel::<Result<(), String>>();
    let (done_sender, done_receiver) = mpsc::channel::<Result<(PathBuf, f64), String>>();
    for (index, ((kind, name), level)) in sources.into_iter().zip(levels.iter().cloned()).enumerate() {
        let directory = directory.clone();
        let part = format!("{stem}-src-{index}");
        let stop = stop.clone();
        let started_sender = started_sender.clone();
        let done_sender = done_sender.clone();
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
                        },
                        |result| {
                            let _ = started_sender.send(result);
                        },
                    )
                }
                Err(error) => {
                    let _ = started_sender.send(Err(error.clone()));
                    Err(error)
                }
            };
            let _ = done_sender.send(outcome);
        });
    }
    drop(started_sender);
    drop(done_sender);
    let mut start_error = None;
    for _ in 0..count {
        match started_receiver.recv_timeout(Duration::from_secs(8)) {
            Ok(Err(error)) => {
                if start_error.is_none() {
                    start_error = Some(error);
                }
                stop.store(true, Ordering::SeqCst);
            }
            Ok(Ok(())) => {}
            Err(_) => {
                if start_error.is_none() {
                    start_error = Some("A recording source did not start.".into());
                }
                stop.store(true, Ordering::SeqCst);
            }
        }
    }
    let mut wavs = Vec::new();
    for _ in 0..count {
        if let Ok(Ok((path, _))) = done_receiver.recv() {
            wavs.push(path);
        }
    }
    if let Some(error) = start_error {
        for path in wavs {
            drop(PendingRecording::new(path));
        }
        return Err(error);
    }
    if wavs.is_empty() {
        return Err("The recording sources produced no audio.".into());
    }
    let mixed = whisper_flow::recordings::mix_mono(&wavs, &directory, stem)
        .map_err(|error| format!("The recording could not be saved: {error}"))?;
    for path in wavs {
        drop(PendingRecording::new(path));
    }
    let seconds = whisper_flow::recordings::read(&mixed).map(|info| info.seconds()).unwrap_or(0.0);
    Ok(Recorded { audio: PendingRecording::new(mixed), seconds })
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
}

fn capture_device(job: CaptureJob<'_>, on_started: impl FnOnce(Result<(), String>)) -> Result<(PathBuf, f64), String> {
    let CaptureJob { device, config, directory, stem, stop, level, label, keep_partial } = job;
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
        writer.discard();
        return Err(error);
    }
    on_started(Ok(()));
    let write = |block: Vec<i16>, writer: &mut WavWriter| -> Result<(), String> {
        writer.write(&block).map_err(|error| format!("The recording could not be saved: {error}"))?;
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
            let seconds = writer.seconds();
            let path = writer.finish().map_err(|error| format!("The recording could not be saved: {error}"))?;
            return Ok((path, seconds));
        }
        writer.discard();
        return Err(error);
    }
    while let Ok(block) = receiver.try_recv() {
        write(block, &mut writer)?;
    }
    let seconds = writer.seconds();
    let path = writer.finish().map_err(|error| format!("The recording could not be saved: {error}"))?;
    Ok((path, seconds))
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
