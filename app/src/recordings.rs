//! Stored voice recordings: 16-bit mono WAV files in the `recordings` folder, kept for 30 days so a
//! dictation can be transcribed again.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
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

    pub fn flush(&mut self) -> io::Result<()> {
        let file = self.file.as_mut().ok_or_else(|| io::Error::other("The recording is closed."))?;
        file.flush()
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
    Ok(open_wav(path)?.info)
}

struct OpenWav {
    file: BufReader<File>,
    info: WavInfo,
}

/// Open a 16-bit mono WAV with the reader positioned at the first sample.
fn open_wav(path: &Path) -> io::Result<OpenWav> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_string());
    let mut file = BufReader::new(File::open(path)?);
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).map_err(|_| invalid("The recording is not a WAV file."))?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(invalid("The recording is not a WAV file."));
    }
    let mut sample_rate = None;
    let frames = loop {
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
            b"data" => break u64::from(size) / 2,
            _ => {
                file.seek(SeekFrom::Current(i64::from(size) + i64::from(size & 1)))?;
            }
        }
    };
    let sample_rate = sample_rate.ok_or_else(|| invalid("The recording is incomplete."))?;
    Ok(OpenWav { file, info: WavInfo { sample_rate, frames } })
}

/// A slice of an in-progress or finished 16-bit mono WAV. `start` and `end` are frame indexes.
pub struct AudioSpan {
    pub path: PathBuf,
    pub rate: u32,
    pub start: u64,
    pub end: u64,
}

/// Mix time-aligned slices into one WAV. Used for live transcription of a recording still being written.
pub fn mix_spans(spans: &[AudioSpan], directory: &Path, stem: &str) -> io::Result<PathBuf> {
    if spans.is_empty() {
        return Err(io::Error::other("Nothing was recorded."));
    }
    let mut parts = Vec::new();
    for (index, span) in spans.iter().enumerate() {
        let samples = read_pcm(&span.path, span.start, span.end)?;
        let mut writer = WavWriter::create(directory, &format!("{stem}-span-{index}"), span.rate.max(1))?;
        writer.write(&samples)?;
        parts.push(writer.finish()?);
    }
    let mixed = mix_mono(&parts, directory, stem)?;
    for path in parts {
        let _ = fs::remove_file(path);
    }
    Ok(mixed)
}

fn read_pcm(path: &Path, start: u64, end: u64) -> io::Result<Vec<i16>> {
    if end <= start {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(44 + start.saturating_mul(2)))?;
    let count = usize::try_from(end - start).unwrap_or(usize::MAX);
    let mut bytes = vec![0u8; count.saturating_mul(2)];
    file.read_exact(&mut bytes)?;
    let (pairs, _) = bytes.as_chunks::<2>();
    Ok(pairs.iter().copied().map(i16::from_le_bytes).collect())
}

/// Average mono recordings into one WAV at the highest sample rate among them.
///
/// Sources are aligned at the start. A source that ends early is silence after that. The result is
/// what a meeting capture keeps: computer audio and any number of microphones in a single file.
pub fn mix_mono(sources: &[PathBuf], directory: &Path, stem: &str) -> io::Result<PathBuf> {
    if sources.is_empty() {
        return Err(io::Error::other("Nothing was recorded."));
    }
    let mut streams = sources.iter().map(|path| MonoStream::open(path)).collect::<io::Result<Vec<_>>>()?;
    let rate = streams.iter().map(|stream| stream.rate).max().unwrap_or(48_000).max(1);
    let seconds =
        streams.iter().map(|stream| stream.total as f64 / f64::from(stream.rate.max(1))).fold(0.0_f64, f64::max);
    let total = (seconds * f64::from(rate)).round() as u64;
    let mut writer = WavWriter::create(directory, stem, rate)?;
    let mut produced = 0u64;
    let mut chunk = vec![0i16; 16_384];
    let count = streams.len() as i32;
    while produced < total {
        let length = ((total - produced) as usize).min(chunk.len());
        for (offset, sample) in chunk[..length].iter_mut().enumerate() {
            let time = (produced + offset as u64) as f64 / f64::from(rate);
            let sum = streams.iter_mut().map(|stream| i32::from(stream.at(time))).sum::<i32>();
            *sample = (sum / count) as i16;
        }
        writer.write(&chunk[..length])?;
        produced += length as u64;
        let time = produced as f64 / f64::from(rate);
        for stream in &mut streams {
            stream.drop_before(time);
        }
    }
    writer.finish()
}

/// How distinct the speech is from the background. Silence and a flat hiss score near zero.
/// A voice that rises out of a quiet floor scores higher. Clipping lowers the score.
pub fn clarity(path: &Path) -> io::Result<f64> {
    let OpenWav { mut file, info } = open_wav(path)?;
    if info.frames == 0 || info.sample_rate == 0 {
        return Ok(0.0);
    }
    let frame_len = (usize::try_from(info.sample_rate / 50).unwrap_or(1)).max(1);
    let frames = info.frames / frame_len as u64;
    let step = (frames / 4_000).max(1);
    let mut rms = Vec::new();
    let mut clipped = 0u64;
    let mut samples = 0u64;
    let mut left = info.frames;
    let mut index = 0u64;
    while left > 0 {
        let count = (frame_len as u64).min(left) as usize;
        let mut bytes = vec![0u8; count * 2];
        if file.read_exact(&mut bytes).is_err() {
            break;
        }
        if index.is_multiple_of(step) {
            let (pairs, _) = bytes.as_chunks::<2>();
            let mut energy = 0.0f64;
            for pair in pairs {
                let sample = i16::from_le_bytes(*pair);
                if sample.unsigned_abs() >= 30_000 {
                    clipped += 1;
                }
                let value = f64::from(sample);
                energy += value * value;
                samples += 1;
            }
            if !pairs.is_empty() {
                rms.push((energy / pairs.len() as f64).sqrt());
            }
        }
        left -= count as u64;
        index += 1;
    }
    Ok(clarity_score(&rms, clipped, samples))
}

fn clarity_score(rms: &[f64], clipped: u64, samples: u64) -> f64 {
    if rms.is_empty() || samples == 0 {
        return 0.0;
    }
    let mut sorted = rms.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let noise = sorted[((sorted.len() - 1) as f64 * 0.20).round() as usize];
    let speech = sorted[((sorted.len() - 1) as f64 * 0.80).round() as usize];
    let clip = (clipped as f64 / samples as f64).clamp(0.0, 1.0);
    if speech < 80.0 {
        return speech / 80.0 * 0.01;
    }
    let contrast = ((speech - noise) / speech).clamp(0.0, 1.0);
    contrast * (1.0 - clip)
}

/// Index of the clearest recording. Equal scores keep the earlier one.
pub fn clearest(paths: &[PathBuf]) -> io::Result<usize> {
    let mut best = 0;
    let mut best_score = f64::MIN;
    for (index, path) in paths.iter().enumerate() {
        let score = clarity(path)?;
        if score > best_score {
            best = index;
            best_score = score;
        }
    }
    if paths.is_empty() {
        return Err(io::Error::other("Nothing was recorded."));
    }
    Ok(best)
}

/// One mono WAV, read forward while a mix asks for increasing timestamps.
struct MonoStream {
    file: BufReader<File>,
    rate: u32,
    total: u64,
    left: u64,
    samples: VecDeque<i16>,
    origin: u64,
}

impl MonoStream {
    fn open(path: &Path) -> io::Result<MonoStream> {
        let OpenWav { file, info } = open_wav(path)?;
        Ok(MonoStream {
            file,
            rate: info.sample_rate.max(1),
            total: info.frames,
            left: info.frames,
            samples: VecDeque::new(),
            origin: 0,
        })
    }

    fn at(&mut self, time: f64) -> i16 {
        let position = (time.max(0.0) * f64::from(self.rate)).min(self.total as f64);
        let index = position.floor() as u64;
        let fraction = (position - index as f64) as f32;
        let left = f32::from(self.frame(index));
        let right = f32::from(self.frame(index.saturating_add(1).min(self.total)));
        (left * (1.0 - fraction) + right * fraction).round() as i16
    }

    fn frame(&mut self, index: u64) -> i16 {
        if index >= self.total {
            return 0;
        }
        self.fill_through(index);
        self.samples.get((index - self.origin) as usize).copied().unwrap_or(0)
    }

    fn fill_through(&mut self, index: u64) {
        while self.origin + self.samples.len() as u64 <= index && self.left > 0 {
            let count = (4_096u64).min(self.left) as usize;
            let mut bytes = vec![0u8; count * 2];
            if self.file.read_exact(&mut bytes).is_err() {
                self.left = 0;
                return;
            }
            let (pairs, _) = bytes.as_chunks::<2>();
            for pair in pairs {
                self.samples.push_back(i16::from_le_bytes(*pair));
            }
            self.left -= count as u64;
        }
    }

    fn drop_before(&mut self, time: f64) {
        let keep = (time.max(0.0) * f64::from(self.rate)).floor() as u64;
        if keep <= self.origin {
            return;
        }
        let drop_count = ((keep - self.origin) as usize).min(self.samples.len());
        self.samples.drain(..drop_count);
        self.origin += drop_count as u64;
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
