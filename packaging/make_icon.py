"""Render the in-code app icon to an .ico file for the executable."""
import sys

from PySide6.QtWidgets import QApplication

from local_dictation.ui import app_icon

app = QApplication([])
if not app_icon().pixmap(256, 256).save(sys.argv[1], "ICO"):
    raise SystemExit("Could not write icon")
