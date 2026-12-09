use std::fs::{self, File};
use std::time::{Duration, SystemTime};

use whisper_flow::recordings::{RETENTION, WavWriter, clarity, clearest, mix_mono, mix_spans, purge, read};

#[test]
fn finished_recording_is_a_canonical_16_bit_mono_wav() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = WavWriter::create(dir.path(), "20261204-101500-abcd1234", 16_000).unwrap();
    writer.write(&[1, -2]).unwrap();
    writer.write(&[0x0102]).unwrap();
    assert_eq!(writer.frames(), 3);
    let path = writer.finish().unwrap();
    assert_eq!(path, dir.path().join("20261204-101500-abcd1234.wav"));
    let bytes = fs::read(&path).unwrap();
    let mut expected = Vec::new();
    expected.extend(b"RIFF");
    expected.extend(42u32.to_le_bytes());
    expected.extend(b"WAVEfmt ");
    expected.extend([16, 0, 0, 0, 1, 0, 1, 0]);
    expected.extend(16_000u32.to_le_bytes());
    expected.extend(32_000u32.to_le_bytes());
    expected.extend([2, 0, 16, 0]);
    expected.extend(b"data");
    expected.extend(6u32.to_le_bytes());
    expected.extend([1, 0, 0xFE, 0xFF, 2, 1]);
    assert_eq!(bytes, expected);
    assert!(!dir.path().join("20261204-101500-abcd1234.tmp").exists());

    let info = read(&path).unwrap();
    assert_eq!((info.sample_rate, info.frames), (16_000, 3));
    assert!((info.seconds() - 3.0 / 16_000.0).abs() < 1e-9);
}

#[test]
fn discarded_recording_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = WavWriter::create(dir.path(), "canceled", 48_000).unwrap();
    writer.write(&[5; 480]).unwrap();
    writer.discard();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn stereo_or_8_bit_audio_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    for (channels, bits) in [(2u16, 16u16), (1, 8)] {
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF");
        bytes.extend(36u32.to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(16_000u32.to_le_bytes());
        bytes.extend(32_000u32.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(0u32.to_le_bytes());
        let path = dir.path().join("odd.wav");
        fs::write(&path, bytes).unwrap();
        assert!(read(&path).is_err());
    }
    fs::write(dir.path().join("junk.wav"), b"not a wav").unwrap();
    assert!(read(&dir.path().join("junk.wav")).is_err());
}

#[test]
fn purge_removes_recordings_older_than_30_days_and_leftover_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    let now = SystemTime::now();
    for (name, age_days) in [("old.wav", 31), ("recent.wav", 29), ("crash.tmp", 0), ("notes.txt", 90)] {
        let file = File::create(dir.path().join(name)).unwrap();
        file.set_modified(now - Duration::from_secs(age_days * 86_400)).unwrap();
    }
    assert_eq!(RETENTION, Duration::from_secs(30 * 86_400));
    purge(dir.path(), now);
    let mut left: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    left.sort();
    assert_eq!(left, ["notes.txt", "recent.wav"]);
}

#[test]
fn purge_of_a_missing_folder_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    purge(&dir.path().join("absent"), SystemTime::now());
}

#[test]
fn mixed_sources_are_averaged_onto_the_higher_sample_rate() {
    let dir = tempfile::tempdir().unwrap();
    let slow = dir.path().join("mic.wav");
    let fast = dir.path().join("computer.wav");
    write_constant(&slow, 8_000, 2_000, 8_000);
    write_constant(&fast, 16_000, 4_000, 24_000);
    let mixed = mix_mono(&[slow, fast], dir.path(), "meeting").unwrap();
    let info = read(&mixed).unwrap();
    assert_eq!(info.sample_rate, 16_000);
    assert_eq!(info.frames, 4_000);
    let bytes = fs::read(&mixed).unwrap();
    let sample = i16::from_le_bytes([bytes[bytes.len() - 4], bytes[bytes.len() - 3]]);
    assert_eq!(sample, 16_000);
}

#[test]
fn auto_prefers_a_voice_over_hiss_or_silence() {
    let dir = tempfile::tempdir().unwrap();
    let silence = write_pattern(dir.path(), "silence", &vec![0; 16_000]);
    let hiss = write_pattern(dir.path(), "hiss", &vec![1_500; 16_000]);
    let mut voice = vec![0i16; 8_000];
    voice.extend(std::iter::repeat_n(10_000, 8_000));
    let voice = write_pattern(dir.path(), "voice", &voice);
    assert!(clarity(&voice).unwrap() > clarity(&hiss).unwrap());
    assert!(clarity(&hiss).unwrap() >= clarity(&silence).unwrap());
    assert_eq!(clearest(&[silence, hiss.clone(), voice.clone()]).unwrap(), 2);
    assert_eq!(clearest(&[voice, hiss]).unwrap(), 0);
}

#[test]
fn a_span_keeps_only_the_requested_frames() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_pattern(dir.path(), "source", &[1, 2, 3, 4]);
    let mixed = mix_spans(
        &[whisper_flow::recordings::AudioSpan { path: source, rate: 16_000, start: 2, end: 4 }],
        dir.path(),
        "clip",
    )
    .unwrap();
    let bytes = fs::read(&mixed).unwrap();
    assert_eq!(
        &bytes[bytes.len() - 4..],
        &3i16.to_le_bytes().into_iter().chain(4i16.to_le_bytes()).collect::<Vec<_>>()
    );
}

fn write_pattern(directory: &std::path::Path, stem: &str, samples: &[i16]) -> std::path::PathBuf {
    let mut writer = WavWriter::create(directory, stem, 16_000).unwrap();
    writer.write(samples).unwrap();
    writer.finish().unwrap()
}

fn write_constant(path: &std::path::Path, rate: u32, frames: usize, sample: i16) {
    let stem = path.file_stem().unwrap().to_str().unwrap();
    let mut writer = WavWriter::create(path.parent().unwrap(), stem, rate).unwrap();
    writer.write(&vec![sample; frames]).unwrap();
    writer.finish().unwrap();
}
