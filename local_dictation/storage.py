import json
import logging
import os
import sqlite3
from contextlib import closing
from dataclasses import asdict, dataclass, fields
from pathlib import Path

from . import DEFAULT_TOGGLE, MOUSE4

LOG = logging.getLogger(__name__)
APP_DIR = Path(os.environ.get("LOCALAPPDATA") or Path.home() / ".local" / "share") / "Local Dictation"
MODELS = {"base": "Base", "small": "Small"}
MODEL_SIZES = {"base": "148 MB", "small": "484 MB"}


@dataclass
class Settings:
    model: str = "small"
    device: str = "auto"
    microphone: str = ""
    hold: str = MOUSE4
    toggle: str = DEFAULT_TOGGLE
    ctrl_windows_hold: bool = True
    auto_paste: bool = True
    remote_typing: bool = False
    worker_pc: bool = True
    keep_history: bool = True
    clean_fillers: bool = True
    spoken_breaks: bool = False
    show_indicator: bool = True
    vocabulary: str = ""
    noise_reduction: bool = True
    auto_gain: bool = True


class Store:
    def __init__(self, directory=APP_DIR):
        self.directory = directory
        self.directory.mkdir(parents=True, exist_ok=True)
        self.recordings = self.directory / "recordings"

    def load_settings(self):
        try:
            values = json.loads((self.directory / "settings.json").read_text(encoding="utf-8"))
        except (FileNotFoundError, ValueError):
            return Settings()
        result = Settings()
        if isinstance(values, dict):
            for field in fields(result):
                value = values.get(field.name)
                if type(value) is type(getattr(result, field.name)):
                    setattr(result, field.name, value)
        if result.model not in MODELS:
            result.model = "small"
        if result.device not in {"auto", "cpu"}:
            result.device = "auto"
        if result.hold.count("+") > 1:
            result.hold = MOUSE4
        if result.toggle.count("+") > 1:
            result.toggle = DEFAULT_TOGGLE
        return result

    def save_settings(self, settings):
        target = self.directory / "settings.json"
        pending = target.with_suffix(".tmp")
        pending.write_text(json.dumps(asdict(settings), ensure_ascii=False, indent=2), encoding="utf-8")
        pending.replace(target)

    def _database(self):
        database = sqlite3.connect(self.directory / "history.sqlite3")
        try:
            database.execute("PRAGMA secure_delete = ON")
            database.execute("""CREATE TABLE IF NOT EXISTS transcripts (
                id INTEGER PRIMARY KEY,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                body TEXT NOT NULL
            )""")
            columns = {row[1] for row in database.execute("PRAGMA table_info(transcripts)")}
            if "audio" not in columns:
                database.execute("ALTER TABLE transcripts ADD COLUMN audio TEXT")
        except sqlite3.Error:
            database.close()
            raise
        return database

    def add_transcript(self, body, audio=None):
        with closing(self._database()) as database, database:
            database.execute("INSERT INTO transcripts (body, audio) VALUES (?, ?)", (body, audio))

    def transcripts(self):
        if not (self.directory / "history.sqlite3").exists():
            return []
        with closing(self._database()) as database:
            return database.execute("SELECT id, created_at, body FROM transcripts ORDER BY id DESC").fetchall()

    def recording(self, transcript_id):
        """The stored recording for a transcript, or None when it was never kept or has expired."""
        with closing(self._database()) as database:
            row = database.execute("SELECT audio FROM transcripts WHERE id = ?", (transcript_id,)).fetchone()
        path = self.recordings / row[0] if row and row[0] else None
        return path if path and path.is_file() else None

    def update_transcript(self, transcript_id, body):
        """Replace a transcript's text. Returns False when the entry no longer exists."""
        with closing(self._database()) as database, database:
            return database.execute("UPDATE transcripts SET body = ? WHERE id = ?", (body, transcript_id)).rowcount > 0

    def delete_transcript(self, transcript_id):
        audio = self.recording(transcript_id)
        with closing(self._database()) as database, database:
            database.execute("DELETE FROM transcripts WHERE id = ?", (transcript_id,))
        if audio is not None:
            remove_recording(audio)

    def clear_history(self):
        with closing(self._database()) as database, database:
            database.execute("DELETE FROM transcripts")
        for audio in self.recordings.glob("*.wav"):
            remove_recording(audio)


def remove_recording(path):
    """Delete a stored recording. A file Windows keeps open is left for the 30-day purge."""
    try:
        path.unlink(missing_ok=True)
    except OSError:
        LOG.warning("Could not delete the recording %s now; it expires with the others.", path.name)
