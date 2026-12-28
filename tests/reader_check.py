"""Offscreen smoke tests for the native reader. Run after packaging on Windows."""
import shutil
from pathlib import Path
import tempfile

from PIL import Image
import win32gui as g
import win32con as c

from export_check import make_pages
from ui_check import start, snap, wait, text, EXE, TITLE, EVIDENCE


def run(folder):
    exe = folder / (TITLE + ".exe")
    shutil.copyfile(EXE, exe)
    pdf = folder / "Värvid & text.pdf"
    make_pages(pdf)
    original = pdf.read_bytes()
    p, w = start(exe, pdf, reader=True)
    try:
        def displayed(n):
            return text(w, 314).startswith("Page " + str(n) + " / 2")

        def click(i):
            g.SendMessage(g.GetDlgItem(w, i), c.BM_CLICK)
            g.PostMessage(w, c.WM_NULL, 0, 0)

        def color(label, channel):
            snap(w, label)
            with Image.open(EVIDENCE / (label + ".png")) as im:
                rgb = im.getpixel((im.width // 2, im.height // 2))
                assert rgb[channel] > 200 and min(rgb) < 60, (rgb, label)

        wait(lambda: displayed(1))
        assert TITLE in g.GetWindowText(w)
        assert text(w, 304) == "1" and "2" in text(w, 305)
        assert not g.IsWindowEnabled(g.GetDlgItem(w, 302))
        color("reader-start", 0)
        click(303)
        wait(lambda: displayed(2))
        assert not g.IsWindowEnabled(g.GetDlgItem(w, 303))
        color("reader-next", 2)
        before = text(w, 308)
        click(307)
        wait(lambda: displayed(2) and text(w, 308) != before)
        click(310)
        wait(lambda: displayed(2) and text(w, 308) != before)
        click(309)
        wait(lambda: displayed(2) and text(w, 308) == before)
        click(311)
        wait(lambda: displayed(2) and text(w, 308) != before)
        color("reader-rotated", 2)
        g.PostMessage(w, c.WM_KEYDOWN, c.VK_HOME, 0)
        wait(lambda: displayed(1))
        g.PostMessage(w, c.WM_KEYDOWN, c.VK_NEXT, 0)
        wait(lambda: displayed(2))
        g.SendMessage(g.GetDlgItem(w, 304), c.WM_SETTEXT, 0, "1")
        g.PostMessage(w, c.WM_COMMAND, 304, 0)
        wait(lambda: displayed(1))
        g.SendMessage(g.GetDlgItem(w, 315), c.WM_SETTEXT, 0, "gAmMa   2042")
        click(316)
        wait(lambda: displayed(2) and "Find text" in text(w,314))
        g.SendMessage(g.GetDlgItem(w, 315), c.WM_SETTEXT, 0, "absent")
        click(316)
        wait(lambda: text(w,314)=="No matches")
        print("Text search and missing phrase passed.")
        assert not (folder / 'settings.json').exists()
        print("Direct PDF open, page colors, navigation, zoom, width, fit, rotation and page jump passed.")
    finally:
        g.PostMessage(w, c.WM_CLOSE, 0, 0)
        try:
            assert p.wait(timeout=6) == 0
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()
    assert pdf.read_bytes() == original
    bad = folder / "Unreadable.pdf"
    bad.write_bytes(b"%PDF-1.7\ninvalid")
    p, w = start(exe, "--read", bad, reader=True)
    try:
        wait(lambda: text(w, 314).startswith("Cannot open PDF"))
        assert not g.IsWindowEnabled(g.GetDlgItem(w, 312))
        print("Invalid PDF is reported and export disabled.")
    finally:
        g.PostMessage(w, c.WM_CLOSE, 0, 0)
        try:
            assert p.wait(timeout=6) == 0
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()


if __name__ == "__main__":
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as root:
        run(Path(root))
