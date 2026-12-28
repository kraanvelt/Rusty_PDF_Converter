"""Live local web conversion checks for Windows, with generated inputs only.

Run python tests/web_check.py after a release build with Pillow, pikepdf and
pypdfium2 installed. Set PDFCONV_EXE to exercise a specific build.
"""

from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest

import pikepdf
from PIL import Image
import pypdfium2 as pdfium


ROOT = Path(__file__).resolve().parents[1]
NAME = "Rusty PDF Converter"
PACKAGED = ROOT / "dist" / NAME / f"{NAME}.exe"
RELEASE = ROOT / "target" / "release" / "rusty-pdf-converter.exe"
EXE = Path(os.environ.get("PDFCONV_EXE", PACKAGED if PACKAGED.is_file() else RELEASE)).resolve()
GREEN = (15, 170, 90)


class Sentinel(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_error(404)


class LocalServer(HTTPServer):
    def get_request(self):
        connection, origin = super().get_request()
        connection.settimeout(2)
        self.connections += 1
        return connection, origin


class WebCheck(unittest.TestCase):
    def test_static_documents(self):
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            Image.new("RGB", (96, 50), GREEN).save(work / "photo.png")
            with LocalServer(("127.0.0.1", 0), Sentinel) as server:
                server.connections = 0
                outside = f"http://127.0.0.1:{server.server_port}/outside.png"
                sources = {
                    "report.html": '<h1>ReportHeading</h1><img src="photo.png">'
                                   f'<img src="{outside}">'
                                   "<script>document.write('ScriptPrinted')</script>",
                    "notes.md": "# NotesHeading\n\n![Photo](photo.png)\n",
                    "shape.svg": '<svg xmlns="http://www.w3.org/2000/svg" width="96" height="50">'
                                 '<rect width="96" height="50" fill="#0faa5a"/></svg>',
                    "rows.csv": "Item,Count\nPears,27\n",
                    "letter.eml": "From: Example <a@example.invalid>\nSubject: LetterTitle\n"
                                  "Content-Type: text/plain; charset=utf-8\n\nLetterBody\n",
                }
                for filename, content in sources.items():
                    (work / filename).write_text(content, encoding="utf-8")
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    result = subprocess.run(
                        [EXE, "--convert", "--language", "en", "--log", "run.log",
                         "-o", "out", *sources], cwd=work, timeout=150, capture_output=True,
                    )
                finally:
                    server.shutdown()
                    thread.join()
                self.assertEqual(server.connections, 0, "External image triggered a loopback connection")
            log = work / "run.log"
            self.assertEqual(result.returncode, 0, log.read_text("utf-8") if log.exists() else result.stderr)
            for stem, labels in {
                "report": ["ReportHeading"], "notes": ["NotesHeading"], "shape": [],
                "rows": ["Pears", "27"], "letter": ["LetterTitle", "LetterBody"],
            }.items():
                with self.subTest(document=stem):
                    path = work / "out" / f"{stem}.pdf"
                    with pikepdf.Pdf.open(path, attempt_recovery=False) as pdf:
                        self.assertEqual(len(pdf.pages), 1)
                        self.assertFalse(pdf.check_pdf_syntax())
                    with pdfium.PdfDocument(path) as doc:
                        page = doc[0]
                        text = "".join(page.get_textpage().get_text_bounded().split())
                        self.assertNotIn("ScriptPrinted", text)
                        for label in labels:
                            self.assertIn(label, text)
                        if stem in ("report", "notes", "shape"):
                            bitmap = page.render(scale=1)
                            image = bitmap.to_pil().convert("RGB")
                            green_samples = sum(
                                max(abs(c - ref) for c, ref in zip(image.getpixel((x, y)), GREEN)) < 16
                                for y in range(0, image.height, 4)
                                for x in range(0, image.width, 4)
                            )
                            self.assertGreater(green_samples, 20, "Expected a visible green image")


if __name__ == "__main__":
    unittest.main()
