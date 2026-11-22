import json
import os
import sqlite3
from contextlib import closing
from dataclasses import asdict, dataclass, fields
from pathlib import Path

from . import DEFAULT_TOGGLE, MOUSE4

APP_DIR = Path(os.environ["LOCALAPPDATA"]) / "Local Dictation"
MODELS = {"base": "Base", "small": "Small", "turbo": "Turbo"}
LANGUAGES = {"": "Auto-detect", "en": "English", "zh": "Chinese", "ms": "Malay", "ta": "Tamil",
             "ja": "Japanese", "ko": "Korean", "es": "Spanish", "fr": "French", "de": "German",
             "id": "Indonesian", "hi": "Hindi", "vi": "Vietnamese", "th": "Thai", "pt": "Portuguese"}


@dataclass
class Settings:
    model: str = "small"
    language: str = ""
    device: str = "auto"
    microphone: str = ""
    hold: str = MOUSE4
    toggle: str = DEFAULT_TOGGLE
    ctrl_windows_hold: bool = True
    auto_paste: bool = True
    keep_history: bool = True
    clean_fillers: bool = True
    spoken_breaks: bool = False
    show_indicator: bool = True
    vocabulary: str = ""


class Store:
    def __init__(self, directory=APP_DIR):
        self.directory = directory
        self.directory.mkdir(parents=True, exist_ok=True)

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
        if result.language not in LANGUAGES:
            result.language = ""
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
        except sqlite3.Error:
            database.close()
            raise
        return database

    def add_transcript(self, body):
        with closing(self._database()) as database, database:
            database.execute("INSERT INTO transcripts (body) VALUES (?)", (body,))

    def transcripts(self):
        if not (self.directory / "history.sqlite3").exists():
            return []
        with closing(self._database()) as database:
            return database.execute("SELECT id, created_at, body FROM transcripts ORDER BY id DESC").fetchall()

    def delete_transcript(self, transcript_id):
        with closing(self._database()) as database, database:
            database.execute("DELETE FROM transcripts WHERE id = ?", (transcript_id,))

    def clear_history(self):
        with closing(self._database()) as database, database:
            database.execute("DELETE FROM transcripts")
