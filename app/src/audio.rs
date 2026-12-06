//! Microphone capture with WASAPI (through cpal). Samples are mixed to mono 16-bit and streamed to a WAV
//! file in the recordings folder, so a long dictation never sits in memory.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use whisper_flow::recordings::{PendingRecording, WavWriter};

/// A finished capture: the WAV file and its length.
pub struct Recorded {
    pub audio: PendingRecording,
    pub seconds: f64,
}

/// Input device names, numbered when two share a name.
pub fn microphones() -> Vec<String> {
    inputs().into_iter().map(|(name, _)| name).collect()
}

/// Each named input device with the name Settings shows for it, from one enumeration.
fn inputs() -> Vec<(String, cpal::Device)> {
    let devices: Vec<(String, cpal::Device)> = cpal::default_host()
        .input_devices()
        .map(|devices| {
            devices.filter_map(|device| Some((device.description().ok()?.name().to_string(), device))).collect()
        })
        .unwrap_or_default();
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
    level: Arc<AtomicU32>,
}

impl Capture {
    /// Start recording on a background thread. `done` runs on that thread when the capture ends.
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
        Capture { stop, level }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// The current input level from 0 to 1, for the waveform.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

fn record(
    microphone: &str,
    directory: PathBuf,
    stem: &str,
    stop: &AtomicBool,
    level: &AtomicU32,
) -> Result<Recorded, String> {
    let host = cpal::default_host();
    let device = if microphone.is_empty() {
        host.default_input_device().ok_or("Connect a microphone and try again.")?
    } else {
        inputs()
            .into_iter()
            .find_map(|(name, device)| (name == microphone).then_some(device))
            .ok_or("The selected microphone is unavailable. Choose another in Settings.")?
    };
    let config =
        device.default_input_config().map_err(|_| "The microphone could not be opened. Choose another in Settings.")?;
    let channels = usize::from(config.channels()).max(1);
    let rate = config.sample_rate();
    let (sender, receiver) = mpsc::sync_channel::<Vec<i16>>(512);
    let failed = Arc::new(AtomicBool::new(false));

    // The audio callback stays off disk so Windows can fill its next buffer on time.
    fn build<T>(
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

    let stream_config = config.config();
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, stream_config, channels, sender, failed.clone()),
        SampleFormat::I16 => build::<i16>(&device, stream_config, channels, sender, failed.clone()),
        SampleFormat::U16 => build::<u16>(&device, stream_config, channels, sender, failed.clone()),
        SampleFormat::I32 => build::<i32>(&device, stream_config, channels, sender, failed.clone()),
        SampleFormat::F64 => build::<f64>(&device, stream_config, channels, sender, failed.clone()),
        _ => {
            return Err("This microphone's audio format isn't supported. Choose another in Settings.".into());
        }
    }
    .map_err(|_| "The microphone could not be opened. Choose another in Settings.")?;

    let mut writer = WavWriter::create(&directory, stem, rate)
        .map_err(|error| format!("The recording could not be saved: {error}"))?;
    stream.play().map_err(|_| "The microphone could not be started. Choose another in Settings.")?;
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
            break Err("Audio input was interrupted. Try recording again.".to_string());
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(block) => {
                if let Err(error) = write(block, &mut writer) {
                    break Err(error);
                }
            }
            Err(RecvTimeoutError::Timeout) if stop.load(Ordering::SeqCst) => break Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                break Err("The microphone disconnected. Choose a microphone and try again.".to_string());
            }
        }
        if stop.load(Ordering::SeqCst) {
            break Ok(());
        }
    };
    drop(stream);
    level.store(0, Ordering::Relaxed);
    if let Err(error) = outcome {
        writer.discard();
        return Err(error);
    }
    while let Ok(block) = receiver.try_recv() {
        write(block, &mut writer)?;
    }
    let seconds = writer.seconds();
    let path = writer.finish().map_err(|error| format!("The recording could not be saved: {error}"))?;
    Ok(Recorded { audio: PendingRecording::new(path), seconds })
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
