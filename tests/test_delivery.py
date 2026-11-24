import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from local_dictation import windows
from local_dictation.__main__ import Dictation
from local_dictation.storage import Settings


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        self.target = (100, 101, 102)
        self.settings = Settings(remote_typing=True)
        self.controller = SimpleNamespace(
            pending_paste=("New transcript.", time.monotonic() + 1),
            typing_delivery=None, target=self.target, settings=self.settings,
            source_settings=self.settings, backend="CPU", window=Mock(), typer=Mock(),
            copy_to_clipboard=Mock(return_value=True), complete_delivery=Mock(),
        )
        self.focus = patch.object(windows, "focus_target", return_value=self.target)
        self.modifiers = patch.object(windows, "modifiers_down", return_value=False)
        self.paste = patch.object(windows, "paste", return_value=True)
        self.focus.start()
        self.modifiers.start()
        self.paste_mock = self.paste.start()
        self.addCleanup(self.focus.stop)
        self.addCleanup(self.modifiers.stop)
        self.addCleanup(self.paste.stop)

    def test_remote_delivery_uses_new_transcript_and_never_pastes(self):
        Dictation.deliver(self.controller)
        self.controller.typer.start.assert_called_once_with(self.target, "New transcript.")
        self.paste_mock.assert_not_called()
        self.controller.complete_delivery.assert_not_called()
        Dictation.on_typed(self.controller, "")
        self.controller.complete_delivery.assert_called_once_with("New transcript.", True, True, "")
        self.assertIsNone(self.controller.typing_delivery)

    def test_typing_works_when_clipboard_is_busy(self):
        self.controller.copy_to_clipboard.return_value = False
        Dictation.deliver(self.controller)
        self.controller.typer.start.assert_called_once_with(self.target, "New transcript.")
        self.paste_mock.assert_not_called()

    def test_typing_failure_does_not_fall_back_to_paste(self):
        Dictation.deliver(self.controller)
        Dictation.on_typed(self.controller, "unsupported")
        self.paste_mock.assert_not_called()
        self.controller.complete_delivery.assert_called_once_with("New transcript.", True, False, "unsupported")

    def test_normal_mode_preserves_clipboard_paste(self):
        self.settings.remote_typing = False
        Dictation.deliver(self.controller)
        self.controller.typer.start.assert_not_called()
        self.paste_mock.assert_called_once_with(self.target)

    def test_focus_change_or_disabled_auto_paste_copies_only(self):
        self.controller.target = None
        Dictation.deliver(self.controller)
        self.controller.copy_to_clipboard.assert_called_once_with("New transcript.")
        self.controller.typer.start.assert_not_called()
        self.paste_mock.assert_not_called()

    def test_cancel_stops_typing_and_keeps_current_transcript(self):
        Dictation.deliver(self.controller)
        self.controller.phase = "processing"
        self.controller.cancelled = threading.Event()
        self.controller.capture = None
        self.controller.on_typed = lambda error: Dictation.on_typed(self.controller, error)
        Dictation.cancel(self.controller)
        self.controller.typer.stop.assert_called_once_with()
        self.controller.complete_delivery.assert_called_once_with("New transcript.", True, False, "canceled")


if __name__ == "__main__":
    unittest.main()
