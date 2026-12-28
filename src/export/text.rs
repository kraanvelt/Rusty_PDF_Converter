//! Read each page's content stream in drawing order. PDF files need not
//! contain a text layer. This does not attempt to recognise text in images.
use crate::check;
use anyhow::{Context, Result, bail, ensure};
use flate2::read::ZlibDecoder;
use lopdf::{Document, Object, ObjectId, Stream, content::Content, dictionary};
use std::{
    cell::Cell,
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const LIMIT: &str = "This PDF exceeds the processing limits.";
const FILTER: &str = "Unsupported PDF text stream encoding.";
const PAGE_BYTES: usize = 16 * 1024 * 1024;
const PAGE_TEXT: usize = 4 * 1024 * 1024;
const DOCUMENT_TEXT: usize = 32 * 1024 * 1024;

// Decode only text operators and character maps. Images have their own
// rendering path. A small compressed stream is not a bound on its output.
pub(super) fn append_stream(stream: &Stream, out: &mut Vec<u8>, limit: usize) -> Result<()> {
    ensure!(stream.content.len() <= limit * 2, LIMIT);
    let filters = if stream.dict.has(b"Filter") {
        stream.filters()?
    } else {
        vec![]
    };
    let remaining = limit.checked_sub(out.len()).context(LIMIT)?;
    let mut data = stream.content.as_slice();
    let decoded;
    let mut filters = filters.as_slice();
    if let [b"ASCII85Decode", rest @ ..] = filters {
        // Each character yields at most four bytes (the 'z' shorthand).
        ensure!(data.len() <= limit / 4, LIMIT);
        decoded = Stream::new(dictionary! {"Filter"=>"ASCII85Decode"}, data.to_vec())
            .decompressed_content()?;
        data = &decoded;
        filters = rest;
    }
    match filters {
        [] => {
            ensure!(data.len() <= remaining, LIMIT);
            out.extend_from_slice(data);
        }
        [b"FlateDecode"] => {
            // Predictor transforms are intended for raster data. Do not
            // interpret geometry from these dictionaries as text settings.
            if let Ok(params) = stream.dict.get(b"DecodeParms") {
                let plain = |v: &Object| match v {
                    Object::Null => true,
                    Object::Dictionary(d) => {
                        !d.has(b"Predictor")
                            || d.get(b"Predictor").and_then(Object::as_i64).ok() == Some(1)
                    }
                    _ => false,
                };
                ensure!(
                    match params {
                        Object::Array(a) => a.iter().all(plain),
                        v => plain(v),
                    },
                    FILTER
                );
            }
            ZlibDecoder::new(data)
                .take(remaining as u64 + 1)
                .read_to_end(out)?;
            ensure!(out.len() <= limit, LIMIT);
        }
        _ => bail!(FILTER),
    }
    Ok(())
}

pub(super) struct Pages {
    doc: Document,
    ids: Vec<ObjectId>,
    text_remaining: Cell<usize>,
}

impl Pages {
    pub(super) fn open(input: &Path) -> Result<Self> {
        let doc = crate::pdf::for_text(input)?;
        let ids = doc.page_iter().collect();
        Ok(Self {
            doc,
            ids,
            text_remaining: Cell::new(DOCUMENT_TEXT),
        })
    }

    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    // Walking the page tree once avoids a quadratic traversal when asking
    // lopdf for each page individually. Handle line and spacing operators
    // as well as Tj so lines within a single text object stay separate.
    pub(super) fn page(&self, index: usize, cancel: &AtomicBool) -> Result<String> {
        check(cancel)?;
        let id = *self
            .ids
            .get(index)
            .context("PDF page index is out of range.")?;
        let page_fonts = self.doc.get_page_fonts(id)?;
        ensure!(page_fonts.len() <= 512, LIMIT);
        let mut fonts = BTreeMap::new();
        let mut maps = Vec::new();
        for (k, v) in page_fonts {
            check(cancel)?;
            // lopdf reads ToUnicode while resolving a font. Verify the
            // total expanded character maps before allowing that decode.
            if let Ok(map) = v
                .get_deref(b"ToUnicode", &self.doc)
                .and_then(Object::as_stream)
            {
                append_stream(map, &mut maps, 8 * 1024 * 1024)?;
            }
            if let Ok(enc) = v.get_font_encoding_with_limit(&self.doc, 8 << 20) {
                fonts.insert(k, enc);
            }
        }
        drop(maps);
        let mut text = String::new();
        let mut encoding = None;
        let mut baseline = None::<f32>;
        let streams = self.doc.get_page_contents(id);
        ensure!(streams.len() <= 4096, LIMIT);
        let mut bytes = Vec::new();
        for stream in streams {
            check(cancel)?;
            append_stream(
                self.doc.get_object(stream)?.as_stream()?,
                &mut bytes,
                PAGE_BYTES,
            )?;
        }
        let content = Content::decode(&bytes)?;
        drop(bytes);
        let limit = PAGE_TEXT.min(self.text_remaining.get());
        for (n, op) in content.operations.iter().enumerate() {
            ensure!(text.len() <= limit, LIMIT);
            if n % 512 == 0 {
                check(cancel)?;
            }
            let values = &op.operands;
            match op.operator.as_str() {
                "Tf" => {
                    encoding = values
                        .first()
                        .and_then(|f| f.as_name().ok())
                        .and_then(|key| fonts.get(key))
                }
                "Tm" => {
                    if let Some(y) = values.get(5).and_then(|v| v.as_float().ok()) {
                        if baseline.is_some_and(|prev| (y - prev).abs() > 0.5) {
                            newline(&mut text);
                        }
                        baseline = Some(y);
                    }
                }
                "Td" | "TD" => {
                    if let Some(dy) = values.get(1).and_then(|v| v.as_float().ok()) {
                        if dy.abs() > 0.01 {
                            newline(&mut text);
                        }
                        baseline = baseline.map(|y| y + dy);
                    }
                }
                "ET" | "T*" => {
                    newline(&mut text);
                    baseline = None;
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    if matches!(op.operator.as_str(), "'" | "\"") {
                        newline(&mut text);
                    }
                    let Some(font) = encoding else { continue };
                    let Some(value) = values.last() else { continue };
                    let parts = if let Object::Array(items) = value {
                        items.as_slice()
                    } else {
                        std::slice::from_ref(value)
                    };
                    for part in parts {
                        ensure!(text.len() <= limit, LIMIT);
                        if let Object::String(bytes, _) = part {
                            ensure!(bytes.len() <= PAGE_TEXT, LIMIT);
                            text.push_str(&Document::decode_text(font, bytes)?);
                        } else if part.as_float().is_ok_and(|gap| gap < -110.0)
                            && !text.ends_with(char::is_whitespace)
                        {
                            text.push(' ');
                        }
                    }
                }
                _ => {}
            }
        }
        ensure!(text.len() <= limit, LIMIT);
        self.text_remaining
            .set(self.text_remaining.get() - text.len());
        // Keep the resulting text valid in XML 1.0, HTML and UTF-8 files.
        text.retain(|ch| {
            matches!(ch, '\t' | '\n' | '\r')
                || (!ch.is_control() && !matches!(ch, '\u{fffe}' | '\u{ffff}'))
        });
        if !text
            .chars()
            .any(|ch| !ch.is_whitespace() && !matches!(ch, '\u{fffd}' | '\u{feff}' | '\u{200b}'))
        {
            return Ok(String::new());
        }
        Ok(text.trim_end().to_string())
    }
}

fn newline(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

pub(super) fn write(input: &Path, mut out: impl Write, cancel: &AtomicBool) -> Result<()> {
    let pages = Pages::open(input)?;
    let mut found = false;
    for index in 0..pages.len() {
        let text = pages.page(index, cancel)?;
        found |= !text.is_empty();
        if index > 0 {
            out.write_all(b"\n\x0c\n")?;
        }
        out.write_all(text.as_bytes())?;
    }
    ensure!(found, "This PDF has no extractable text.");
    check(cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_decode_respects_combined_stream_budget() -> Result<()> {
        let plain = Stream::new(dictionary! {}, b"Hello".to_vec());
        let mut compressed = Stream::new(dictionary! {}, b" example ".repeat(12));
        compressed.compress()?;
        assert!(compressed.dict.has(b"Filter"));
        let mut output = Vec::new();
        append_stream(&plain, &mut output, 32)?;
        assert_eq!(
            append_stream(&compressed, &mut output, 32)
                .unwrap_err()
                .to_string(),
            LIMIT
        );
        assert!(output.len() <= 33);
        let mut output = Vec::new();
        append_stream(&compressed, &mut output, 120)?;
        assert_eq!(output, b" example ".repeat(12));
        Ok(())
    }

    #[test]
    fn avoids_treating_unknown_compressed_bytes_as_operators() {
        let opaque = Stream::new(dictionary! {"Filter"=>"Unknown"}, b"example".to_vec());
        assert_eq!(
            append_stream(&opaque, &mut Vec::new(), 120)
                .unwrap_err()
                .to_string(),
            FILTER
        );
    }
}
