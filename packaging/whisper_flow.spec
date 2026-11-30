# PyInstaller spec for "Whisper flow". Build with build_exe.cmd from the repository root.
from pathlib import Path

from PyInstaller.utils.hooks import collect_all, collect_dynamic_libs

ROOT = Path(SPECPATH).parent
datas, binaries, hiddenimports = [], [], []
for package in ("faster_whisper", "ctranslate2"):
    package_datas, package_binaries, package_imports = collect_all(package)
    datas += package_datas
    binaries += package_binaries
    hiddenimports += package_imports
# Optional NVIDIA acceleration: present only when the environment was synced with --extra nvidia.
try:
    binaries += collect_dynamic_libs("nvidia")
except Exception:
    pass

icon = ROOT / "build" / "whisper_flow.ico"

a = Analysis(
    [str(ROOT / "packaging" / "whisper_flow.py")],
    pathex=[str(ROOT)],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports,
    excludes=["tkinter", "matplotlib", "IPython", "pytest"],
)
pyz = PYZ(a.pure)
exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name="Whisper flow",
    console=False,
    icon=str(icon) if icon.exists() else None,
    upx=False,
)
coll = COLLECT(exe, a.binaries, a.datas, name="Whisper flow", upx=False)
