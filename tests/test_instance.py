import subprocess
import sys
import time
import unittest
import uuid

from PySide6.QtCore import QCoreApplication

from local_dictation.__main__ import code_version, is_newer, quit_running_session

# A stand-in session in its own process: it answers one connection the way show_running_instance() does,
# then stays alive briefly so the caller has to wait for it to exit.
SESSION = r"""
import os, sys, time
from PySide6.QtCore import QCoreApplication
from PySide6.QtNetwork import QLocalServer
app = QCoreApplication([])
name, reply = sys.argv[1], sys.argv[2].replace("{pid}", str(os.getpid())).encode()
server = QLocalServer()
assert server.listen(name)
print("ready", flush=True)
if server.waitForNewConnection(5000)[0]:
    connection = server.nextPendingConnection()
    connection.waitForReadyRead(2000)
    print(bytes(connection.readAll()).decode(), flush=True)
    connection.write(reply)
    connection.waitForBytesWritten(1000)
    connection.disconnectFromServer()
server.close()
time.sleep(float(sys.argv[3]))
"""


class VersionTests(unittest.TestCase):
    def test_only_newer_code_replaces_the_session(self):
        self.assertTrue(is_newer(b"200:bbbb", b"100:aaaa"))
        self.assertFalse(is_newer(b"100:aaaa", b"200:bbbb"))  # stale exe or launcher: show the running one
        self.assertFalse(is_newer(b"200:aaaa", b"200:aaaa"))
        self.assertFalse(is_newer(b"0123456789abcdef", b"100:aaaa"))  # old protocol
        self.assertFalse(is_newer(b"", b"100:aaaa"))

    def test_source_version_has_a_timestamp(self):
        stamp, fingerprint = code_version().split(b":")
        self.assertGreater(int(stamp), 0)
        self.assertEqual(len(fingerprint), 16)


class QuitTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QCoreApplication.instance() or QCoreApplication([])

    def start_session(self, reply, linger=0.0):
        name = f"LocalDictationTest-{uuid.uuid4()}"
        session = subprocess.Popen([sys.executable, "-c", SESSION, name, reply, str(linger)],
                                   stdout=subprocess.PIPE, text=True)
        self.addCleanup(session.kill)
        self.assertEqual(session.stdout.readline().strip(), "ready")
        return name, session

    def test_nothing_running(self):
        self.assertEqual(quit_running_session(f"LocalDictationTest-{uuid.uuid4()}"), 0)

    def test_waits_for_the_session_process_to_exit(self):
        name, session = self.start_session("quit:{pid}", linger=1.5)
        started = time.monotonic()
        self.assertEqual(quit_running_session(name), 2)
        # Returned only after the session's interpreter ended (a venv python.exe is a launcher with its own pid).
        self.assertGreaterEqual(time.monotonic() - started, 1.4)
        self.assertEqual(session.stdout.readline().strip(), "quit")

    def test_busy_session_is_left_running(self):
        name, session = self.start_session("busy", linger=0.5)
        self.assertEqual(quit_running_session(name), 1)


if __name__ == "__main__":
    unittest.main()
