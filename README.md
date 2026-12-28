<p align="center"><img src="resources/app.svg" width="88" alt=""></p>

# Rusty PDF Converter

**Drop files. Get PDFs.** Turn a folder of receipts into one expense report, save a set of photos as individual PDFs, or combine a document, a spreadsheet and a few images in the order you choose.

Rusty PDF Converter is a lightweight, portable PDF reader and converter for Windows, written in Rust. Open a PDF to read it, find a page or export it to Word, PowerPoint, PNG, JPEG, text or HTML. It processes files on your PC. There is no account, upload step or subscription.

**Version 1.0.0** · Windows x64 · 20 interface languages · [MIT licence](LICENSE) · [Eesti keeles](LOEMIND.md)

[**Windows installer (.msi)**](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64-setup.msi) · [**Portable executable (.exe)**](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64-portable.exe) · [Portable ZIP with guides](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/RustyPDFConverter-1.0.0-windows-x64.zip) · [Checksums](https://github.com/kraanvelt/Rusty_PDF_Converter/releases/download/v1.0.0/SHA256SUMS.txt)

![The Windows app with five files arranged for a combined travel PDF](docs/windows.png)

## Get started

1. Run the MSI and open **Rusty PDF Converter** from Start, or save the portable EXE to a folder you can write to and open it directly. For the ZIP, extract the folder first.
2. Drop files or folders into the window. Drag rows or use the arrows to set the order.
3. Choose a destination. Leave **Combine everything into one PDF** unchecked for separate files, or select it and name your combined PDF.
4. Select **Convert to PDF**. A failed item shows its error and can be retried. Existing files keep their names. The app numbers new copies to avoid overwriting them.

The installer adds a Start menu shortcut for your Windows account and an entry under **Settings → Apps**. It leaves your default PDF reader unchanged. You can uninstall from Settings. Your preferences stay in place. To see the bundled licences from the standalone executable, run it with `--licenses` and redirect the output to a file.

The interface starts in English. Select a language at the top right to switch immediately. The app remembers your choice, including when it must store preferences in your Windows profile.

[Windows guide and shortcuts](docs/Windows.md) · [Command-line options](usage.txt) · [Full list of recognised extensions](src/types.json)

## Read and export PDFs

Select **Read PDF…** or open a single PDF with the app in Explorer. Use the arrows or enter a page number. Zoom with Ctrl and the mouse wheel, drag to pan, rotate with Ctrl+R or switch between fitting the page and fitting its width. Ctrl+F finds matching pages in the PDF text layer. Enter or F3 moves to the next matching page.

![Reader with page navigation, fit controls, rotate, export and text search](docs/reader.png)

To use Rusty PDF Converter as your reader, put the app in a permanent folder. In the reader, choose **••• → Make default…**. Select Rusty PDF Converter for `.pdf` in Windows Default apps. Registration is per user. Windows keeps your current choice until you change it.

Choose **Export PDF…** from the converter or **Export…** in the reader. Select a format and an output folder. These exports work without Office.

| Format | Result |
| --- | --- |
| PNG or JPEG | One image per page, numbered in a new folder for multi-page PDFs |
| Word (.docx) | Editable text boxes, native tables and separate pictures where supported, with the original paper size and orientation where Word allows |
| PowerPoint with editable text (.pptx) | One slide per page, with editable text, table cells and pictures where supported |
| PowerPoint as pictures (.pptx) | One rendered picture per slide for a fixed appearance |
| HTML | A single offline web page with selectable, positioned text, embedded artwork and print page sizes |
| Text (.txt) | Plain text in PDF drawing order with page boundaries |

Export uses the original pages. View rotation leaves the source and exports unchanged. In Word and editable PowerPoint, click inside a recognised table to edit a cell, or select a picture to move, resize, crop or replace it. Use the Selection Pane to reach overlapping objects. Repeated pictures can share storage while each placement remains independent.

The converter recognises regular grids and aligned rows with repeated shading. Each occupied cell must fit on one line. Merged cells, complex layouts and unmarked columns can retain positioned text over the original artwork. Unobscured rectangular pictures are taken from the visible page render at export resolution. Masked, overlapping or clipped images can stay in the artwork. Fonts and Office layout can change spacing slightly. Review longer edits for overflow.

Both PowerPoint choices use the first page to set the slide proportions and centre other pages without stretching. Choose **PowerPoint with editable text** to revise text, pictures and tables. Choose **PowerPoint as pictures** to keep the full rendering of each page, including the original lettering.

Scanned pages and pages with unsupported text positioning, clipping or overlapping artwork can be exported as complete pictures. Those pages need separate OCR to make their text editable. No OCR, scripts, external fonts, or online conversion service are required to view the output. Exporting does not guarantee redaction. Verify sensitive files before sharing, especially TXT exports that read the original text layer.

This basic reader does not edit PDF files or fill forms.

## What can I convert?

| Input | What you need |
| --- | --- |
| Pictures including JPEG, PNG, HEIC, AVIF, TIFF, WebP, BMP, GIF, PSD and JPEG 2000 | Built in |
| PDFs to copy or combine | Built in |
| Camera RAW including DNG, CR2, CR3, ARW and NEF | Optional [LibRaw setup](#camera-raw) and support for your camera model |
| Modern Word, Excel and PowerPoint documents | Microsoft Office or LibreOffice |
| RTF, older Office files, XLSB, OpenDocument, Visio and Publisher | LibreOffice, with some OpenDocument formats also supported in Microsoft Office |
| HTML, SVG, Markdown, text, source code, CSV, TSV, EML and EPUB | An installed copy of Microsoft Edge, Google Chrome or Brave |

You only need the additional software for the formats that use it. Password-protected or DRM-protected files may fail. Merging creates a new PDF and invalidates the original documents’ digital signatures.

### Choose a picture quality

- **High** is the default for everyday use. Compatible JPEGs can pass through unchanged.
- **Maximum** keeps the decoded picture at its original resolution and avoids adding lossy compression.
- **Small file** targets 150 dpi for most pictures. It can downsample and use JPEG compression. A simple graphic may be smaller in Maximum mode.

Office documents keep their own page layouts. Their rendering engines determine the available export settings.

### Privacy and local files

The converter has no upload service or telemetry. JPEG metadata, including location, can survive conversion. Choose regular files and destinations on a local drive. Copy documents from a network share to a local folder first. Linked folders, device paths and alternate streams are excluded.

- **PDFs** can keep ordinary form fields, internal navigation and click-to-open web links. Copying and merging reject detected scripts, file-launch actions, attachments and unsafe links. The reader displays page images and does not follow links. When a trusted document cannot be merged, you can try exporting its visible pages to PNG and converting those images. This loses selectable text, form behaviour and signatures. Keep the original.
- **Office** conversion checks packages for macros, external data, embedded objects and excessive expansion. It accepts ordinary formulas and inspects embedded chart spreadsheets. A macro-enabled extension alone does not disqualify a document. Word template links are removed from a temporary copy where possible. Older binary Office files and RTF require a private LibreOffice profile with macros and link updates disabled. The first LibreOffice conversion in a session prints a tiny private font sample. If a Liberation font loses its text while the control line prints, the private profile substitutes a Windows font. This can change the layout. For a blocked document, ask the author for a standalone copy with static values and embedded pictures.
- **Web pages and Markdown** print as static content. Scripts, remote pictures and interactive features can be omitted. Ordinary relative raster images inside the document folder are supported within size limits. Windows internet-marked pages cannot pull in adjacent images. Keep untrusted files away from private pictures.
- **Resource limits** include 512 MiB per PDF or bitmap input, 256 MiB per Office input, 128 MiB per EPUB, 32 MiB for most text and web inputs, 8 MiB for Markdown, 180 megapixels per picture and 10,000 PDF pages. Complex documents can hit lower parser, memory or time limits. Split a large job into smaller parts if necessary.

PDF and picture decoding runs in separate processes with Windows job limits, timeouts and restrictions on child processes and dynamic code. These workers still run as your Windows account. Office and browser engines have their own security and network behaviour. Keep the app, Windows and your rendering software up to date. File checks cannot certify that an input or output is safe.

The app saves preferences, including the output folder, in `settings.json` beside the executable when writable. Otherwise it uses a per-installation folder under `%LOCALAPPDATA%\Rusty PDF Converter`. Share a fresh release ZIP to keep your settings private.

## Use the command line

This PowerShell example combines two photos and waits for the result. Run it from the extracted folder with the example filenames replaced by your own.

```powershell
$job = Start-Process -FilePath '.\Rusty PDF Converter.exe' -Wait -PassThru -ArgumentList '--convert --combine "Trip" --quality high --log "trip-run.txt" "Cover.jpg" "Lake.heic"'
$job.ExitCode
```

Use a new .log, .txt or .tsv filename for each run.

To export a PDF or open the reader explicitly, use

```powershell
Start-Process '.\Rusty PDF Converter.exe' -Wait -ArgumentList '--export docx "Trip.pdf" -o "Exports"'
Start-Process '.\Rusty PDF Converter.exe' -ArgumentList '--read "Trip.pdf"'
```

For PowerPoint, use --export pptx for editable text or --export pptx-image for a full-page picture on every slide. Both save a .pptx file.

The CLI defaults to English and A4 independently of the window settings. Pass `--language et` for Estonian. Exit codes are `0` for complete, `1` for incomplete or cancelled, and `2` for argument or logging errors.

## Build from source

The first build downloads the locked crates and a pinned upstream Syntect Git revision for its updated syntax data format. Use Windows x64, stable Rust with the MSVC toolchain, Visual Studio C++ Build Tools, a Windows SDK and PowerShell. From the project root, run

```powershell
.\build.ps1
```

Find the app in `dist\Rusty PDF Converter` and the portable ZIP in `dist`. Use `-Offline` if the locked dependencies are already cached. The standard package excludes optional native libraries and office suites. The app itself requires no installed Rust or Python runtime.

To prepare the standalone EXE, per-user MSI and SHA-256 checksums, run the following after a standard build. This packaging step uses Python 3.11 or later, Windows Installer and the Windows cabinet tool.

```powershell
python scripts/package_windows.py
```

### Camera RAW

For RAW support, use the tested 64-bit LibRaw 0.22.2 build. The application verifies the hashes in [TRUSTED_SHA256.txt](resources/images/TRUSTED_SHA256.txt), compiled into the executable. To use a different compatible build, verify its origin, update the hashes in the source tree and rebuild. Put `raw_r.dll` and its required Windows runtime libraries in `resources\images` **beside the executable**, then restart the app. See the [native component notes](resources/images/THIRD-PARTY.txt) for the tested build and upstream sources.

For local packaging, `.\build.ps1 -WithRaw` takes those files from the source tree’s `resources\images` folder. The optional `-WithLibreOffice` switch copies a local LibreOffice installation. Verify the applicable distribution terms and include the required notices and sources before sharing optional components. The default build needs neither switch.

## Languages

English, Estonian, Arabic, German, Spanish, French, Hindi, Indonesian, Italian, Japanese, Korean, Dutch, Polish, Brazilian Portuguese, Russian, Turkish, Ukrainian, Vietnamese, Simplified Chinese and Traditional Chinese.

To improve a translation, edit its [catalogue](src/locales). Keep placeholders such as `{name}` intact. The tests check every key and placeholder against the other languages. External application errors may appear in their original language.

## Development and tests

```powershell
cargo fmt --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked
```

The Rust tests generate their inputs locally. Optional Windows UI checks in [tests/ui_check.py](tests/ui_check.py) use Python with Pillow, pikepdf and pywin32. Run `python tests/ui_check.py` after packaging to exercise all 20 language choices, restarting, retrying and combining files. Run `python tests/reader_check.py` for offscreen reader controls and `python tests/export_check.py` for all six formats. Run `python tests/web_check.py` with pypdfium2 and a supported browser to check static content, local pictures and a blocked loopback request. Run `python tests/compatibility_check.py --libreoffice` to verify attachment handling and mixed-font output. The tests use generated documents and temporary folders.

For the icon, [app.svg](resources/app.svg) is the editable source and [app.ico](resources/app.ico) contains ten Windows sizes. If you edit the SVG, install `playwright-core` for Node, set `CHROMIUM_EXE` to a local Chromium executable and run `node scripts/render-icon.cjs` before rebuilding.

## Licence

The project’s own code and icon are available under the [MIT licence](LICENSE). The [third-party notices](resources/THIRD-PARTY-NOTICES.txt) cover dependencies under their respective licences. Regenerate them after dependency updates with `python scripts/licenses.py resources` on Windows using a populated Cargo cache.
