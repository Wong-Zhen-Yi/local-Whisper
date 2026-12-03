import ctypes
import hashlib
import logging
import os
import sqlite3
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from logging.handlers import RotatingFileHandler
from pathlib import Path

from PySide6.QtCore import QMimeData, QObject, QTimer, Signal
from PySide6.QtGui import QCursor
from PySide6.QtNetwork import QLocalServer, QLocalSocket
from PySide6.QtWidgets import QApplication, QMenu, QMessageBox, QSystemTrayIcon

from . import recordings, remote, storage, windows
from .audio import Capture, microphones
from .storage import APP_DIR, MODEL_SIZES, MODELS, Store
from .transcription import Transcriber
from .ui import STYLES, Indicator, Window, app_icon

LOG = logging.getLogger(__name__)


class Dictation(QObject):
    model_finished = Signal(object)
    capture_finished = Signal(object, object)
    transcription_finished = Signal(object)
    workers_found = Signal(object)
    link_typed = Signal(int, str)
    fallback_loaded = Signal(object)
    retranscribed = Signal(object)

    def __init__(self, app, store):
        super().__init__()
        self.app = app
        self.store = store
        self.settings = store.load_settings()
        self.worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="whisper")
        self.engine = Transcriber(store.directory / "models")
        self.phase = "loading"
        self.capture = None
        self.cancelled = threading.Event()
        self.mode = None
        self.hold_action = None
        self.target = None
        self.backend = None
        self.latest = ""
        self.record_started = 0.0
        self.closing = False
        self.pending_paste = None
        self.typing_delivery = None
        self.typer = windows.TextTyper(self.on_typed, self)
        self.overlay_screen = None
        self.source_settings = self.settings
        self.workers = []
        self.workers_checked = False
        self.remote_backend = None
        self.pending_audio = None
        self.link_typing = False
        self.link_job = 0
        self.fallback_error = False
        self.lookup = ThreadPoolExecutor(max_workers=1, thread_name_prefix="computer-link")
        # Typing gets its own thread so it never waits behind a slow worker lookup.
        self.link_typist = ThreadPoolExecutor(max_workers=1, thread_name_prefix="computer-link-type")
        try:
            recordings.purge(store.recordings)
        except OSError:
            LOG.exception("Could not remove expired recordings.")

        self.window = Window()
        self.overlay = Indicator()
        self.timer = QTimer(self)
        self.timer.setInterval(30)
        self.timer.timeout.connect(self.tick)
        self.notice_timer = QTimer(self)
        self.notice_timer.setSingleShot(True)
        self.notice_timer.timeout.connect(self.overlay.hide)
        self.gpu_memory = windows.GpuMemory()
        self.usage_timer = QTimer(self)
        self.usage_timer.setInterval(2000)
        self.usage_timer.timeout.connect(self.show_usage)
        self.usage_timer.start()
        self.worker_timer = QTimer(self)
        self.worker_timer.setInterval(60_000)
        self.worker_timer.timeout.connect(self.check_workers)
        self.tray = QSystemTrayIcon(app.windowIcon(), self)
        self.tray.setToolTip("Local Dictation")
        self.tray_menu = QMenu(self.window)
        self.tray_menu.addAction("Open Local Dictation", self.window.restore)
        self.tray_copy = self.tray_menu.addAction("Copy latest transcript", lambda: self.copy(self.latest))
        self.tray_menu.addSeparator()
        self.tray_menu.addAction("Quit", app.quit)
        self.tray.setContextMenu(self.tray_menu)
        self.tray.activated.connect(self.open_from_tray)
        if self.tray.isSystemTrayAvailable():
            self.window.can_hide = True
            self.tray.show()
        app.setQuitOnLastWindowClosed(not self.window.can_hide)

        self.window.record_requested.connect(lambda: self.shortcut("button"))
        self.window.cancel_requested.connect(self.cancel)
        self.window.retry_requested.connect(self.load_model)
        self.window.copy_requested.connect(self.copy)
        self.window.preferences_requested.connect(self.apply_settings)
        self.window.vocabulary_requested.connect(self.save_vocabulary)
        self.window.delete_requested.connect(self.delete_transcript)
        self.window.clear_requested.connect(self.clear_history)
        self.window.retranscribe_requested.connect(self.retranscribe)
        self.workers_found.connect(self.on_workers_found)
        self.link_typed.connect(self.on_link_typed)
        self.fallback_loaded.connect(self.on_fallback_loaded)
        self.retranscribed.connect(self.on_retranscribed)
        self.model_finished.connect(self.on_model_loaded)
        self.capture_finished.connect(self.on_recorded)
        self.transcription_finished.connect(self.on_transcribed)
        self.window.load_options(self.settings, self.input_options())
        rows = self.refresh_history()
        self.set_latest(rows[0][2] if rows and self.settings.keep_history else "")

        self.hotkeys = windows.Hotkeys(self.shortcut)
        app.installNativeEventFilter(self.hotkeys)
        issues = self.install_shortcuts(self.settings)
        self.show_shortcuts()
        if issues:
            self.window.show_feedback(" ".join(issues), error=True, settings=True)
        app.aboutToQuit.connect(self.shutdown)
        self.window.show()
        if self.settings.worker_pc:
            # Ready at once: dictation goes to a worker PC, and only a missing worker loads Whisper here.
            self.set_phase("ready")
            self.check_workers()
        else:
            QTimer.singleShot(0, self.load_model)

    def input_options(self):
        try:
            return microphones()
        except Exception:
            LOG.exception("Could not list audio inputs.")
            return []

    def open_from_tray(self, reason):
        if reason in (QSystemTrayIcon.ActivationReason.Trigger, QSystemTrayIcon.ActivationReason.DoubleClick):
            self.window.restore()

    def show_shortcuts(self):
        active = self.hotkeys.active_actions
        self.window.show_shortcuts(self.settings.hold if "hold" in active else "",
                                   self.settings.toggle if "toggle" in active else "",
                                   "hold_ctrl_windows" in active)

    def install_shortcuts(self, settings):
        return self.hotkeys.install(settings.hold, settings.toggle, settings.ctrl_windows_hold)

    def set_latest(self, text):
        self.latest = text
        self.window.show_latest(text)
        self.tray_copy.setEnabled(bool(text))

    def refresh_history(self):
        try:
            rows = self.store.transcripts()
            self.window.show_history(rows)
            return rows
        except sqlite3.Error:
            LOG.exception("Could not read local history.")
            self.window.show_feedback("Local history could not be opened.", error=True)
            self.window.show_history([])
            return []

    def check_workers(self):
        if not self.settings.worker_pc:
            self.worker_timer.stop()
            return
        self.worker_timer.start()
        self.lookup.submit(remote.workers).add_done_callback(self.workers_found.emit)

    def on_workers_found(self, work):
        try:
            self.workers = work.result()
        except Exception:
            LOG.exception("Worker PC lookup failed.")
            self.workers = []
        self.workers_checked = True
        if not self.settings.worker_pc:
            self.workers = []
        elif not self.workers and self.engine.model is None and not self.closing and not self.fallback_error:
            # No worker PC answered, so this PC is the fallback. Load Whisper in the background.
            self.preload_local()
        if self.phase in {"ready", "model_error"}:
            self.set_phase(self.phase)

    def preload_local(self):
        self.worker.submit(self.engine.load, self.settings.model, self.settings.device).add_done_callback(
            self.fallback_loaded.emit)

    def on_fallback_loaded(self, work):
        try:
            self.backend = work.result()
            self.fallback_error = False
        except Exception:
            LOG.exception("Local Whisper fallback could not load.")
            # Don't retry every minute; Settings changes or Retry try again.
            self.fallback_error = True
            if not self.workers and self.phase == "ready":
                self.window.show_feedback("No worker PC was found, and Whisper couldn’t load on this PC. Check "
                                          "your connection or Computer Link, or choose another model in Settings.",
                                          error=True)
        if self.phase in {"ready", "model_error"}:
            self.set_phase(self.phase)

    def route(self, audio, recording, settings, canceled):
        """Transcribe on a worker PC when one is available, otherwise on this PC. Returns (text, backend)."""
        if settings.worker_pc and audio is not None:
            for device in list(self.workers):
                try:
                    text = remote.transcribe(device, audio, settings, canceled)
                    self.remote_backend = device
                    return text, f"{device} via Computer Link"
                except remote.RemoteError as error:
                    if canceled.is_set():
                        return "", self.backend
                    LOG.warning("Worker PC %s failed: %s. Trying the next option.", device, error)
        self.remote_backend = None
        return self.engine.transcribe(recording, settings, canceled)

    def load_model(self):
        self.fallback_error = False
        self.backend = None
        self.set_phase("loading")
        self.worker.submit(self.engine.load, self.settings.model, self.settings.device).add_done_callback(
            self.model_finished.emit)

    def on_model_loaded(self, work):
        try:
            self.backend = work.result()
        except Exception:
            LOG.exception("Local Whisper model setup failed.")
            self.set_phase("model_error")
        else:
            self.set_phase("ready")

    def set_phase(self, phase):
        self.phase = phase
        model = MODELS[self.settings.model]
        stop_instructions = {
            "hold": "Release the shortcut to finish. Press Esc to cancel.",
            "toggle": "Use the same shortcut to finish. Press Esc to cancel.",
            "button": "Click stop when you’re done speaking.",
        }
        title, details = {
            "loading": ("Getting Whisper ready", "The first run for each model downloads it to this PC."),
            "ready": ("Ready to dictate", "Put your cursor where you want the text, then use a shortcut below."),
            "recording": ("Listening", stop_instructions.get(self.mode, "")),
            "processing": ("Transcribing", f"Whisper is turning your recording into text on {self.where()}."),
            "model_error": (
                "Whisper couldn’t start",
                "Check your connection, or try a different model or processing device in Settings.",
            ),
        }[phase]
        status = f"{model} · {self.where(True)}"
        self.window.show_state(phase, title, details, status)
        self.show_usage()
        self.tray.setToolTip(f"Local Dictation · {title}")
        if phase in {"loading", "recording", "processing"}:
            self.timer.start()
        else:
            self.timer.stop()
            self.overlay.hide()
            self.window.wave.advance(phase, 0)

    def where(self, status=False):
        """Where the next dictation will be transcribed, for status text."""
        if self.settings.worker_pc and self.workers:
            return f"{self.workers[0]} via Computer Link" if status else self.workers[0]
        if self.settings.worker_pc and not self.workers_checked:
            return "Looking for a worker PC…" if status else "a worker PC or this PC"
        return (self.backend or "this PC") if status else "this PC"

    def show_usage(self):
        if not self.window.isVisible():
            return
        loaded = self.engine.settings_key[0] if self.engine.settings_key else self.settings.model
        model = f"{MODELS[loaded]} ({MODEL_SIZES[loaded]} download)"
        if self.phase == "loading":
            device = "Loading…"
        elif self.phase == "model_error" or not self.engine.device:
            device = "Not loaded"
        else:
            device = f"{self.engine.device} ({self.engine.precision})"
        ram = windows.process_memory()
        gpu = self.gpu_memory.read() if self.engine.device == "NVIDIA GPU" else None
        if not self.settings.worker_pc:
            worker = "Off (this PC transcribes)"
        elif self.workers:
            worker = ", ".join(self.workers)
        else:
            worker = "Looking…" if not self.workers_checked else "None found; this PC is the fallback"
        self.window.show_usage({
            "worker": worker,
            "model": model,
            "device": device,
            "ram": readable_size(ram) if ram else "Unavailable",
            "gpu": (readable_size(gpu) if gpu is not None else "Unavailable") if self.engine.device == "NVIDIA GPU"
            else "Not used",
        })

    def shortcut(self, mode):
        if mode == "cancel_ctrl_windows":
            if self.hold_action == "hold_ctrl_windows":
                self.cancel()
            return
        if mode == "cancel":
            self.cancel()
            return
        if self.phase == "ready":
            if mode not in {"hold", "hold_ctrl_windows"} or self.hotkeys.hold_down(mode, self.settings.hold):
                self.start_recording(mode)
        elif self.phase == "recording" and (mode == "button" or mode == self.mode == "toggle"):
            self.stop_recording()

    def start_recording(self, mode):
        self.notice_timer.stop()
        self.overlay.hide()
        self.hold_action = mode if mode in {"hold", "hold_ctrl_windows"} else None
        self.mode = "hold" if self.hold_action else mode
        candidate = windows.focus_target() if mode != "button" else None
        self.target = candidate if candidate and candidate[2] != os.getpid() else None
        self.overlay_screen = self.app.screenAt(QCursor.pos()) or self.app.primaryScreen()
        self.source_settings = self.settings
        self.cancelled = threading.Event()
        self.record_started = time.monotonic()
        self.hotkeys.enable_cancel()
        self.window.show_feedback("")
        self.set_phase("recording")
        self.capture = Capture(self.source_settings.microphone, self.capture_finished.emit)

    def stop_recording(self):
        if self.capture is not None:
            self.capture.stop()
        self.set_phase("processing")

    def cancel(self):
        if self.phase not in {"recording", "processing"} or self.cancelled.is_set():
            return
        self.cancelled.set()
        if self.capture is not None:
            self.capture.stop()
        if self.pending_paste is not None:
            self.pending_paste = None
            self.finish("Dictation canceled.")
        elif self.typing_delivery is not None:
            self.typer.stop()
            self.on_typed("canceled")
        else:
            self.window.show_feedback("Canceling dictation…")

    def tick(self):
        if (self.phase == "recording" and self.hold_action
                and not self.hotkeys.hold_down(self.hold_action, self.settings.hold)):
            self.stop_recording()
        level = self.capture.level if self.capture and self.phase == "recording" else 0
        if self.window.isVisible():
            self.window.wave.advance(self.phase, level)
        if (self.phase in {"recording", "processing"} and self.mode != "button" and self.source_settings.show_indicator
                and self.overlay_screen is not None):
            if self.cancelled.is_set():
                title = "Canceling…"
            elif self.phase == "processing":
                title = "Typing…" if self.typing_delivery is not None else "Transcribing…"
            else:
                seconds = int(time.monotonic() - self.record_started)
                title = f"Listening · {seconds // 60:02d}:{seconds % 60:02d}"
            self.overlay.update_status(title, self.phase, level, self.overlay_screen)

    def on_recorded(self, recording, error):
        self.capture = None
        if self.cancelled.is_set() or self.closing:
            if recording:
                recording.stream.close()
            self.finish("Dictation canceled.")
        elif error:
            LOG.error("Microphone capture failed: %s", error)
            self.finish(str(error), error=True)
        elif recording.seconds < 0.28:
            recording.stream.close()
            self.finish("No speech captured. Try holding the shortcut a little longer.", notice="No speech captured")
        else:
            self.worker.submit(self.transcribe_recording, recording).add_done_callback(self.transcription_finished.emit)

    def transcribe_recording(self, recording):
        with recording.stream:
            try:
                audio = recordings.save(recording, self.store.recordings)
            except OSError:
                LOG.exception("Could not store the recording. Transcribing on this PC.")
                audio = None
            try:
                transcript, backend = self.route(audio, recording, self.source_settings, self.cancelled)
            except BaseException:
                self.discard_audio(audio.name if audio else None)
                raise
            return transcript, backend, audio.name if audio else None

    def discard_audio(self, name):
        """Delete a recording that no history entry will point to, so the user is never left with orphans."""
        if name:
            storage.remove_recording(self.store.recordings / name)

    def on_transcribed(self, work):
        if self.cancelled.is_set() or self.closing:
            if not work.exception():
                self.discard_audio(work.result()[2])
            self.finish("Dictation canceled.")
            return
        try:
            transcript, self.backend, self.pending_audio = work.result()
        except Exception:
            LOG.exception("Local transcription failed.")
            self.finish("Transcription failed. Try again, or select CPU in Settings.", error=True)
            return
        if not transcript:
            self.discard_audio(self.pending_audio)
            self.finish("No speech detected. Check the microphone and try again.", notice="No speech detected")
            return
        self.pending_paste = (transcript, time.monotonic() + 0.8)
        self.deliver()

    def deliver(self):
        if self.pending_paste is None:
            return
        transcript, deadline = self.pending_paste
        eligible = self.source_settings.auto_paste and self.target is not None and windows.focus_target() == self.target
        if eligible and windows.modifiers_down() and time.monotonic() < deadline:
            QTimer.singleShot(30, self.deliver)
            return
        self.pending_paste = None
        copied = self.copy_to_clipboard(transcript)
        if eligible and windows.is_computer_link(self.target):
            # Typed on the far side of the focused Computer Link session; paste is the fallback.
            self.typing_delivery = (transcript, copied)
            self.link_typing = True
            self.link_job += 1
            job = self.link_job
            self.window.show_state("processing", "Typing in Computer Link", "Keep the session window focused. "
                                   "Press Esc to stop.", f"{MODELS[self.settings.model]} · {self.backend}")
            self.link_typist.submit(remote.type_text, transcript, self.cancelled).add_done_callback(
                lambda work: self.link_typed.emit(job, str(work.exception()) if work.exception() else work.result()))
            return
        if eligible and self.source_settings.remote_typing:
            self.typing_delivery = (transcript, copied)
            self.window.show_state("processing", "Typing transcript", "Keep the text field focused. Press Esc to stop.",
                                   f"{MODELS[self.settings.model]} · {self.backend}")
            self.typer.start(self.target, transcript)
            return
        inserted = copied and eligible and windows.paste(self.target)
        self.complete_delivery(transcript, copied, inserted)

    def on_link_typed(self, job, error):
        if job != self.link_job or not self.link_typing or self.typing_delivery is None:
            return
        self.link_typing = False
        transcript, copied = self.typing_delivery
        self.typing_delivery = None
        if not error:
            self.complete_delivery(transcript, copied, True, linked=True)
            return
        LOG.warning("Computer Link typing failed: %s. Pasting instead.", error)
        eligible = self.target is not None and windows.focus_target() == self.target
        self.complete_delivery(transcript, copied, copied and eligible and windows.paste(self.target))

    def on_typed(self, error):
        if self.typing_delivery is None:
            return
        self.link_typing = False
        transcript, copied = self.typing_delivery
        self.typing_delivery = None
        self.complete_delivery(transcript, copied, not error, error)

    def complete_delivery(self, transcript, copied, inserted, typing_error="", linked=False):
        saved = True
        self.set_latest(transcript)
        if self.source_settings.keep_history:
            try:
                self.store.add_transcript(transcript, self.pending_audio)
                self.refresh_history()
            except sqlite3.Error:
                LOG.exception("Could not save transcript history.")
                saved = False
                self.discard_audio(self.pending_audio)
        else:
            # With history off, the recording was only needed to reach the worker PC.
            self.discard_audio(self.pending_audio)
        self.pending_audio = None
        typed = self.source_settings.remote_typing
        message = ("Typed in the Computer Link session." if linked else "Text sent as keyboard input." if typed
                   else "Paste sent to the active app.") if inserted else "Copied to clipboard. Press Ctrl + V to paste."
        if not copied:
            message = (message + " The clipboard was busy." if inserted else
                       "The clipboard was busy. Use Copy next to Latest transcript to try again.")
        if typing_error:
            message = {
                "unsupported": "This transcript contains characters that cannot be typed with the current keyboard layout.",
                "focus": "Typing stopped because the focused app changed.",
                "modifiers": "Typing stopped because a modifier key was pressed.",
                "layout": "Typing stopped because the keyboard layout or Caps Lock changed.",
                "input": "Windows could not send all keyboard input.",
                "canceled": "Typing canceled.",
            }[typing_error] + " The full transcript is available in Latest transcript."
            if typing_error != "unsupported":
                message += " Some text may already have been inserted; check before trying again."
        if not saved:
            message += " Local history could not save this transcript."
        notice = "Typing stopped" if typing_error else "" if inserted else "Copied · Ctrl + V" if copied else "Clipboard busy"
        self.finish(message, error=bool(typing_error) or not saved or not copied, notice=notice)

    def finish(self, message, error=False, notice=""):
        self.hotkeys.release("cancel")
        self.set_phase("ready")
        self.window.show_feedback(message, error=error)
        if notice and self.mode != "button" and self.source_settings.show_indicator and self.overlay_screen:
            self.overlay.update_status(notice, "ready", 0, self.overlay_screen)
            self.notice_timer.start(1600)

    def retranscribe(self, transcript_id):
        if self.phase != "ready":
            return
        try:
            audio = self.store.recording(transcript_id)
        except sqlite3.Error:
            LOG.exception("Could not read the stored recording.")
            audio = None
        if audio is None:
            self.window.show_feedback("No stored recording for this transcript. Recordings are kept for "
                                      f"{recordings.RETENTION_DAYS} days.", error=True)
            return
        self.mode = "button"
        self.source_settings = self.settings
        self.cancelled = threading.Event()
        self.hotkeys.enable_cancel()
        self.set_phase("processing")

        def run():
            recording = recordings.load(audio)
            with recording.stream:
                text, backend = self.route(audio, recording, self.source_settings, self.cancelled)
            return transcript_id, text, backend

        self.worker.submit(run).add_done_callback(self.retranscribed.emit)

    def on_retranscribed(self, work):
        if self.cancelled.is_set() or self.closing:
            self.finish("Re-transcription canceled.")
            return
        try:
            transcript_id, text, self.backend = work.result()
        except Exception:
            LOG.exception("Re-transcription failed.")
            self.finish("Re-transcription failed. Try again.", error=True)
            return
        if not text:
            self.finish("No speech detected in the stored recording.", error=True)
            return
        try:
            updated = self.store.update_transcript(transcript_id, text)
            self.refresh_history()
        except sqlite3.Error:
            LOG.exception("Could not save the new transcript.")
            self.finish("The new transcript could not be saved to history.", error=True)
            return
        self.set_latest(text)
        if updated:
            self.finish(f"Transcribed again on {self.backend}. The history entry was updated.")
        else:
            self.finish(f"Transcribed again on {self.backend}. The history entry was deleted meanwhile, so the "
                        "text is only in Latest transcript.")

    def copy(self, text):
        if text:
            copied = self.copy_to_clipboard(text)
            self.window.show_feedback("Copied to clipboard." if copied else "The clipboard was busy. Try again.",
                                      error=not copied)

    def copy_to_clipboard(self, text):
        clipboard = self.app.clipboard()
        data = QMimeData()
        data.setText(text)
        data.setData('application/x-qt-windows-mime;value="ExcludeClipboardContentFromMonitorProcessing"', b"\0")
        clipboard.setMimeData(data)
        return clipboard.ownsClipboard() and clipboard.text() == text

    def apply_settings(self, values):
        if self.phase not in {"ready", "model_error"}:
            return
        updated = replace(self.settings, **values)
        if updated.hold and updated.hold == updated.toggle:
            self.window.show_feedback("Choose different shortcuts for hold to talk and hands-free.", True, True)
            return
        previous = self.settings
        hotkeys_changed = any(getattr(updated, key) != getattr(previous, key)
                              for key in ("hold", "toggle", "ctrl_windows_hold"))
        if hotkeys_changed:
            issues = self.install_shortcuts(updated)
            if issues:
                self.install_shortcuts(previous)
                self.show_shortcuts()
                self.window.show_feedback(" ".join(issues), True, True)
                return
        try:
            self.store.save_settings(updated)
        except OSError:
            LOG.exception("Could not save preferences.")
            if hotkeys_changed:
                self.install_shortcuts(previous)
            self.show_shortcuts()
            self.window.show_feedback("Settings could not be saved.", True, True)
            return
        self.settings = updated
        self.show_shortcuts()
        self.window.show_feedback("Settings saved.", settings=True)
        if previous.worker_pc != updated.worker_pc:
            self.workers = []
            self.check_workers()
        if self.settings.worker_pc and self.phase != "model_error":
            # A worker PC transcribes; the local model reloads lazily only if it is needed as the fallback.
            if (previous.model, previous.device) != (updated.model, updated.device):
                self.fallback_error = False
                if self.engine.model is not None or not self.workers:
                    self.preload_local()
        elif (previous.model, previous.device) != (updated.model, updated.device) or self.phase == "model_error" \
                or (previous.worker_pc and self.engine.model is None):
            self.load_model()

    def save_vocabulary(self, vocabulary):
        updated = replace(self.settings, vocabulary=vocabulary)
        try:
            self.store.save_settings(updated)
        except OSError:
            LOG.exception("Could not save the dictionary.")
            self.window.dictionary_status.setText("Dictionary could not be saved.")
            return
        self.settings = updated
        self.window.dictionary_status.setText("Dictionary saved.")

    def delete_transcript(self, transcript_id):
        try:
            self.store.delete_transcript(transcript_id)
            rows = self.refresh_history()
            self.set_latest(rows[0][2] if rows else "")
        except sqlite3.Error:
            LOG.exception("Could not delete the transcript.")
            QMessageBox.warning(self.window, "History", "Couldn’t delete the selected transcript.")

    def clear_history(self):
        answer = QMessageBox.question(self.window, "Clear history?", "Delete all saved transcripts from this PC?",
                                      QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No,
                                      QMessageBox.StandardButton.No)
        if answer == QMessageBox.StandardButton.Yes:
            try:
                self.store.clear_history()
                self.refresh_history()
                self.set_latest("")
            except sqlite3.Error:
                LOG.exception("Could not clear history.")
                QMessageBox.warning(self.window, "History", "Couldn’t clear local history.")

    def shutdown(self):
        self.closing = True
        self.cancelled.set()
        self.timer.stop()
        self.notice_timer.stop()
        self.usage_timer.stop()
        self.gpu_memory.close()
        self.typer.stop()
        self.typing_delivery = None
        self.overlay.hide()
        if self.capture is not None:
            self.capture.stop()
        self.app.removeNativeEventFilter(self.hotkeys)
        self.hotkeys.close()
        self.tray.hide()
        self.worker_timer.stop()
        self.worker.shutdown(wait=False, cancel_futures=True)
        self.lookup.shutdown(wait=False, cancel_futures=True)
        self.link_typist.shutdown(wait=False, cancel_futures=True)


def readable_size(size):
    return f"{size / 2 ** 30:.1f} GB" if size >= 2 ** 30 else f"{size / 2 ** 20:.0f} MB"


def code_version():
    """Identify this build as b"<modified time ns>:<fingerprint>" so launches can tell which code is newer.

    The exe and the source launcher both share one session. Only a launch with newer code replaces the running
    one; an older build (a stale shortcut or the source launcher left behind after a rebuild) just shows it.
    """
    digest = hashlib.sha256()
    if getattr(sys, "frozen", False):
        # A packaged build has no source files; a rebuilt executable gets a new size or timestamp.
        executable = Path(sys.executable).resolve()
        stat = executable.stat()
        digest.update(f"{executable}|{stat.st_size}|{stat.st_mtime_ns}".encode())
        return f"{stat.st_mtime_ns}:{digest.hexdigest()[:16]}".encode()
    package = Path(__file__).resolve().parent
    newest = 0
    for path in [*sorted(package.glob("*.py")), package.parent / "uv.lock"]:
        try:
            digest.update(path.name.encode())
            digest.update(path.read_bytes())
            newest = max(newest, path.stat().st_mtime_ns)
        except OSError:
            pass
    return f"{newest}:{digest.hexdigest()[:16]}".encode()


def is_newer(other, version):
    """True when another launch's code_version() is newer than ours. Unrecognised messages count as older."""
    try:
        theirs, ours = int(other.split(b":", 1)[0]), int(version.split(b":", 1)[0])
    except ValueError:
        return False
    return other != version and theirs > ours


def quit_running_session(name):
    """Close the running session (build_exe.cmd uses this before replacing the exe). Exit code 0: none was
    running, 2: it closed, 1: it's busy or didn't close."""
    instance = QLocalSocket()
    instance.connectToServer(name)
    if not instance.waitForConnected(250):
        return 0
    instance.write(b"quit")
    instance.waitForBytesWritten(500)
    reply = bytes(instance.readAll()) if instance.bytesAvailable() or instance.waitForReadyRead(1500) else b""
    instance.disconnectFromServer()
    if reply == b"busy":
        print("Local Dictation is recording or transcribing. Finish the dictation, then try again.")
        return 1
    pid = int(reply.split(b":", 1)[1]) if reply.startswith(b"quit:") else 0
    if pid:
        # Wait for the process itself, so its files are unlocked before they're replaced.
        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
        if handle:
            finished = kernel32.WaitForSingleObject(handle, 20000) == 0
            kernel32.CloseHandle(handle)
            if not finished:
                print("Local Dictation didn't close. Quit it from the tray icon, then try again.")
                return 1
    else:
        # An older session that doesn't know "quit" treats it as an update and closes; wait for its listener.
        deadline = time.monotonic() + 20
        while True:
            probe = QLocalSocket()
            probe.connectToServer(name)
            if not probe.waitForConnected(250):
                break
            probe.disconnectFromServer()
            if time.monotonic() > deadline:
                print("Local Dictation didn't close. Quit it from the tray icon, then try again.")
                return 1
            time.sleep(0.25)
        time.sleep(2)
    return 2


def main():
    ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID("LocalDictation.Windows")
    app = QApplication(sys.argv)
    app.setApplicationName("Local Dictation")
    app.setStyle("Fusion")
    app.setStyleSheet(STYLES)
    app.setWindowIcon(app_icon())

    version = code_version()
    name = f"LocalDictation-{os.environ.get('USERNAME', 'Windows')}"
    if "--quit" in sys.argv[1:]:
        return quit_running_session(name)
    instance = QLocalSocket()
    instance.connectToServer(name)
    if instance.waitForConnected(250):
        instance.write(version)
        instance.waitForBytesWritten(500)
        reply = bytes(instance.readAll()) if instance.bytesAvailable() or instance.waitForReadyRead(1500) else b""
        instance.disconnectFromServer()
        if reply == b"busy":
            QMessageBox.information(None, "Local Dictation", "An update is ready. Finish the current dictation, "
                                    "then open Local Dictation again to load it.")
        if reply != b"restart":
            return 0

    # An older session is shutting down for this update; take over once its listener closes.
    server = QLocalServer()
    server.setSocketOptions(QLocalServer.SocketOption.UserAccessOption)
    deadline = time.monotonic() + 20
    while not server.listen(name):
        if time.monotonic() > deadline:
            QMessageBox.warning(None, "Local Dictation", "The existing Local Dictation session could not be opened.")
            return 1
        time.sleep(0.25)

    try:
        store = Store()
        handler = RotatingFileHandler(APP_DIR / "application.log", maxBytes=250_000, backupCount=1, encoding="utf-8")
        logging.basicConfig(level=logging.WARNING, handlers=[handler], format="%(asctime)s %(levelname)s %(message)s")
        controller = Dictation(app, store)
    except Exception as error:
        LOG.exception("Local Dictation startup failed.")
        QMessageBox.critical(None, "Local Dictation", f"Couldn’t start the app.\n\n{error}")
        return 1

    def show_running_instance():
        restart = False
        while server.hasPendingConnections():
            connection = server.nextPendingConnection()
            ready = connection.bytesAvailable() or connection.waitForReadyRead(500)
            other = bytes(connection.readAll()) if ready else b""
            reply = b"show"
            if other == b"quit" or is_newer(other, version):
                busy = controller.phase in {"recording", "processing"} or controller.typing_delivery is not None
                if busy:
                    reply = b"busy"
                elif other == b"quit":
                    reply = f"quit:{os.getpid()}".encode()
                else:
                    reply = b"restart"
                restart = restart or not busy
            connection.write(reply)
            connection.waitForBytesWritten(500)
            connection.disconnectFromServer()
            connection.deleteLater()
        if restart:
            server.close()
            QTimer.singleShot(0, app.quit)
        else:
            controller.window.restore()

    server.newConnection.connect(show_running_instance)
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
