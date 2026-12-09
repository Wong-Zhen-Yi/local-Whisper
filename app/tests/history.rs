use std::fs;

use whisper_flow::history::History;
use whisper_flow::recordings::PendingRecording;

fn store() -> (tempfile::TempDir, History) {
    let dir = tempfile::tempdir().unwrap();
    let history = History::new(dir.path());
    (dir, history)
}

#[test]
fn empty_history_lists_nothing_and_creates_no_database() {
    let (dir, history) = store();
    assert!(history.transcripts().unwrap().is_empty());
    assert_eq!(history.latest().unwrap(), None);
    assert!(!dir.path().join("history.sqlite3").exists());
}

#[test]
fn newest_transcript_comes_first_with_utc_timestamp() {
    let (_dir, history) = store();
    history.add("first", None).unwrap();
    history.add("second", Some("a.wav")).unwrap();
    let rows = history.transcripts().unwrap();
    assert_eq!(history.latest().unwrap().as_deref(), Some("second"));
    assert_eq!(rows.iter().map(|row| row.body.as_str()).collect::<Vec<_>>(), ["second", "first"]);
    assert!(rows[0].created_at.ends_with('Z') && rows[0].created_at.contains('T'));
}

#[test]
fn clear_preserves_in_flight_audio_and_a_saved_entry_owns_it() {
    let (_dir, history) = store();
    let pending = history.recordings().join("pending");
    fs::create_dir_all(&pending).unwrap();
    let staged = pending.join("new.wav");
    fs::write(&staged, b"RIFF").unwrap();
    let recording = PendingRecording::new(staged.clone());

    history.clear().unwrap();
    assert!(staged.is_file());
    history.add_recording("new", recording).unwrap();
    assert!(!staged.exists());
    let id = history.transcripts().unwrap()[0].id;
    let saved = history.recording(id).unwrap().unwrap();
    assert_eq!(saved, history.recordings().join("new.wav"));
    history.delete(id).unwrap();
    assert!(!saved.exists());
}

#[test]
fn abandoned_capture_and_failed_history_write_remove_audio() {
    let (dir, history) = store();
    let pending = history.recordings().join("pending");
    fs::create_dir_all(&pending).unwrap();
    let staged = pending.join("new.wav");
    fs::write(&staged, b"RIFF").unwrap();
    drop(PendingRecording::new(staged.clone()));
    assert!(!staged.exists());

    fs::write(&staged, b"RIFF").unwrap();
    fs::create_dir(dir.path().join("history.sqlite3")).unwrap();
    assert!(history.add_recording("new", PendingRecording::new(staged.clone())).is_err());
    assert!(!staged.exists());
    assert!(!history.recordings().join("new.wav").exists());
}

#[test]
fn recording_is_found_only_while_its_file_exists() {
    let (dir, history) = store();
    fs::create_dir_all(dir.path().join("recordings")).unwrap();
    fs::write(dir.path().join("recordings/kept.wav"), b"RIFF").unwrap();
    history.add("kept", Some("kept.wav")).unwrap();
    history.add("expired", Some("gone.wav")).unwrap();
    history.add("never", None).unwrap();
    let rows = history.transcripts().unwrap();
    assert_eq!(history.recording(rows[2].id).unwrap(), Some(dir.path().join("recordings/kept.wav")));
    assert_eq!(history.recording(rows[1].id).unwrap(), None);
    assert_eq!(history.recording(rows[0].id).unwrap(), None);
}

#[test]
fn update_reports_whether_the_entry_still_exists() {
    let (_dir, history) = store();
    history.add("draft", None).unwrap();
    let id = history.transcripts().unwrap()[0].id;
    assert!(history.update(id, "final").unwrap());
    assert_eq!(history.transcripts().unwrap()[0].body, "final");
    history.delete(id).unwrap();
    assert!(!history.update(id, "again").unwrap());
}

#[test]
fn deleting_an_entry_deletes_its_recording() {
    let (dir, history) = store();
    fs::create_dir_all(dir.path().join("recordings")).unwrap();
    fs::write(dir.path().join("recordings/a.wav"), b"RIFF").unwrap();
    fs::write(dir.path().join("recordings/b.wav"), b"RIFF").unwrap();
    history.add("a", Some("a.wav")).unwrap();
    history.add("b", Some("b.wav")).unwrap();
    let a = history.transcripts().unwrap()[1].id;
    history.delete(a).unwrap();
    assert!(!dir.path().join("recordings/a.wav").exists());
    assert!(dir.path().join("recordings/b.wav").exists());
    history.clear().unwrap();
    assert!(history.transcripts().unwrap().is_empty());
    assert!(!dir.path().join("recordings/b.wav").exists());
}

#[test]
fn python_database_without_audio_column_is_upgraded() {
    let (dir, history) = store();
    let old = rusqlite::Connection::open(dir.path().join("history.sqlite3")).unwrap();
    old.execute_batch(
        "CREATE TABLE transcripts (id INTEGER PRIMARY KEY,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')), body TEXT NOT NULL);
         INSERT INTO transcripts (body) VALUES ('from python');",
    )
    .unwrap();
    drop(old);
    history.add("from rust", Some("x.wav")).unwrap();
    let rows = history.transcripts().unwrap();
    assert_eq!(rows.iter().map(|row| row.body.as_str()).collect::<Vec<_>>(), ["from rust", "from python"]);
    assert_eq!(rows[0].kind, "dictation");
    assert!(!history.is_session(rows[1].id).unwrap());
}

#[test]
fn a_session_recording_is_saved_for_later_and_is_not_the_latest_dictation() {
    let (dir, history) = store();
    history.add("dictated", None).unwrap();
    let pending = history.recordings().join("pending");
    fs::create_dir_all(&pending).unwrap();
    let staged = pending.join("meeting.wav");
    fs::write(&staged, b"RIFF").unwrap();
    let id = history.add_session("", PendingRecording::new(staged)).unwrap();
    assert!(history.is_session(id).unwrap());
    assert_eq!(history.latest().unwrap().as_deref(), Some("dictated"));
    let rows = history.transcripts().unwrap();
    assert_eq!(rows[0].kind, "session");
    assert_eq!(rows[0].body, "");
    assert!(!history.is_session(rows[1].id).unwrap());
    assert_eq!(history.recording(id).unwrap().unwrap(), dir.path().join("recordings/meeting.wav"));
}
