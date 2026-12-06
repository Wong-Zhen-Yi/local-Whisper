//! Transcript history in `history.sqlite3`, the same schema the Python app used. Each entry may name a
//! recording in the `recordings` folder, which is deleted with the entry.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::recordings::{self, PendingRecording};

const FILE: &str = "history.sqlite3";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Transcript {
    pub id: i64,
    /// UTC, such as `2026-12-04T09:15:00Z`.
    pub created_at: String,
    pub body: String,
}

pub struct History {
    directory: PathBuf,
    recordings: PathBuf,
}

impl History {
    pub fn new(directory: &Path) -> History {
        History { directory: directory.to_path_buf(), recordings: directory.join("recordings") }
    }

    pub fn recordings(&self) -> &Path {
        &self.recordings
    }

    fn open(&self) -> rusqlite::Result<Connection> {
        let database = Connection::open(self.directory.join(FILE))?;
        database.execute_batch(
            "PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS transcripts (
                id INTEGER PRIMARY KEY,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                body TEXT NOT NULL
             );",
        )?;
        let has_audio =
            database.prepare("SELECT 1 FROM pragma_table_info('transcripts') WHERE name = 'audio'")?.exists([])?;
        if !has_audio {
            database.execute_batch("ALTER TABLE transcripts ADD COLUMN audio TEXT")?;
        }
        Ok(database)
    }

    pub fn add(&self, body: &str, audio: Option<&str>) -> rusqlite::Result<()> {
        self.open()?.execute("INSERT INTO transcripts (body, audio) VALUES (?1, ?2)", params![body, audio])?;
        Ok(())
    }

    pub fn add_recording(&self, body: &str, mut audio: PendingRecording) -> Result<(), Box<dyn std::error::Error>> {
        let name = audio.move_to(&self.recordings)?;
        self.add(body, Some(&name))?;
        audio.keep();
        Ok(())
    }

    pub fn latest(&self) -> rusqlite::Result<Option<String>> {
        if !self.directory.join(FILE).exists() {
            return Ok(None);
        }
        self.open()?.query_row("SELECT body FROM transcripts ORDER BY id DESC LIMIT 1", [], |row| row.get(0)).optional()
    }

    /// Every transcript, newest first.
    pub fn transcripts(&self) -> rusqlite::Result<Vec<Transcript>> {
        if !self.directory.join(FILE).exists() {
            return Ok(Vec::new());
        }
        let database = self.open()?;
        let mut query = database.prepare("SELECT id, created_at, body FROM transcripts ORDER BY id DESC")?;
        let rows = query
            .query_map([], |row| Ok(Transcript { id: row.get(0)?, created_at: row.get(1)?, body: row.get(2)? }))?;
        rows.collect()
    }

    /// The stored recording for a transcript, or None when it was never kept or has expired.
    pub fn recording(&self, id: i64) -> rusqlite::Result<Option<PathBuf>> {
        let name: Option<Option<String>> =
            self.open()?.query_row("SELECT audio FROM transcripts WHERE id = ?1", [id], |row| row.get(0)).optional()?;
        Ok(name.flatten().map(|name| self.recordings.join(name)).filter(|path| path.is_file()))
    }

    /// Replace a transcript's text. Returns false when the entry no longer exists.
    pub fn update(&self, id: i64, body: &str) -> rusqlite::Result<bool> {
        Ok(self.open()?.execute("UPDATE transcripts SET body = ?1 WHERE id = ?2", params![body, id])? > 0)
    }

    pub fn delete(&self, id: i64) -> rusqlite::Result<()> {
        let audio = self.recording(id)?;
        self.open()?.execute("DELETE FROM transcripts WHERE id = ?1", [id])?;
        if let Some(audio) = audio {
            recordings::remove(&audio);
        }
        Ok(())
    }

    pub fn clear(&self) -> rusqlite::Result<()> {
        self.open()?.execute("DELETE FROM transcripts", [])?;
        if let Ok(entries) = fs::read_dir(&self.recordings) {
            for entry in entries.flatten() {
                if entry.path().extension().is_some_and(|extension| extension == "wav") {
                    recordings::remove(&entry.path());
                }
            }
        }
        Ok(())
    }
}
