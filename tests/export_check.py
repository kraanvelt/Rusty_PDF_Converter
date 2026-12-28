"""Exercise PDF exports on Windows using only generated documents.

Install pikepdf and Pillow, then run python tests/export_check.py after a
release build. Set PDFCONV_EXE to test a specific executable instead.
"""

import html
from io import BytesIO
import os
from pathlib import Path
import posixpath
import re
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
from zipfile import ZipFile

import pikepdf
from PIL import Image, ImageDraw


ROOT = Path(__file__).resolve().parents[1]
NAME = "Rusty PDF Converter"
PACKAGED = ROOT / "dist" / NAME / f"{NAME}.exe"
RELEASE = ROOT / "target" / "release" / "rusty-pdf-converter.exe"
EXE = Path(os.environ.get("PDFCONV_EXE", PACKAGED if PACKAGED.is_file() else RELEASE)).resolve()
LABELS = ["Alpha <tag> & Beta", "Gamma 2042"]
COLORS = [(255, 0, 0), (0, 0, 255)]
SCAN_COLOR = (20, 180, 60)
REL = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}"


def make_pages(path):
    """Two 4 × 3 inch pages with a base-14 font and distinct vector artwork."""
    with pikepdf.Pdf.new() as pdf:
        font = pdf.make_indirect(pikepdf.Dictionary(
            Type=pikepdf.Name.Font, Subtype=pikepdf.Name.Type1,
            BaseFont=pikepdf.Name.Helvetica, Encoding=pikepdf.Name.WinAnsiEncoding,
        ))
        for label, color in zip(LABELS, COLORS):
            page = pdf.add_blank_page(page_size=(288, 216))
            page.Resources = pikepdf.Dictionary(Font=pikepdf.Dictionary(F1=font))
            rgb = " ".join(str(c // 255) for c in color)
            drawing = f"q {rgb} rg 48 60 192 96 re f Q\n"
            text = f"BT /F1 16 Tf 24 172 Td ({label}) Tj ET\n"
            page.Contents = pdf.make_stream((drawing + text).encode("ascii"))
        pdf.save(path)


def make_scan(path):
    with Image.new("RGB", (288, 216), "white") as image:
        draw = ImageDraw.Draw(image)
        draw.text((24, 32), "Pixels only", fill="black")
        draw.rectangle((48, 60, 240, 156), fill=SCAN_COLOR)
        image.save(path, "PDF", resolution=72, quality=95)


def snapshot(folder):
    return {p.relative_to(folder): p.read_bytes() if p.is_file() else None
            for p in folder.rglob("*")}


def related(archive, part="", rel_id=None):
    """Follow an OOXML relationship, so orphaned media cannot pass the test."""
    folder, name = posixpath.split(part)
    refs = ET.fromstring(archive.read(posixpath.join(folder, "_rels", name + ".rels")))
    if rel_id is None:
        target, = [r.attrib["Target"] for r in refs if r.attrib["Type"].endswith("/officeDocument")]
    else:
        target, = [r.attrib["Target"] for r in refs if r.attrib["Id"] == rel_id]
    return posixpath.normpath(posixpath.join(folder, target)).lstrip("/")


class ExportTests(unittest.TestCase):
    def setUp(self):
        if not EXE.is_file():
            self.fail(f"Build the converter or set PDFCONV_EXE. Missing {EXE}")
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.inputs = self.root / "input"
        self.inputs.mkdir()
        self.pages = self.inputs / "Värvid & text.pdf"
        self.scan = self.inputs / "Scan.pdf"
        self.invalid = self.inputs / "Invalid.pdf"
        make_pages(self.pages)
        make_scan(self.scan)
        self.invalid.write_bytes(b"%PDF-1.7\nThis is not a PDF.\n")
        self.originals = snapshot(self.inputs)

    def export(self, source, fmt, expected=0):
        out = self.root / f"output {fmt}"
        before = snapshot(out)
        result = subprocess.run(
            [EXE, "--export", fmt, source, "-o", out],
            cwd=self.root, capture_output=True, timeout=45,
        )
        self.assertEqual(snapshot(self.inputs), self.originals, "Input files changed")
        self.assertEqual(result.returncode, expected, (result.stdout, result.stderr))
        if expected:
            self.assertEqual(snapshot(out), before, "Failed export left partial files")
        else:
            self.assertFalse(list(out.glob(".~export-*")), "Staging files remain")
        return out

    def check_image(self, source, color, fmt="JPEG", heading_visible=True):
        with Image.open(source) as image:
            self.assertEqual(image.format, fmt)
            image.load()
            self.assertEqual(image.size, (768, 576))  # 4 × 3 inches at 192 dpi
            rgb = image.convert("RGB")
            for point, expected in [((384, 288), color), ((10, 10), (255, 255, 255))]:
                for actual, wanted in zip(rgb.getpixel(point), expected):
                    self.assertAlmostEqual(actual, wanted, delta=24)
            heading = rgb.crop((0, 0, 768, 144)).convert("L")
            if heading_visible:
                self.assertLess(heading.getextrema()[0], 120, "Missing page label")
            else:
                self.assertGreater(heading.getextrema()[0], 245, "Duplicate text baked into artwork")
                self.assertEqual([(x, y) for _, x, y, _ in image.layer], [(1, 1)] * 3)

    def test_images(self):
        for fmt, codec in [("png", "PNG"), ("jpg", "JPEG")]:
            with self.subTest(fmt=fmt):
                out = self.export(self.pages, fmt)
                album = out / f"{self.pages.stem} ({fmt.upper()})"
                self.assertEqual(list(out.iterdir()), [album])
                images = sorted(album.iterdir())
                self.assertEqual([p.name for p in images], [f"001.{fmt}", f"002.{fmt}"])
                for image, color in zip(images, COLORS):
                    self.check_image(image, color, codec)
                self.export(self.scan, fmt)
                self.check_image(out / f"Scan.{fmt}", SCAN_COLOR, codec)

    def test_text_and_html(self):
        out = self.export(self.pages, "txt")
        text = (out / self.pages.with_suffix(".txt").name).read_text("utf-8")
        self.assertEqual([page.strip() for page in text.split("\f")], LABELS)
        out = self.export(self.pages, "html")
        markup = (out / self.pages.with_suffix(".html").name).read_text("utf-8")
        self.assertIn("Alpha &lt;tag&gt; &amp; Beta", markup)
        sections = re.findall(r"<section\b[^>]*>(.*?)</section>", markup, re.S)
        labels = [html.unescape(s) for s in re.findall(r"<text\b[^>]*>(.*?)</text>", markup)]
        self.assertEqual(labels, LABELS)
        self.assertEqual(len(sections), 2)
        for section in sections:
            self.assertIn('font-size="16.0000"', section)
            self.assertIn('data:image/jpeg;base64,', section)
            self.assertIn('viewBox="0 0 288.0000 216.0000"', section)
        self.assertIn("default-src 'none'", markup)
        self.assertNotIn("<script", markup.lower())
        self.export(self.scan, "html")
        scan = (out / "Scan.html").read_text("utf-8")
        self.assertIn("data:image/jpeg;base64,", scan)
        self.assertNotIn("<text ", scan)

    def check_embedded(self, archive, part, xml, color):
        images = xml.findall(".//{*}blip")
        self.assertEqual(len(images), 1)
        image = related(archive, part, images[0].attrib[REL + "embed"])
        self.check_image(BytesIO(archive.read(image)), color)

    def test_word(self):
        for source in [self.pages, self.scan]:
            with self.subTest(source=source.name):
                out = self.export(source, "docx")
                with ZipFile(out / source.with_suffix(".docx").name) as archive:
                    self.assertIsNone(archive.testzip())
                    main = related(archive)
                    self.assertEqual(main, "word/document.xml")
                    doc = ET.fromstring(archive.read(main))
                    sections = doc.findall(".//{*}sectPr")
                    self.assertEqual(len(doc.findall(".//{*}blip")), len(sections))
                    if source == self.pages:
                        self.assertEqual(len(doc.findall(".//{*}txbxContent")), 2)
                        self.assertEqual(len(sections), 2)
                        self.assertEqual([t.text for t in doc.iterfind(".//{*}t")], LABELS)
                    else:
                        self.assertEqual(len(sections), 1)
                        self.check_embedded(archive, main, doc, SCAN_COLOR)

    def test_slides(self):
        out = self.export(self.pages, "pptx")
        with ZipFile(out / self.pages.with_suffix(".pptx").name) as archive:
            self.assertIsNone(archive.testzip())
            main = related(archive)
            self.assertEqual(main, "ppt/presentation.xml")
            slides = ET.fromstring(archive.read(main)).findall(".//{*}sldId")
            self.assertEqual(len(slides), 2)
            for slide, color, label in zip(slides, COLORS, LABELS):
                part = related(archive, main, slide.attrib[REL + "id"])
                xml = ET.fromstring(archive.read(part))
                self.assertEqual([t.text for t in xml.findall(".//{*}sp/{*}txBody//{*}t")], [label])
                self.assertEqual(xml.find(".//{*}cNvSpPr").get("txBox"), "1")
                image, = xml.findall(".//{*}blip")
                media = related(archive, part, image.attrib[REL + "embed"])
                self.check_image(BytesIO(archive.read(media)), color, heading_visible=False)

    def test_picture_slides_use_pptx_extension_and_preserve_content(self):
        out = self.export(self.pages, "pptx-image")
        original = out / self.pages.with_suffix(".pptx").name
        with ZipFile(original) as archive:
            main = related(archive)
            slides = ET.fromstring(archive.read(main)).findall(".//{*}sldId")
            self.assertEqual(len(slides), 2)
            for slide, color in zip(slides, COLORS):
                part = related(archive, main, slide.attrib[REL + "id"])
                xml = ET.fromstring(archive.read(part))
                self.assertFalse(xml.findall(".//{*}t"))
                self.check_embedded(archive, part, xml, color)
        data = original.read_bytes()
        self.export(self.pages, "pptx-image")
        self.assertEqual(original.read_bytes(), data)
        self.assertTrue((out / f"{self.pages.stem} (1).pptx").is_file())

    def test_existing_files_and_folders_are_preserved(self):
        for fmt in ("txt", "png"):
            with self.subTest(fmt=fmt):
                out = self.export(self.pages, fmt)
                original, = out.iterdir()
                marker = original / "001.png" if original.is_dir() else original
                marker.write_bytes(b"Existing user data")
                self.export(self.pages, fmt)
                self.assertEqual(marker.read_bytes(), b"Existing user data")
                duplicate, = set(out.iterdir()) - {original}
                if fmt == "txt":
                    self.assertIn(LABELS[1], duplicate.read_text("utf-8"))
                else:
                    self.check_image(duplicate / "002.png", COLORS[1], "PNG")

    def test_failed_exports_leave_no_partial_output(self):
        for fmt in ("txt", "html", "png", "jpg", "docx", "pptx", "pptx-image"):
            with self.subTest(fmt=fmt):
                self.export(self.invalid, fmt, expected=1)
                if fmt == "txt":
                    self.export(self.scan, fmt, expected=1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
