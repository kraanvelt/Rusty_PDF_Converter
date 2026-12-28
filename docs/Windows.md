# Rusty PDF Converter 1.0.0 for Windows x64

Run the MSI to install Rusty PDF Converter for your Windows account. Open it from Start. To remove it, use Windows Settings > Apps. The installer keeps your default PDF reader unchanged and leaves your preferences in place when you uninstall.

For portable use, open the standalone EXE directly, or extract the ZIP into its own folder and run Rusty PDF Converter.exe. Choose a language at the top right. English is the default and the app remembers your selection.

## Create PDFs

Drop files or folders into the window. Leave the output setting alone to save each PDF next to its source, or choose a different folder. To make one document, select Combine everything into one PDF, enter a name and drag rows into order. Select Convert to PDF.

A combined file goes beside the first source unless you select another location. Folder imports skip existing PDFs in separate mode unless you select Include PDFs from folders. Combine includes them automatically, so check the list for earlier output. Existing files are preserved by numbering new copies.

Ctrl+O adds files, Ctrl+A selects the list and Delete removes selected rows from the queue. Ctrl+Enter starts or cancels. Escape requests cancellation. Completed separate PDFs stay on disk. A failed merge requires confirmation before a partial PDF is saved. Retry failed reruns failed or cancelled items and rebuilds a combined file from all its parts.

High suits everyday pictures. Maximum keeps the decoded resolution and avoids another lossy encoding step. Small file targets 150 dpi for most pictures and can reduce detail. Transparent areas use white. Animated images use the first frame. Multi-page TIFF uses all frames. A single image has a 180-megapixel processing limit.

## Read PDFs

Select Read PDF… or drop a single PDF onto the executable. Dropping PDFs into the converter queue still lets you combine them. Open PDF displays the finished file in the reader.

- Enter a page number and press Enter. Ctrl+G selects the page field. Left, Right, Page Up, Page Down, Home and End navigate.
- Use the mouse wheel to scroll or change pages. Drag a zoomed page to pan. Ctrl+wheel and the plus and minus keys zoom.
- Ctrl+0 fits the page, Ctrl+1 fits the width and Ctrl+R rotates the view. Rotation leaves the file unchanged.
- Ctrl+F enters the search field. Enter or F3 moves to the next page containing the phrase. Search works on the PDF text layer and wraps to the first match.
- Ctrl+O opens another PDF. Ctrl+E exports. Ctrl+W closes the reader. Use the three-dot menu to open the converter.
- To make this your PDF reader, move the app to its permanent folder first. Choose Make default… in the reader’s three-dot menu. Choose Rusty PDF Converter for .pdf in Windows Default apps. Moving the app later requires repeating registration. To remove registration, first choose a different PDF app and run "Rusty PDF Converter.exe" --unregister-reader from the registered folder.

## Export PDFs

Select Export PDF… in the converter or Export… in the reader. Pick a format and destination folder. Each export uses the original PDF, including the original orientation, and never replaces existing files.

- PNG or JPEG saves each page as a picture. Multiple pages go into a numbered set in a new folder.
- Word (.docx) preserves the PDF page size where supported. Click a text box or table cell to edit it. Select a separate picture to move, resize, crop or replace it.
- PowerPoint with editable text (.pptx) supports the same edits on slides. Use the Selection Pane to reach overlapping objects in either app. Longer edits and font substitutions can change the layout.
- PowerPoint as pictures (.pptx) keeps the original page lettering in the picture. Use it for a fixed appearance. Both choices fit each page to a separate slide without stretching or cropping.
- HTML saves a single offline page with embedded pictures, positioned selectable text and print page sizes.
- Text (.txt) extracts plain text from the original text layer in drawing order.

Word and editable PowerPoint recognise regular grids and repeated shaded rows with aligned, single-line cells. Complex tables may keep their labels in separate text boxes. The converter separates unobscured rectangular pictures at page rendering resolution. Masked, clipped and overlapping graphics may stay in the background.

Word, editable PowerPoint and HTML can use an image of the entire page for scans, unsupported layouts, and potentially hidden or obscured text. Images require separate OCR to make text searchable. Review sensitive exports before sharing. This app does not redact documents.

The reader is for viewing. Password-protected PDFs, editing, form filling and digital signing are outside its scope. Merging creates a new PDF and does not retain the validity of original signatures.

## Other software and privacy

Common pictures, HEIC, PDFs and the six export formats work locally on Windows. Camera RAW requires the approved 64-bit LibRaw decoder and its runtime files in resources\images beside the executable. Office files need Microsoft Office or LibreOffice. Legacy Word, Excel, PowerPoint, XLSB and RTF require LibreOffice. The Advanced menu controls rendering and spreadsheet fitting. HTML, Markdown, text, email, EPUB, CSV and SVG use Edge, Chrome or Brave. EML lists attachment names without converting them.

## When a file is blocked

Choose regular files and destinations on a local drive. Copy documents from a network share to a local folder first. Linked folders, device paths and alternate streams are excluded.

- PDFs can keep ordinary form fields, internal navigation and click-to-open web links. Copying and merging reject detected scripts, file-launch actions, attachments and unsafe links. The reader displays page images and does not follow links. When a trusted document cannot be merged, you can try exporting its visible pages to PNG and converting those images. This loses selectable text, form behaviour and signatures. Keep the original.
- Office conversion checks packages for macros, external data, embedded objects and excessive expansion. It accepts ordinary formulas and inspects embedded chart spreadsheets. A macro-enabled extension alone does not disqualify a document. Word template links are removed from a temporary copy where possible. Older binary Office files and RTF require a private LibreOffice profile with macros and link updates disabled. The first LibreOffice conversion in a session prints a tiny private font sample. If a Liberation font loses its text while the control line prints, the private profile substitutes a Windows font. This can change the layout. For a blocked document, ask the author for a standalone copy with static values and embedded pictures.
- Web pages and Markdown print as static content. Scripts, remote pictures and interactive features can be omitted. Ordinary relative raster images inside the document folder are supported within size limits. Windows internet-marked pages cannot pull in adjacent images. Keep untrusted files away from private pictures.
- Resource limits include 512 MiB per PDF or bitmap input, 256 MiB per Office input, 128 MiB per EPUB, 32 MiB for most text and web inputs, 8 MiB for Markdown, 180 megapixels per picture and 10,000 PDF pages. Complex documents can hit lower parser, memory or time limits. Split a large job into smaller parts if necessary.

PDF and picture decoding runs in separate processes with Windows job limits, timeouts and restrictions on child processes and dynamic code. These workers still run as your Windows account. Office and browser engines have their own security and network behaviour. Keep the app, Windows and your rendering software up to date. File checks cannot certify that an input or output is safe.

Pictures may retain location data. Preferences and the last output folder are stored in settings.json beside the executable, or under %LOCALAPPDATA%\Rusty PDF Converter in a folder specific to this installation. Share a new ZIP without local settings.

See usage.txt for automation options, LICENSE for the MIT licence and THIRD-PARTY-NOTICES.txt for dependency notices.
