"""Off-screen Windows GUI test. Requires Python with Pillow, pikepdf and pywin32.

Run python tests/ui_check.py after a release build or set PDFCONV_EXE to the
packaged executable. The test uses a temporary portable copy and generated
images only. Set PDFCONV_EVIDENCE to change the screenshot directory.
"""
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

import pikepdf
from PIL import Image
import win32con as c
import win32gui as g
import win32process as proc
import win32ui as ui

ROOT = Path(__file__).resolve().parents[1]
TITLE = "Rusty PDF Converter"
CLASS = "RustyPDFConverter"
PACKAGED = ROOT / "dist" / TITLE / f"{TITLE}.exe"
EXE = Path(os.environ.get("PDFCONV_EXE", PACKAGED if PACKAGED.is_file()
                          else ROOT / "target" / "release" / "rusty-pdf-converter.exe"))
EVIDENCE = Path(os.environ.get("PDFCONV_EVIDENCE", ROOT / "evidence"))

# The displayed order and first-run default are part of the GUI contract.
LANGUAGES = (
    "en", "et", "ar", "de", "es", "fr", "hi", "id", "it", "ja",
    "ko", "nl", "pl", "pt-BR", "ru", "tr", "uk", "vi", "zh-CN", "zh-TW",
)
LANGUAGE = 109
BUTTONS = {101: "Add files…", 102: "Add folder…", 103: "Remove",
           104: "Clear", 107: "Convert to PDF", 119: "Retry failed"}
LVM_GETITEMCOUNT = 0x1004
U = ctypes.WinDLL("user32")
U.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
U.SendMessageW.argtypes = [
    wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM,
]
U.SendMessageW.restype = wintypes.LPARAM
U.PrintWindow.argtypes = [wintypes.HWND, wintypes.HDC, wintypes.UINT]
U.GetDpiForWindow.argtypes = [wintypes.HWND]
U.GetDlgItem.argtypes = [wintypes.HWND, ctypes.c_int]
U.GetDlgItem.restype = wintypes.HWND


def wait(check, n=12):
    limit = time.monotonic() + n
    while not check():
        if time.monotonic() > limit:
            raise TimeoutError(f"Waiting for {check} at line {check.__code__.co_firstlineno}")
        time.sleep(0.04)


def snap(w, name):
    time.sleep(0.16)
    _, _, width, height = g.GetClientRect(w)
    dc = g.GetDC(w)
    view = ui.CreateDCFromHandle(dc)
    buffer = view.CreateCompatibleDC()
    bitmap = ui.CreateBitmap()
    bitmap.CreateCompatibleBitmap(view, width, height)
    previous = buffer.SelectObject(bitmap)
    try:
        if not U.PrintWindow(w, buffer.GetSafeHdc(), 3):
            raise RuntimeError(f"PrintWindow failed for {name}")
        img = Image.frombuffer("RGB", (width, height), bitmap.GetBitmapBits(True),
                               "raw", "BGRX", 0, 1)
        assert img.getbbox(), f"Empty screenshot for {name}"
        img.save(EVIDENCE / f"{name}.png")
    finally:
        if previous is not None:
            buffer.SelectObject(previous)
        buffer.DeleteDC()
        g.DeleteObject(bitmap.GetHandle())
        g.ReleaseDC(w, dc)


def start(exe, *files, reader=False):
    window_class = 'RustyPDFReader' if reader else CLASS
    si = subprocess.STARTUPINFO()
    si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    si.wShowWindow = c.SW_HIDE
    p = subprocess.Popen([exe, *files], cwd=exe.parent, startupinfo=si)

    def find():
        if p.poll() is not None:
            raise RuntimeError(f"App exited during startup with code {p.returncode}")
        results = []

        def visit(hwnd, _):
            if proc.GetWindowThreadProcessId(hwnd)[1] == p.pid and g.GetClassName(hwnd) == window_class:
                results.append(hwnd)

        g.EnumWindows(visit, None)
        return results[0] if results else 0

    try:
        wait(find)
        hwnd = find()
        wait(lambda: U.GetDlgItem(hwnd, 314) if reader else U.GetDlgItem(hwnd, LANGUAGE) and U.GetDlgItem(hwnd, 100))
        # Let the initial hidden ShowWindow complete before moving off screen.
        time.sleep(0.35)
        g.SetWindowPos(hwnd, 0, -29000, -29000, 0, 0,
                       c.SWP_NOSIZE | c.SWP_NOACTIVATE | c.SWP_NOZORDER | c.SWP_SHOWWINDOW)
        return p, hwnd
    except BaseException:
        if p.poll() is None:
            p.kill()
            p.wait()
        raise


def text(w, control):
    # GetWindowText cannot retrieve control text from a different process.
    value = ctypes.create_unicode_buffer(1024)
    U.SendMessageW(g.GetDlgItem(w, control), c.WM_GETTEXT, len(value), ctypes.addressof(value))
    return value.value


def labels(code):
    if code == "en":
        return BUTTONS
    path = ROOT / "src" / "locales" / f"{code}.json"
    catalogue = json.loads(path.read_text(encoding="utf-8"))
    return {control: catalogue[key] for control, key in BUTTONS.items()}


def verify_language(w, code):
    combo = g.GetDlgItem(w, LANGUAGE)
    assert g.GetWindowText(w) == TITLE, (code, g.GetWindowText(w))
    assert g.SendMessage(combo, c.CB_GETCOUNT, 0, 0) == len(LANGUAGES)
    current = g.SendMessage(combo, c.CB_GETCURSEL, 0, 0)
    assert current == LANGUAGES.index(code), (code, current)
    for control, expected in labels(code).items():
        actual = text(w, control)
        assert actual == expected, (code, control, expected, actual)


def select_language(w, code):
    combo = g.GetDlgItem(w, LANGUAGE)
    index = LANGUAGES.index(code)
    selected = g.SendMessage(combo, c.CB_SETCURSEL, index, 0)
    assert selected == index, (code, selected)
    # CB_SETCURSEL does not issue the user-selection notification automatically.
    g.SendMessage(w, c.WM_COMMAND, LANGUAGE | (c.CBN_SELCHANGE << 16), combo)
    # The UI applies queued commands after the message loop dispatches.
    g.PostMessage(w, c.WM_NULL, 0, 0)
    expected = labels(code)[107]
    wait(lambda: text(w, 107) == expected)
    verify_language(w, code)


def close(p, w, folder, code):
    g.PostMessage(w, c.WM_CLOSE, 0, 0)
    result = p.wait(timeout=6)
    assert result == 0, (code, result)
    config = json.loads((folder / "settings.json").read_text(encoding="utf-8"))
    assert config["language"] == code, (code, config["language"])


def run(d):
    exe = d / f"{TITLE}.exe"
    shutil.copyfile(EXE, exe)
    src = d / "in"
    src.mkdir()
    for i, color in enumerate(["red", "green", "blue"]):
        Image.new("RGB", (125, 120), color).save(src / f"Holiday {i}.png")
    broken = src / "Broken.jpg"
    broken.write_bytes(b"invalid")
    p, w = start(exe, src)
    try:
        def send(control, message, a=0, b=0):
            return g.SendMessage(g.GetDlgItem(w, control), message, a, b)

        def click(control):
            send(control, c.BM_CLICK)
            g.PostMessage(w, c.WM_NULL, 0, 0)

        def count():
            return send(100, LVM_GETITEMCOUNT)

        def done():
            return (g.IsWindowEnabled(g.GetDlgItem(w, 107))
                    and text(w, 107) == "Convert to PDF" and "Converted" in text(w, 125))

        wait(lambda: count() == 4)
        verify_language(w, "en")
        print("First launch defaults to English", flush=True)
        # End in English so the last relaunch can also exercise the workflow.
        for code in (*LANGUAGES[1:], "en"):
            select_language(w, code)
            close(p, w, d, code)
            p, w = start(exe, src)
            wait(lambda: count() == 4)
            verify_language(w, code)
            snap(w, f"window-{code}")
            print(f"{code} selected, saved and restored", flush=True)

        click(107)
        wait(done)
        assert len(list(src.glob("*.pdf"))) == 3 and "Failed: 1" in text(w, 125)
        snap(w, "window-failed")
        Image.new("RGB", (140, 160), "magenta").save(broken)
        click(119)
        wait(lambda: len(list(src.glob("*.pdf"))) == 4 and done())
        click(111)
        wait(lambda: send(111, c.BM_GETCHECK) == c.BST_CHECKED)
        send(112, c.WM_SETTEXT, 0, "Book.PDF")
        click(107)
        wait(lambda: (src / "Book.pdf").exists() and done())
        with pikepdf.open(src / "Book.pdf", attempt_recovery=False) as doc:
            assert len(doc.pages) == 4
        snap(w, "window-combined")
        scale = U.GetDpiForWindow(w) / 96.0
        g.SetWindowPos(w, 0, -29000, -29000, round(800 * scale), round(560 * scale),
                       c.SWP_NOACTIVATE | c.SWP_NOZORDER)
        snap(w, "window-minimum")
        click(120)
        wait(lambda: count() == 0)
        click(111)
        snap(w, "window-empty")
        close(p, w, d, "en")
        print("Retry, merge, clear and settings OK", flush=True)
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()


if __name__ == "__main__":
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder))




