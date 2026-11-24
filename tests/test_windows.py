import ctypes
import unittest
from contextlib import ExitStack
from unittest.mock import patch

from PySide6.QtCore import QCoreApplication

from local_dictation import windows


class TextTyperTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QCoreApplication.instance() or QCoreApplication([])
        windows.user32.LoadKeyboardLayoutW.argtypes = [ctypes.c_wchar_p, ctypes.c_uint]
        windows.user32.LoadKeyboardLayoutW.restype = ctypes.c_void_p
        cls.layout = windows.user32.LoadKeyboardLayoutW("00000409", 0)
        if not cls.layout:
            raise RuntimeError("US keyboard layout unavailable")

    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        self.target = (100, 101, 102)
        self.focus = self.stack.enter_context(patch.object(windows, "focus_target", return_value=self.target))
        self.modifiers = self.stack.enter_context(patch.object(windows, "modifiers_down", return_value=False))
        self.stack.enter_context(patch.object(windows.user32, "GetWindowThreadProcessId", return_value=1))
        self.stack.enter_context(patch.object(windows.user32, "GetKeyboardLayout", return_value=self.layout))
        self.caps = self.stack.enter_context(patch.object(windows.user32, "GetKeyState", return_value=0))
        self.sent = []
        self.stack.enter_context(patch.object(windows.user32, "SendInput", side_effect=self.capture_input))
        self.results = []
        self.typer = windows.TextTyper(self.results.append)
        self.addCleanup(self.typer.stop)

    def capture_input(self, count, events, size):
        self.assertEqual(size, ctypes.sizeof(windows.Input))
        self.sent.append([(event.keyboard.virtual_key, event.keyboard.scan_code, event.keyboard.flags)
                          for event in events[:count]])
        return count

    def finish_typing(self):
        while self.typer.timer.isActive():
            self.typer.step()

    def test_successive_transcripts_send_current_text_without_paste(self):
        for text in ("Old words.", "Fresh speech: ABC xyz 123!? @#$%&*()_+-=[]{};:'\",./<>\\|`~\nNext line."):
            self.sent.clear()
            self.typer.start(self.target, text)
            self.finish_typing()
            self.assertEqual(self.results[-1], "")
            self.assertEqual(len(self.sent), len(text))
            # Every character is sent with physical scan codes. Ctrl and Alt
            # never appear, so neither clipboard paste nor app shortcuts run.
            self.assertTrue(all(scan and flags & windows.KEYEVENTF_SCANCODE
                                for batch in self.sent for _, scan, flags in batch))
            self.assertFalse(any(key in (0x11, 0x12, 0xA2, 0xA3, 0xA4, 0xA5)
                                 for batch in self.sent for key, _, _ in batch))
        newline = self.sent[-11]
        self.assertEqual([key for key, _, _ in newline], [0xA0, 0x0D, 0x0D, 0xA0])

    def test_caps_lock_preserves_case(self):
        self.caps.return_value = 1
        self.typer.start(self.target, "Aa!")
        self.finish_typing()
        self.assertEqual(self.results, [""])
        self.assertEqual([key for key, _, _ in self.sent[0]], [0x41, 0x41])
        self.assertEqual([key for key, _, _ in self.sent[1]], [0xA0, 0x41, 0x41, 0xA0])

    def test_unsupported_text_is_rejected_before_any_input(self):
        for text in ("Valid prefix \U0001f600", "Valid prefix\tmore", "Valid prefix é"):
            self.typer.start(self.target, text)
            self.assertEqual(self.results[-1], "unsupported")
            self.assertFalse(self.typer.timer.isActive())
            self.assertEqual(self.typer.events, [])
        self.assertEqual(self.sent, [])

    def test_focus_change_stops_mid_transcript(self):
        self.typer.start(self.target, "abc")
        self.typer.step()
        self.focus.return_value = (200, 201, 202)
        self.typer.step()
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(self.results, ["focus"])

    def test_modifier_stops_input(self):
        self.typer.start(self.target, "abc")
        self.modifiers.return_value = True
        self.typer.step()
        self.assertEqual(self.sent, [])
        self.assertEqual(self.results, ["modifiers"])

    def test_caps_change_stops_input(self):
        self.typer.start(self.target, "abc")
        self.caps.return_value = 1
        self.typer.step()
        self.assertEqual(self.sent, [])
        self.assertEqual(self.results, ["layout"])

    def test_cancel_stops_without_more_input(self):
        self.typer.start(self.target, "abc")
        self.typer.step()
        self.typer.stop()
        self.app.processEvents()
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(self.results, [])

    def test_partial_input_releases_our_held_keys(self):
        self.typer.start(self.target, "A")
        with patch.object(windows.user32, "SendInput", side_effect=[2, 2]) as send:
            self.typer.step()
        self.assertEqual(self.results, ["input"])
        cleanup = send.call_args_list[1].args[1]
        self.assertEqual([event.keyboard.virtual_key for event in cleanup], [0x41, 0xA0])
        self.assertTrue(all(event.keyboard.flags & windows.KEYEVENTF_KEYUP for event in cleanup))


if __name__ == "__main__":
    unittest.main()
