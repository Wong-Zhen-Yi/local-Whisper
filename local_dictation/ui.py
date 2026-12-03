import math
from datetime import datetime

from PySide6.QtCore import QPointF, QRectF, Qt, Signal
from PySide6.QtGui import QColor, QIcon, QPainter, QPen, QPixmap
from PySide6.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFrame,
    QHBoxLayout,
    QLabel,
    QListWidget,
    QListWidgetItem,
    QMainWindow,
    QPlainTextEdit,
    QPushButton,
    QScrollArea,
    QSizePolicy,
    QStackedWidget,
    QVBoxLayout,
    QWidget,
)

from . import CTRL_WINDOWS, MOUSE4
from .storage import MODELS
from .windows import HOTKEYS

STYLES = """
QWidget { background: #11131c; color: #f1f1fa; font-family: 'Segoe UI'; font-size: 14px; }
QWidget#rail { background: #161824; border-right: 1px solid #292b3b; }
QWidget#panel { background: #1a1d2a; border: 1px solid #2e3144; border-radius: 14px; }
QWidget#studio { background: #20213a; border: 1px solid #38385c; border-radius: 18px; }
QWidget#indicator { background: #24243a; border: 1px solid #6662a0; border-radius: 14px; }
QLabel { background: transparent; }
QLabel#logo { font-size: 17px; font-weight: 650; }
QLabel#title { font-size: 36px; font-weight: 650; }
QLabel#heading { font-size: 19px; font-weight: 650; }
QLabel#studioHeading { font-size: 25px; font-weight: 650; }
QLabel#secondary { color: #aeb1c8; }
QLabel#shortcut { color: #dedbff; font-family: 'Cascadia Mono', Consolas; font-size: 13px; }
QLabel#status { background: #25243c; border: 1px solid #3c3a58; color: #d6d2ff;
                border-radius: 12px; padding: 6px 12px; font-size: 12px; font-weight: 650; }
QLabel#feedback { color: #cdc9f4; font-size: 13px; }
QLabel#feedback[error='true'] { color: #ffb4b4; }
QPushButton { background: #292d40; border: 1px solid #3a3e55; border-radius: 8px; padding: 9px 15px;
              font-weight: 600; }
QPushButton:hover { background: #373b55; }
QPushButton:pressed { background: #25283a; }
QPushButton:focus, QComboBox:focus, QPlainTextEdit:focus, QListWidget:focus { border-color: #a9a1ff; }
QPushButton:disabled { color: #888aa2; background: #232536; border-color: #292c40; }
QPushButton#primary { background: #b4acff; color: #191634; border: 1px solid #c5beff; padding: 10px 24px; }
QPushButton#primary:hover { background: #cec8ff; }
QPushButton#primary:pressed { background: #9e95ed; }
QPushButton#primary:disabled { background: #343452; color: #b0abc9; border-color: #454466; }
QPushButton#nav { background: transparent; color: #bcbfd4; border: 1px solid transparent;
                  padding: 10px 15px; text-align: left; }
QPushButton#nav:hover { background: #202336; color: #f1f1fa; }
QPushButton#nav:checked { background: #2b2947; border-color: #403d64; color: #ebe6ff; }
QPushButton#nav:focus { border-color: #a9a1ff; }
QComboBox, QPlainTextEdit, QListWidget { background: #141722; border: 1px solid #383b50;
                                      border-radius: 8px; padding: 8px; selection-background-color: #4a447c; }
QComboBox { padding: 7px 14px; min-height: 20px; }
QComboBox::drop-down { width: 28px; border: 0; }
QComboBox QAbstractItemView { background: #252638; border: 1px solid #424261; padding: 3px; }
QPlainTextEdit#transcript { background: transparent; border: 1px solid transparent; padding: 0; }
QPlainTextEdit#transcript:focus { border-color: #a9a1ff; }
QCheckBox { background: transparent; spacing: 10px; padding: 4px 0; }
QCheckBox::indicator { width: 17px; height: 17px; border: 1px solid #777b96; border-radius: 5px; }
QCheckBox::indicator:checked { background: #a69bed; border: 4px solid #3f3b61; }
QCheckBox:focus { color: #cfc7ff; }
QListWidget::item { padding: 7px 10px; border-radius: 5px; }
QListWidget::item:selected { background: #484272; }
QScrollArea, QStackedWidget { border: 0; }
QScrollBar:vertical { background: #171a27; width: 9px; border-radius: 4px; }
QScrollBar::handle:vertical { background: #4a4d66; border-radius: 4px; min-height: 25px; }
QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical { height: 0; }
QToolTip { background: #282b3f; border: 1px solid #545773; color: #f1f1fa; padding: 5px; }
"""


def label(text="", style="", wrap=False):
    widget = QLabel(text)
    widget.setTextFormat(Qt.TextFormat.PlainText)
    widget.setObjectName(style)
    widget.setWordWrap(wrap)
    return widget


def button(text, style=""):
    widget = QPushButton(text)
    widget.setObjectName(style)
    widget.setCursor(Qt.CursorShape.PointingHandCursor)
    return widget


def box(horizontal=False, spacing=12, margins=(0, 0, 0, 0)):
    layout = QHBoxLayout() if horizontal else QVBoxLayout()
    layout.setContentsMargins(*margins)
    layout.setSpacing(spacing)
    return layout


def panel(style="panel", margins=(18, 16, 18, 16), spacing=10):
    widget = QFrame()
    widget.setObjectName(style)
    layout = box(spacing=spacing, margins=margins)
    widget.setLayout(layout)
    return widget, layout


def rounded_pen(color, width):
    pen = QPen(QColor(color))
    pen.setWidthF(width)
    pen.setCapStyle(Qt.PenCapStyle.RoundCap)
    return pen


def mark(size):
    pixels = QPixmap(size, size)
    pixels.fill(Qt.GlobalColor.transparent)
    painter = QPainter(pixels)
    painter.setRenderHint(QPainter.RenderHint.Antialiasing)
    painter.scale(size / 40.0, size / 40.0)
    painter.setPen(Qt.PenStyle.NoPen)
    painter.setBrush(QColor("#b4acff"))
    painter.drawRoundedRect(QRectF(1, 1, 38, 38), 11, 11)
    painter.setPen(rounded_pen("#292144", 2.6))
    for x, height in zip((10, 15, 20, 25, 30), (6, 13, 21, 13, 6)):
        painter.drawLine(x, 20 - height // 2, x, 20 + height // 2)
    painter.end()
    return pixels


def app_icon():
    icon = QIcon()
    for size in (16, 24, 32, 48, 64, 128):
        icon.addPixmap(mark(size))
    return icon


class Wave(QWidget):
    def __init__(self, compact=False):
        super().__init__()
        self.compact = compact
        self.count = 13 if compact else 45
        self.levels = [0.0] * self.count
        self.mode = "ready"
        self.tick = 0
        self.setFixedHeight(30 if compact else 86)
        if compact:
            self.setFixedWidth(75)
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground)

    def advance(self, mode, level):
        if mode != self.mode:
            self.levels = [0.0] * self.count
        self.mode = mode
        self.tick += 1
        self.levels = [*self.levels[1:], level]
        self.update()

    def paintEvent(self, event):
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing)
        spacing = 5 if self.compact else min(7.0, (self.width() - 10) / self.count)
        start = (self.width() - spacing * (self.count - 1)) / 2
        center = self.height() / 2
        for index, level in enumerate(self.levels):
            envelope = math.sin(math.pi * (index + 1) / (self.count + 1)) ** 0.75
            if self.mode == "recording":
                height = 4 + level * (self.height() - 7) * envelope
                color = QColor("#d1c6ff")
            elif self.mode in {"loading", "processing"}:
                pulse = 0.5 + 0.5 * math.sin(index * 0.38 - self.tick * 0.38)
                height = 4 + pulse * envelope * self.height() * 0.67
                color = QColor("#a8a0f4")
            else:
                pattern = 0.30 + 0.70 * abs(math.sin(index * 0.42) * math.cos(index * 0.16))
                height = 3 + pattern * envelope * self.height() * 0.61
                color = QColor("#837caf")
            painter.setPen(rounded_pen(color, 2.4 if self.compact else 3.3))
            x = start + index * spacing
            painter.drawLine(QPointF(x, center - height / 2), QPointF(x, center + height / 2))


class Indicator(QWidget):
    def __init__(self):
        super().__init__(None, Qt.WindowType.Tool | Qt.WindowType.FramelessWindowHint |
                         Qt.WindowType.WindowStaysOnTopHint | Qt.WindowType.WindowDoesNotAcceptFocus |
                         Qt.WindowType.WindowTransparentForInput)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating)
        self.setObjectName("indicator")
        layout = box(True, 10, (16, 9, 16, 9))
        self.setLayout(layout)
        self.wave = Wave(compact=True)
        self.message = label()
        self.message.setMinimumWidth(118)
        layout.addWidget(self.wave)
        layout.addWidget(self.message)

    def update_status(self, title, mode, level, screen):
        self.message.setText(title)
        self.wave.advance(mode, level)
        if not self.isVisible():
            self.adjustSize()
            area = screen.availableGeometry()
            self.move(area.center().x() - self.width() // 2, area.bottom() - self.height() - 24)
            self.show()


class Dropdown(QComboBox):
    def paintEvent(self, event):
        super().paintEvent(event)
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing)
        painter.setPen(rounded_pen("#b9b3dd", 1.6))
        x, y = self.width() - 17, self.height() / 2
        painter.drawLine(QPointF(x - 4, y - 2), QPointF(x, y + 2))
        painter.drawLine(QPointF(x, y + 2), QPointF(x + 4, y - 2))


class Window(QMainWindow):
    record_requested = Signal()
    cancel_requested = Signal()
    retry_requested = Signal()
    copy_requested = Signal(str)
    preferences_requested = Signal(dict)
    vocabulary_requested = Signal(str)
    delete_requested = Signal(int)
    clear_requested = Signal()
    retranscribe_requested = Signal(int)

    def __init__(self):
        super().__init__()
        self.setWindowTitle("Local Dictation")
        self.resize(1110, 780)
        self.setMinimumSize(790, 630)
        self.setStyleSheet(STYLES)
        self.can_hide = False
        self.last_text = ""
        self.history_rows = {}
        self.configuration = {}
        self.navigation = {}

        shell = QWidget()
        overall = box(True, 0)
        shell.setLayout(overall)
        self.setCentralWidget(shell)

        rail = QWidget()
        rail.setObjectName("rail")
        rail.setFixedWidth(205)
        rail_layout = box(spacing=7, margins=(14, 23, 14, 19))
        rail.setLayout(rail_layout)
        wordmark = box(True, 10, (2, 0, 0, 0))
        logo = label()
        logo.setPixmap(mark(34))
        wordmark.addWidget(logo)
        wordmark.addWidget(label("Local Dictation", "logo"), 1)
        rail_layout.addLayout(wordmark)
        rail_layout.addSpacing(20)

        self.pages = QStackedWidget()
        for page in ("Dictation", "History", "Dictionary", "Settings"):
            item = button(page, "nav")
            item.setCheckable(True)
            item.clicked.connect(lambda checked=False, name=page: self.show_page(name))
            self.navigation[page] = item
            rail_layout.addWidget(item)
        rail_layout.addStretch(1)
        rail_layout.addWidget(label("Whisper on this PC", "secondary"))
        overall.addWidget(rail)
        overall.addWidget(self.pages, 1)

        self._dictation()
        self._history()
        self._dictionary()
        self._settings()
        self.show_page("Dictation")

    def _page(self, title, subtitle):
        wrapper = QWidget()
        wrapper_layout = box(spacing=0)
        wrapper.setLayout(wrapper_layout)

        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        content = QWidget()
        layout = box(spacing=16, margins=(28, 23, 28, 24))
        content.setLayout(layout)
        scroll.setWidget(content)
        self.pages.addWidget(wrapper)
        wrapper_layout.addWidget(scroll, 1)

        row = box(True)
        row.addWidget(label(title, "title"), 1)
        if title == "Dictation":
            self.model_status = label("Starting up", "status")
            row.addWidget(self.model_status, alignment=Qt.AlignmentFlag.AlignVCenter)
        layout.addLayout(row)
        layout.addWidget(label(subtitle, "secondary", True))
        if title == "Settings":
            self.settings_footer = box(True, margins=(28, 10, 28, 17))
            wrapper_layout.addLayout(self.settings_footer)
        return layout

    def show_page(self, page):
        for name, item in self.navigation.items():
            item.setChecked(name == page)
        self.pages.setCurrentIndex(list(self.navigation).index(page))

    def _dictation(self):
        layout = self._page("Dictation", "Use a shortcut to dictate into the app you’re writing in.")
        studio, content = panel("studio", (19, 16, 19, 16), 8)
        self.wave = Wave()
        self.state_title = label("Getting Whisper ready", "studioHeading")
        self.state_title.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.state_description = label("Loading the selected model…", "secondary", True)
        self.state_description.setAlignment(Qt.AlignmentFlag.AlignCenter)
        content.addWidget(self.wave)
        content.addWidget(self.state_title)
        content.addWidget(self.state_description)
        controls = box(True, 8)
        controls.addStretch(1)
        self.record = button("Start dictation", "primary")
        self.record.clicked.connect(self.record_requested.emit)
        self.cancel = button("Cancel")
        self.cancel.clicked.connect(self.cancel_requested.emit)
        self.retry = button("Retry model", "primary")
        self.retry.clicked.connect(self.retry_requested.emit)
        for control in (self.record, self.cancel, self.retry):
            controls.addWidget(control)
        controls.addStretch(1)
        content.addSpacing(4)
        content.addLayout(controls)
        layout.addWidget(studio)

        shortcuts = box(True)
        for action, description in (("hold", "Hold to talk"), ("toggle", "Hands-free")):
            widget, card = panel(margins=(16, 12, 16, 12), spacing=5)
            card.addWidget(label(description))
            shortcut = label(style="shortcut", wrap=True)
            setattr(self, f"{action}_shortcut", shortcut)
            card.addWidget(shortcut)
            shortcuts.addWidget(widget, 1)
        layout.addLayout(shortcuts)

        latest, content = panel(spacing=7)
        heading = box(True)
        heading.addWidget(label("Latest transcript", "heading"), 1)
        self.copy_latest = button("Copy")
        self.copy_latest.clicked.connect(lambda: self.copy_requested.emit(self.last_text))
        heading.addWidget(self.copy_latest)
        content.addLayout(heading)
        self.preview = self._transcript()
        self.preview.setPlaceholderText("Your most recent dictation will appear here.")
        self.preview.setMinimumHeight(62)
        content.addWidget(self.preview, 1)
        layout.addWidget(latest, 1)
        self.feedback = label(style="feedback", wrap=True)
        self.feedback.setMinimumHeight(20)
        layout.addWidget(self.feedback)

    @staticmethod
    def _transcript():
        widget = QPlainTextEdit()
        widget.setObjectName("transcript")
        widget.setReadOnly(True)
        widget.setFrameStyle(QFrame.Shape.NoFrame)
        return widget

    def _history(self):
        layout = self._page("History", "Browse or copy transcripts saved on this PC.")
        widget, content = panel()
        columns = box(True)
        self.history = QListWidget()
        self.history.setAccessibleName("Saved transcripts")
        self.history.setMinimumSize(190, 250)
        self.history.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.history.currentItemChanged.connect(self._select_history)
        columns.addWidget(self.history, 2)
        self.history_preview = self._transcript()
        self.history_preview.setPlaceholderText("No saved transcript selected.")
        columns.addWidget(self.history_preview, 3)
        content.addLayout(columns, 1)
        actions = box(True)
        self.history_clear = button("Clear history")
        self.history_clear.clicked.connect(self.clear_requested.emit)
        self.history_delete = button("Delete selected")
        self.history_delete.clicked.connect(self._delete_selected)
        self.history_retranscribe = button("Transcribe again")
        self.history_retranscribe.setToolTip("Run the stored recording through Whisper again. "
                                             "Recordings are kept for 30 days.")
        self.history_retranscribe.clicked.connect(self._retranscribe_selected)
        self.history_copy = button("Copy selected")
        self.history_copy.clicked.connect(lambda: self.copy_requested.emit(self.history_preview.toPlainText()))
        actions.addWidget(self.history_clear)
        actions.addStretch(1)
        actions.addWidget(self.history_delete)
        actions.addWidget(self.history_retranscribe)
        actions.addWidget(self.history_copy)
        content.addLayout(actions)
        layout.addWidget(widget, 1)

    def _dictionary(self):
        layout = self._page("Dictionary", "Give Whisper the names and terms you use often.")
        widget, content = panel()
        content.addWidget(label("Your vocabulary", "heading"))
        content.addWidget(label("Enter one term per line. For a replacement, use format such as "
                                "‘open eye => OpenAI’.", "secondary", True))
        self.vocabulary = QPlainTextEdit()
        self.vocabulary.setAccessibleName("Custom vocabulary")
        self.vocabulary.setPlaceholderText("Yeti Orb\nopen eye => OpenAI")
        self.vocabulary.setMinimumHeight(220)
        self.vocabulary.textChanged.connect(lambda: self.dictionary_status.clear())
        content.addWidget(self.vocabulary, 1)
        actions = box(True)
        self.dictionary_status = label(style="secondary", wrap=True)
        actions.addWidget(self.dictionary_status, 1)
        self.save_words = button("Save dictionary", "primary")
        self.save_words.clicked.connect(lambda: self.vocabulary_requested.emit(self.vocabulary.toPlainText()))
        actions.addWidget(self.save_words)
        content.addLayout(actions)
        layout.addWidget(widget, 1)

    def _combo(self, content, key, name, options):
        combo = Dropdown()
        combo.setAccessibleName(name)
        for value, title in options:
            combo.addItem(title, value)
        row = box(True)
        caption = label(name)
        caption.setBuddy(combo)
        row.addWidget(caption, 1)
        combo.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Fixed)
        row.addWidget(combo, 2)
        content.addLayout(row)
        self.configuration[key] = combo

    def _settings(self):
        layout = self._page("Settings", "Choose how Local Dictation captures and inserts your speech.")
        audio, content = panel()
        content.addWidget(label("Audio and Whisper", "heading"))
        self._combo(content, "microphone", "Microphone", [("", "Windows default input")])
        self.configuration["noise_reduction"] = QCheckBox("Reduce background noise")
        content.addWidget(self.configuration["noise_reduction"])
        self.configuration["auto_gain"] = QCheckBox("Boost quiet and whispered speech automatically")
        content.addWidget(self.configuration["auto_gain"])
        self._combo(content, "model", "Whisper model", [(key, name) for key, name in MODELS.items()])
        self._combo(content, "device", "Processing device", [("auto", "Automatic (NVIDIA if available)"), ("cpu", "CPU")])
        self.configuration["worker_pc"] = QCheckBox("Transcribe on a worker PC through Computer Link")
        content.addWidget(self.configuration["worker_pc"])
        content.addWidget(label("When a PC offering the Whisper flow worker is online, recordings are sent there "
                                "and this PC does no transcription. If none is found, this PC transcribes.",
                                "secondary", True))
        content.addWidget(label("Dictation language is set to English.", "secondary"))
        content.addWidget(label("Base is the fastest. Small is more accurate and still quick on CPU. "
                                "Each model needs a one-time download.", "secondary", True))
        layout.addWidget(audio)

        usage, content = panel(spacing=8)
        content.addWidget(label("Whisper in use", "heading"))
        self.usage = {}
        for key, name in (("worker", "Worker PC"), ("model", "Local model"), ("device", "Running on"), ("ram", "Memory (RAM)"),
                          ("gpu", "GPU memory")):
            row = box(True)
            row.addWidget(label(name, "secondary"), 1)
            value = label(wrap=True)
            value.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
            row.addWidget(value, 2)
            content.addLayout(row)
            self.usage[key] = value
        content.addWidget(label("Memory is for the whole app, including the loaded model. It updates while "
                                "this window is open.", "secondary", True))
        layout.addWidget(usage)

        shortcuts, content = panel()
        content.addWidget(label("Global shortcuts", "heading"))
        options = [("", "Disabled"), *((chord, chord.replace("+", " + ")) for chord in HOTKEYS)]
        self._combo(content, "hold", "Hold to talk", [(MOUSE4, MOUSE4), *options])
        self._combo(content, "toggle", "Hands-free", options)
        self.configuration["ctrl_windows_hold"] = QCheckBox(f"Also hold {CTRL_WINDOWS} to talk")
        content.addWidget(self.configuration["ctrl_windows_hold"])
        layout.addWidget(shortcuts)

        text, content = panel(spacing=5)
        content.addWidget(label("Transcripts", "heading"))
        for key, name in (
            ("auto_paste", "Paste automatically into the app I started in"),
            ("remote_typing", "Type with keyboard instead of paste (Chrome Remote Desktop)"),
            ("keep_history", "Save new transcripts in local history"),
            ("clean_fillers", "Remove ‘um’ and ‘uh’"),
            ("spoken_breaks", "Turn ‘new line’ and ‘new paragraph’ into line breaks"),
            ("show_indicator", "Show a recording indicator over other apps"),
        ):
            checkbox = QCheckBox(name)
            self.configuration[key] = checkbox
            content.addWidget(checkbox)
        content.addWidget(label("Remote typing needs matching keyboard layouts on both PCs. "
                                "Line breaks use Shift + Enter. Press Esc to stop typing.", "secondary", True))
        layout.addWidget(text)
        self.settings_status = label(style="feedback", wrap=True)
        self.settings_footer.addWidget(self.settings_status, 1)
        self.save_settings = button("Apply settings", "primary")
        self.save_settings.clicked.connect(self._send_settings)
        self.settings_footer.addWidget(self.save_settings)
        layout.addStretch(1)

    def _send_settings(self):
        values = {}
        for key, control in self.configuration.items():
            values[key] = control.currentData() if isinstance(control, QComboBox) else control.isChecked()
        self.preferences_requested.emit(values)

    def load_options(self, settings, inputs):
        combo = self.configuration["microphone"]
        combo.clear()
        combo.addItem("Windows default input", "")
        for _, name in inputs:
            combo.addItem(name, name)
        if settings.microphone and combo.findData(settings.microphone) < 0:
            combo.addItem(f"Unavailable: {settings.microphone}", settings.microphone)
        for key, control in self.configuration.items():
            value = getattr(settings, key)
            if isinstance(control, QComboBox):
                control.setCurrentIndex(max(0, control.findData(value)))
            else:
                control.setChecked(value)
        self.vocabulary.setPlainText(settings.vocabulary)

    def show_shortcuts(self, hold, toggle, ctrl_windows):
        hold_options = [hold.replace("+", " + ")] if hold else []
        if ctrl_windows:
            hold_options.append(CTRL_WINDOWS)
        self.hold_shortcut.setText(" or ".join(hold_options) or "Disabled")
        self.toggle_shortcut.setText(toggle.replace("+", " + ") if toggle else "Disabled")

    def _select_history(self, item, previous=None):
        transcript_id = item.data(Qt.ItemDataRole.UserRole) if item is not None else None
        self.history_preview.setPlainText(self.history_rows.get(transcript_id, ""))
        self.history_copy.setEnabled(transcript_id is not None)
        self.history_delete.setEnabled(transcript_id is not None)
        self.history_retranscribe.setEnabled(transcript_id is not None)

    def _retranscribe_selected(self):
        item = self.history.currentItem()
        if item is not None:
            self.retranscribe_requested.emit(item.data(Qt.ItemDataRole.UserRole))

    def _delete_selected(self):
        item = self.history.currentItem()
        if item is not None:
            self.delete_requested.emit(item.data(Qt.ItemDataRole.UserRole))

    def show_history(self, rows):
        self.history_rows = {transcript_id: body for transcript_id, _, body in rows}
        self.history.clear()
        for transcript_id, timestamp, body in rows:
            local_time = datetime.fromisoformat(timestamp).astimezone().strftime("%d %b · %H:%M")
            snippet = " ".join(body.split())
            item = QListWidgetItem(f"{local_time}\n{snippet[:36]}{'…' if len(snippet) > 36 else ''}")
            item.setData(Qt.ItemDataRole.UserRole, transcript_id)
            self.history.addItem(item)
        self.history_clear.setEnabled(bool(rows))
        self.history.setCurrentRow(0)
        self._select_history(self.history.currentItem())

    def show_latest(self, text):
        self.last_text = text
        self.preview.setPlainText(text)
        self.copy_latest.setEnabled(bool(text))

    def show_state(self, phase, title, details, model):
        self.model_status.setText(model)
        self.state_title.setText(title)
        self.state_description.setText(details)
        self.record.setVisible(phase != "model_error")
        self.record.setEnabled(phase in {"ready", "recording"})
        self.record.setText("Stop & transcribe" if phase == "recording" else "Start dictation")
        self.cancel.setVisible(phase in {"recording", "processing"})
        self.retry.setVisible(phase == "model_error")
        self.save_settings.setEnabled(phase in {"ready", "model_error"})

    def show_usage(self, values):
        for key, text in values.items():
            self.usage[key].setText(text)

    def show_feedback(self, message, error=False, settings=False):
        for target in (self.feedback, self.settings_status) if settings else (self.feedback,):
            target.setProperty("error", error)
            target.style().unpolish(target)
            target.style().polish(target)
            target.setText(message)

    def restore(self):
        self.showNormal()
        self.raise_()
        self.activateWindow()

    def closeEvent(self, event):
        if self.can_hide:
            self.hide()
            event.ignore()
        else:
            event.accept()
