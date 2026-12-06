//! Stored voice recordings: 16-bit mono WAV files in the `recordings` folder, kept for 30 days so a
//! dictation can be transcribed again.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const RETENTION_DAYS: u64 = 30;
pub const RETENTION: Duration = Duration::from_secs(RETENTION_DAYS * 86_400);
const HEADER: usize = 44;

/// Audio owned by the current dictation until its history entry has been saved.
pub struct PendingRecording {
    path: PathBuf,
    saved: bool,
}

impl PendingRecording {
    pub fn new(path: PathBuf) -> Self {
        Self { path, saved: false }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn move_to(&mut self, directory: &Path) -> io::Result<String> {
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("Invalid recording name"))?
            .to_owned();
        let path = directory.join(&name);
        fs::rename(&self.path, &path)?;
        self.path = path;
        Ok(name)
    }

    pub(crate) fn keep(mut self) {
        self.saved = true;
    }
}

impl Drop for PendingRecording {
    fn drop(&mut self) {
        if !self.saved {
            remove(&self.path);
        }
    }
}

pub(crate) fn remove(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        crate::log::warn(&format!("Could not remove the recording {}: {error}", path.display()));
    }
}

/// Discard unfinished audio left by an interrupted session.
pub fn purge_pending(directory: &Path) {
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if matches!(path.extension().and_then(|extension| extension.to_str()), Some("tmp" | "wav")) {
                remove(&path);
            }
        }
    }
}

/// Streams captured samples to `<stem>.tmp`, then renames it to `<stem>.wav` once the header is final,
/// so an interrupted recording never looks like a finished one.
pub struct WavWriter {
    file: Option<BufWriter<File>>,
    pending: PathBuf,
    sample_rate: u32,
    frames: u64,
}

impl WavWriter {
    pub fn create(directory: &Path, stem: &str, sample_rate: u32) -> io::Result<WavWriter> {
        fs::create_dir_all(directory)?;
        let pending = directory.join(format!("{stem}.tmp"));
        let mut file = BufWriter::new(File::create(&pending)?);
        file.write_all(&header(sample_rate, 0))?;
        Ok(WavWriter { file: Some(file), pending, sample_rate, frames: 0 })
    }

    pub fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        let file = self.file.as_mut().ok_or_else(|| io::Error::other("The recording is closed."))?;
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        file.write_all(&bytes)?;
        self.frames += samples.len() as u64;
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }

    /// Write the final header and return the finished `.wav` path.
    pub fn finish(mut self) -> io::Result<PathBuf> {
        let result = self.complete();
        if result.is_err() {
            let _ = fs::remove_file(&self.pending);
        }
        result
    }

    fn complete(&mut self) -> io::Result<PathBuf> {
        let mut file = self.file.take().ok_or_else(|| io::Error::other("The recording is closed."))?;
        let size =
            u32::try_from(self.frames * 2).map_err(|_| io::Error::other("The recording is too long for WAV."))?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header(self.sample_rate, size))?;
        file.flush()?;
        drop(file);
        let path = self.pending.with_extension("wav");
        fs::rename(&self.pending, &path)?;
        Ok(path)
    }

    pub fn discard(mut self) {
        self.file = None;
        let _ = fs::remove_file(&self.pending);
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        // A writer dropped without finish() was abandoned (a panic or an early return).
        if self.file.take().is_some() {
            let _ = fs::remove_file(&self.pending);
        }
    }
}

fn header(sample_rate: u32, size: u32) -> [u8; HEADER] {
    let mut bytes = [0u8; HEADER];
    bytes[0..4].copy_from_slice(b"RIFF");
    bytes[4..8].copy_from_slice(&(36 + size).to_le_bytes());
    bytes[8..16].copy_from_slice(b"WAVEfmt ");
    bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
    bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
    bytes[22..24].copy_from_slice(&1u16.to_le_bytes());
    bytes[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    bytes[28..32].copy_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes[32..34].copy_from_slice(&2u16.to_le_bytes());
    bytes[34..36].copy_from_slice(&16u16.to_le_bytes());
    bytes[36..40].copy_from_slice(b"data");
    bytes[40..44].copy_from_slice(&size.to_le_bytes());
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub frames: u64,
}

impl WavInfo {
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }
}

/// Check that `path` is a 16-bit mono PCM WAV and describe it.
pub fn read(path: &Path) -> io::Result<WavInfo> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_string());
    let mut file = File::open(path)?;
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).map_err(|_| invalid("The recording is not a WAV file."))?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(invalid("The recording is not a WAV file."));
    }
    let mut sample_rate = None;
    loop {
        let mut chunk = [0u8; 8];
        if file.read_exact(&mut chunk).is_err() {
            return Err(invalid("The recording is incomplete."));
        }
        let size = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        match &chunk[0..4] {
            b"fmt " => {
                let mut format = [0u8; 16];
                file.read_exact(&mut format).map_err(|_| invalid("The recording is incomplete."))?;
                let tag = u16::from_le_bytes([format[0], format[1]]);
                let channels = u16::from_le_bytes([format[2], format[3]]);
                let bits = u16::from_le_bytes([format[14], format[15]]);
                if (tag, channels, bits) != (1, 1, 16) {
                    return Err(invalid("The recording is not 16-bit mono audio."));
                }
                sample_rate = Some(u32::from_le_bytes(format[4..8].try_into().unwrap()));
                file.seek(SeekFrom::Current(i64::from(size) - 16 + i64::from(size & 1)))?;
            }
            b"data" => {
                let sample_rate = sample_rate.ok_or_else(|| invalid("The recording is incomplete."))?;
                return Ok(WavInfo { sample_rate, frames: u64::from(size) / 2 });
            }
            _ => {
                file.seek(SeekFrom::Current(i64::from(size) + i64::from(size & 1)))?;
            }
        }
    }
}

/// Delete recordings older than the retention period, and temporary files a crash left behind.
pub fn purge(directory: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let cutoff = now.checked_sub(RETENTION).unwrap_or(SystemTime::UNIX_EPOCH);
    for entry in entries.flatten() {
        let path = entry.path();
        let expired = match path.extension().and_then(|extension| extension.to_str()) {
            Some("tmp") => true,
            Some("wav") => entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|modified| modified < cutoff),
            _ => false,
        };
        if expired && fs::remove_file(&path).is_err() {
            crate::log::warn(&format!("Could not remove an expired recording: {}", path.display()));
        }
    }
}
