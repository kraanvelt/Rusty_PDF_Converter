"""Generated, non-executable compatibility cases for the packaged Windows app.

Run with pikepdf, pypdfium2 and Pillow. Pass --libreoffice to also check
the installed LibreOffice using a synthetic RTF file and temporary profile.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import pikepdf
import pypdfium2 as pdfium
from PIL import Image


ROOT = Path(__file__).resolve().parents[1]
NAME = "Rusty PDF Converter"
EXE = Path(os.environ.get("PDFCONV_EXE", ROOT / "dist" / NAME / f"{NAME}.exe")).resolve()
OFFICE = "--libreoffice" in sys.argv
if OFFICE:
    sys.argv.remove("--libreoffice")


def invoke(work, *args, expected=0):
    result = subprocess.run(
        [EXE, *args], cwd=work, timeout=150, capture_output=True,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if result.returncode != expected:
        raise AssertionError((result.returncode, result.stdout, result.stderr))


class Compatibility(unittest.TestCase):
    def test_attachment_blocks_republication_but_allows_static_export(self):
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            Image.new("RGB", (80, 60), "navy").save(work / "cover.png")
            invoke(work, "--convert", "cover.png")
            with pikepdf.open(work / "cover.pdf") as doc:
                doc.attachments["note.txt"] = b"Harmless meeting note"
                doc.save(work / "note.pdf")
            original = (work / "note.pdf").read_bytes()
            invoke(work, "--convert", "--combine", "book", "cover.png", "note.pdf", expected=1)
            self.assertFalse((work / "book.pdf").exists())
            invoke(work, "--export", "png", "note.pdf", "-o", "pages")
            with Image.open(work / "pages" / "note.png") as page:
                self.assertLess(page.convert("RGB").getpixel((page.width // 2, page.height // 2))[0], 20)
            self.assertEqual(original, (work / "note.pdf").read_bytes())

    @unittest.skipUnless(OFFICE, "Pass --libreoffice to check the installed renderer")
    def test_visible_mixed_font_text(self):
        sample = (
            r"{\rtf1\ansi\deff0{\fonttbl{\f0 Liberation Serif;}{\f1 Liberation Sans;}"
            r"{\f2 Liberation Mono;}{\f3 Arial;}}\f0\fs24 Meeting notes\par"
            r"\f1 Sales forecast\par\f2 Estimate 42\par\f3 Appendix A\par}"
        )
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            (work / "notes.rtf").write_text(sample, encoding="ascii")
            invoke(work, "--convert", "--engine", "libreoffice", "notes.rtf")
            with pdfium.PdfDocument(work / "notes.pdf") as pdf:
                self.assertEqual(len(pdf), 1)
                page = pdf[0]
                text = " ".join(page.get_textpage().get_text_bounded().split())
                self.assertEqual(text, "Meeting notes Sales forecast Estimate 42 Appendix A")
                image = page.render(scale=1).to_pil().convert("L")
                self.assertGreater(sum(px < 240 for px in image.tobytes()), 100)


if __name__ == "__main__":
    unittest.main()
