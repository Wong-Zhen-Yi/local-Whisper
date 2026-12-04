use std::fs;

use whisper_flow::history::History;

fn store() -> (tempfile::TempDir, History) {
    let dir = tempfile::tempdir().unwrap();
    let history = History::new(dir.path());
    (dir, history)
}

#[test]
fn empty_history_lists_nothing_and_creates_no_database() {
    let (dir, history) = store();
    assert!(history.transcripts().unwrap().is_empty());
    assert!(!dir.path().join("history.sqlite3").exists());
}

#[test]
fn newest_transcript_comes_first_with_utc_timestamp() {
    let (_dir, history) = store();
    history.add("first", None).unwrap();
    history.add("second", Some("a.wav")).unwrap();
    let rows = history.transcripts().unwrap();
    assert_eq!(rows.iter().map(|row| row.body.as_str()).collect::<Vec<_>>(), ["second", "first"]);
    assert!(rows[0].created_at.ends_with('Z') && rows[0].created_at.contains('T'));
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
    let bodies: Vec<_> = history.transcripts().unwrap().into_iter().map(|row| row.body).collect();
    assert_eq!(bodies, ["from rust", "from python"]);
}
