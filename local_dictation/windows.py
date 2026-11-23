import ctypes
from ctypes import wintypes
from typing import ClassVar

from PySide6.QtCore import QAbstractNativeEventFilter, QTimer

from . import CTRL_WINDOWS, DEFAULT_TOGGLE, MOUSE4

user32 = ctypes.WinDLL("user32", use_last_error=True)
WH_KEYBOARD_LL = 13
WH_MOUSE_LL = 14
WM_KEYDOWN = 0x0100
WM_SYSKEYDOWN = 0x0104
WM_XBUTTONDOWN = 0x020B
WM_XBUTTONUP = 0x020C
XBUTTON1 = 1
WM_HOTKEY = 0x0312
MOD_NOREPEAT = 0x4000
CTRL_KEYS = {0x11, 0xA2, 0xA3}
WINDOWS_KEYS = {0x5B, 0x5C}
CTRL_WINDOWS_KEYS = CTRL_KEYS | WINDOWS_KEYS
MODIFIERS = {"Alt": (0x0001, 0x12), "Ctrl": (0x0002, 0x11)}
HOTKEYS = {
    DEFAULT_TOGGLE: 0x77,
    "Ctrl+F9": 0x78,
    "Ctrl+F10": 0x79,
    "Alt+F8": 0x77,
    "Alt+F9": 0x78,
    "Alt+F10": 0x79,
}

user32.RegisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int, wintypes.UINT, wintypes.UINT]
user32.RegisterHotKey.restype = wintypes.BOOL
user32.UnregisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int]
user32.UnregisterHotKey.restype = wintypes.BOOL
user32.GetAsyncKeyState.argtypes = [ctypes.c_int]
user32.GetAsyncKeyState.restype = ctypes.c_short
user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetKeyboardLayout.argtypes = [wintypes.DWORD]
user32.GetKeyboardLayout.restype = wintypes.HKL
user32.MapVirtualKeyExW.argtypes = [wintypes.UINT, wintypes.UINT, wintypes.HKL]
user32.MapVirtualKeyExW.restype = wintypes.UINT


class MouseHookData(ctypes.Structure):
    _fields_ = [
        ("point", wintypes.POINT), ("mouse_data", wintypes.DWORD), ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD), ("extra", ctypes.c_size_t),
    ]


class KeyboardHookData(ctypes.Structure):
    _fields_ = [
        ("key", wintypes.DWORD), ("scan_code", wintypes.DWORD), ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD), ("extra", ctypes.c_size_t),
    ]


HookCallback = ctypes.WINFUNCTYPE(ctypes.c_ssize_t, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM)
user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HookCallback, wintypes.HINSTANCE, wintypes.DWORD]
user32.SetWindowsHookExW.restype = wintypes.HHOOK
user32.CallNextHookEx.argtypes = [wintypes.HHOOK, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM]
user32.CallNextHookEx.restype = ctypes.c_ssize_t
user32.UnhookWindowsHookEx.argtypes = [wintypes.HHOOK]
user32.UnhookWindowsHookEx.restype = wintypes.BOOL
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.GetModuleHandleW.argtypes = [wintypes.LPCWSTR]
kernel32.GetModuleHandleW.restype = wintypes.HMODULE


def key_down(key):
    return bool(user32.GetAsyncKeyState(key) & 0x8000)


def chord_down(chord):
    return key_down(HOTKEYS[chord]) and all(key_down(MODIFIERS[key][1]) for key in chord.split("+")[:-1])


def modifiers_down():
    return any(key_down(key) for key in (0x10, 0x11, 0x12, 0x5B, 0x5C))


class Hotkeys(QAbstractNativeEventFilter):
    IDS: ClassVar = {"hold": 0x41, "toggle": 0x42, "cancel": 0x43}

    def __init__(self, triggered):
        super().__init__()
        self.triggered = triggered
        self.registered = {}
        self.mouse_hook = None
        self.mouse_held = False
        self.mouse_callback = HookCallback(self.on_mouse)
        self.keyboard_hook = None
        self.keyboard_callback = HookCallback(self.on_keyboard)
        self.ctrl_windows_keys = set()
        self.ctrl_windows_active = False
        self.ctrl_windows_timer = QTimer()
        self.ctrl_windows_timer.setSingleShot(True)
        self.ctrl_windows_timer.setInterval(130)
        self.ctrl_windows_timer.timeout.connect(self.start_ctrl_windows_hold)

    @property
    def active_actions(self):
        actions = set(self.registered.values())
        if self.mouse_hook:
            actions.add("hold")
        if self.keyboard_hook:
            actions.add("hold_ctrl_windows")
        return actions

    def hold_down(self, action, chord):
        if action == "hold_ctrl_windows":
            return self.ctrl_windows_active
        return self.mouse_held if chord == MOUSE4 else chord_down(chord)

    def install(self, hold, toggle, ctrl_windows_hold):
        problems = []
        self.release("hold")
        self.release("toggle")
        for action, chord in (("hold", hold), ("toggle", toggle)):
            if not chord:
                continue
            if action == "hold" and chord == MOUSE4:
                self.mouse_hook = user32.SetWindowsHookExW(
                    WH_MOUSE_LL, self.mouse_callback, kernel32.GetModuleHandleW(None), 0,
                )
                if not self.mouse_hook:
                    problems.append("Mouse 4 could not be registered. Pick another shortcut in Settings.")
                continue
            if chord not in HOTKEYS:
                problems.append(f"Unknown shortcut {chord}.")
                continue
            modifiers = sum(MODIFIERS[key][0] for key in chord.split("+")[:-1])
            if not self.register(action, modifiers, HOTKEYS[chord]):
                problems.append(f"{chord} is in use. Pick another shortcut in Settings.")
        if ctrl_windows_hold and not self.keyboard_hook:
            self.keyboard_hook = user32.SetWindowsHookExW(
                WH_KEYBOARD_LL, self.keyboard_callback, kernel32.GetModuleHandleW(None), 0,
            )
            if not self.keyboard_hook:
                problems.append(f"{CTRL_WINDOWS} could not be registered.")
        elif not ctrl_windows_hold:
            self.release_ctrl_windows()
        return problems

    def on_mouse(self, code, message, data):
        if (code == 0 and message in (WM_XBUTTONDOWN, WM_XBUTTONUP)
                and MouseHookData.from_address(data).mouse_data >> 16 == XBUTTON1):
            was_held = self.mouse_held
            self.mouse_held = message == WM_XBUTTONDOWN
            if self.mouse_held and not was_held:
                # Start recording after the hook returns so other mouse input stays responsive.
                QTimer.singleShot(0, self.start_mouse_hold)
            return 1
        return user32.CallNextHookEx(None, code, message, data)

    def start_mouse_hold(self):
        if self.mouse_held:
            self.triggered("hold")

    def on_keyboard(self, code, message, data):
        if code == 0:
            key = KeyboardHookData.from_address(data).key
            pressed = message in (WM_KEYDOWN, WM_SYSKEYDOWN)
            if key in CTRL_WINDOWS_KEYS:
                self.update_ctrl_windows(key, pressed)
            elif pressed and self.ctrl_windows_active:
                # A third key belongs to a Windows shortcut and passes through to the system.
                self.ctrl_windows_active = False
                self.ctrl_windows_timer.stop()
                QTimer.singleShot(0, self.cancel_ctrl_windows_hold)
        return user32.CallNextHookEx(None, code, message, data)

    def ctrl_and_windows_down(self):
        return bool(self.ctrl_windows_keys & CTRL_KEYS and self.ctrl_windows_keys & WINDOWS_KEYS)

    def update_ctrl_windows(self, key, pressed):
        was_down = self.ctrl_and_windows_down()
        if pressed:
            self.ctrl_windows_keys.add(key)
        else:
            self.ctrl_windows_keys.discard(key)
        down = self.ctrl_and_windows_down()
        if was_down != down:
            self.ctrl_windows_active = down
            if down:
                self.ctrl_windows_timer.start()
            else:
                self.ctrl_windows_timer.stop()

    def start_ctrl_windows_hold(self):
        if self.ctrl_windows_active and not (key_down(0x10) or key_down(0x12)):
            self.triggered("hold_ctrl_windows")

    def cancel_ctrl_windows_hold(self):
        self.triggered("cancel_ctrl_windows")

    def release_ctrl_windows(self):
        if self.keyboard_hook:
            user32.UnhookWindowsHookEx(self.keyboard_hook)
            self.keyboard_hook = None
        self.ctrl_windows_timer.stop()
        self.ctrl_windows_keys.clear()
        self.ctrl_windows_active = False

    def register(self, action, modifiers, key):
        identifier = self.IDS[action]
        if user32.RegisterHotKey(None, identifier, modifiers | MOD_NOREPEAT, key):
            self.registered[identifier] = action
            return True
        return False

    def enable_cancel(self):
        self.register("cancel", 0, 0x1B)

    def release(self, action):
        if action == "hold" and self.mouse_hook:
            user32.UnhookWindowsHookEx(self.mouse_hook)
            self.mouse_hook = None
            self.mouse_held = False
        identifier = self.IDS[action]
        if self.registered.pop(identifier, None) is not None:
            user32.UnregisterHotKey(None, identifier)

    def close(self):
        for action in self.IDS:
            self.release(action)
        self.release_ctrl_windows()

    def nativeEventFilter(self, event_type, message):
        if bytes(event_type) in (b"windows_generic_MSG", b"windows_dispatcher_MSG"):
            native = wintypes.MSG.from_address(int(message))
            if native.message == WM_HOTKEY and native.wParam in self.registered:
                self.triggered(self.registered[native.wParam])
                return True, 0
        return False, 0


class GUIThreadInfo(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.DWORD), ("flags", wintypes.DWORD), ("hwndActive", wintypes.HWND),
                ("hwndFocus", wintypes.HWND), ("hwndCapture", wintypes.HWND), ("hwndMenuOwner", wintypes.HWND),
                ("hwndMoveSize", wintypes.HWND), ("hwndCaret", wintypes.HWND), ("rcCaret", wintypes.RECT)]


user32.GetGUIThreadInfo.argtypes = [wintypes.DWORD, ctypes.POINTER(GUIThreadInfo)]
user32.GetGUIThreadInfo.restype = wintypes.BOOL


def focus_target():
    window = user32.GetForegroundWindow()
    if not window:
        return None
    process_id = wintypes.DWORD()
    thread = user32.GetWindowThreadProcessId(window, ctypes.byref(process_id))
    info = GUIThreadInfo(cbSize=ctypes.sizeof(GUIThreadInfo))
    if not thread or not user32.GetGUIThreadInfo(thread, ctypes.byref(info)):
        return None
    return window, info.hwndFocus, process_id.value


class KeyboardInput(ctypes.Structure):
    _fields_ = [("virtual_key", wintypes.WORD), ("scan_code", wintypes.WORD), ("flags", wintypes.DWORD),
                ("time", wintypes.DWORD), ("extra", ctypes.c_size_t)]


class MouseInput(ctypes.Structure):
    _fields_ = [("dx", wintypes.LONG), ("dy", wintypes.LONG), ("mouse_data", wintypes.DWORD),
                ("flags", wintypes.DWORD), ("time", wintypes.DWORD), ("extra", ctypes.c_size_t)]


class InputValue(ctypes.Union):
    _fields_ = [("keyboard", KeyboardInput), ("mouse", MouseInput)]


class Input(ctypes.Structure):
    _anonymous_ = ("value",)
    _fields_ = [("type", wintypes.DWORD), ("value", InputValue)]


user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(Input), ctypes.c_int]
user32.SendInput.restype = wintypes.UINT

MAPVK_VK_TO_VSC = 0
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_SCANCODE = 0x0008


def paste(target):
    if target is None or focus_target() != target or modifiers_down():
        return False

    thread = user32.GetWindowThreadProcessId(target[0], None)
    layout = user32.GetKeyboardLayout(thread)
    # Chromium needs scan codes to expose physical keys to Chrome Remote Desktop.
    events = []
    for key, flags in ((0xA2, 0), (0x56, 0), (0x56, KEYEVENTF_KEYUP), (0xA2, KEYEVENTF_KEYUP)):
        scan = user32.MapVirtualKeyExW(key, MAPVK_VK_TO_VSC, layout)
        if scan:
            flags |= KEYEVENTF_SCANCODE
        events.append(Input(type=1, keyboard=KeyboardInput(key, scan, flags, 0, 0)))
    inputs = (Input * len(events))(*events)
    return user32.SendInput(len(inputs), inputs, ctypes.sizeof(Input)) == len(inputs)
