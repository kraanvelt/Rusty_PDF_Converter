//! Map document font names to known local faces, never load a font from
//! a document or pass a PDF-supplied name through to XML or CSS.
use super::{LIMIT, Pdf, UNSUPPORTED};
use anyhow::{Context, Result, ensure};
use lopdf::{Dictionary, Encoding, Object};
use std::collections::BTreeMap;

pub(super) struct Font<'a> {
    pub face: &'static str,
    pub bold: bool,
    pub italic: bool,
    encoding: Encoding<'a>,
    double: bool,
    widths: BTreeMap<u16, f64>,
    default: Option<f64>,
}

fn face(name: &str) -> &'static str {
    for (key, family) in [
        ("calibri", "Calibri"),
        ("cambria", "Cambria"),
        ("georgia", "Georgia"),
        ("consolas", "Consolas"),
        ("courier", "Courier New"),
        ("mono", "Courier New"),
        ("times", "Times New Roman"),
        ("serif", "Times New Roman"),
        ("garamond", "Garamond"),
        ("segoe", "Segoe UI"),
        ("verdana", "Verdana"),
        ("tahoma", "Tahoma"),
        ("trebuchet", "Trebuchet MS"),
        ("arialnarrow", "Arial Narrow"),
        ("palatino", "Palatino Linotype"),
        ("bookantiqua", "Book Antiqua"),
        ("aptos", "Aptos"),
        ("yugothic", "Yu Gothic"),
        ("simsun", "SimSun"),
        ("yahei", "Microsoft YaHei"),
        ("meiryo", "Meiryo"),
    ] {
        if name.contains(key) {
            return family;
        }
    }
    "Arial"
}

fn code(obj: &Object) -> Result<u16> {
    Ok(u16::try_from(obj.as_i64()?)?)
}
fn units(n: &Object) -> Result<f64> {
    let v = f64::from(n.as_float()?);
    ensure!((0.0..=5000.0).contains(&v), UNSUPPORTED);
    Ok(v / 1000.0)
}
impl<'a> Font<'a> {
    pub fn new(pdf: &'a Pdf, d: &'a Dictionary) -> Result<Self> {
        let name =
            String::from_utf8_lossy(d.get_deref(b"BaseFont", pdf)?.as_name()?).to_ascii_lowercase();
        let name = name.rsplit('+').next().context(UNSUPPORTED)?;
        let subtype = d.get(b"Subtype")?.as_name()?;
        let double = subtype == b"Type0";
        ensure!(
            !matches!(subtype, b"Type3") && !name.contains("dingbats") && !name.contains("symbol"),
            UNSUPPORTED
        );
        let encoding = d.get_font_encoding_with_limit(pdf, 4 << 20)?;
        let mut widths = BTreeMap::new();
        let mut default = None;
        if double {
            ensure!(
                d.get_deref(b"Encoding", pdf)?.as_name()? == b"Identity-H" && d.has(b"ToUnicode"),
                UNSUPPORTED
            );
            let child = d
                .get_deref(b"DescendantFonts", pdf)?
                .as_array()?
                .first()
                .context(UNSUPPORTED)?;
            let cid = pdf.dereference(child)?.1.as_dict()?;
            default = Some(
                cid.get_deref(b"DW", pdf)
                    .ok()
                    .map(units)
                    .transpose()?
                    .unwrap_or(1.),
            );
            if let Ok(w) = cid.get_deref(b"W", pdf) {
                let mut it = w.as_array()?.iter();
                let mut budget = 65536;
                while let Some(start) = it.next() {
                    let first = code(start)?;
                    let next = pdf.dereference(it.next().context(UNSUPPORTED)?)?.1;
                    if let Ok(list) = next.as_array() {
                        ensure!(list.len() <= budget, LIMIT);
                        budget -= list.len();
                        for (i, width) in list.iter().enumerate() {
                            widths.insert(
                                first.checked_add(u16::try_from(i)?).context(LIMIT)?,
                                units(width)?,
                            );
                        }
                    } else {
                        let last = code(next)?;
                        let width = units(it.next().context(UNSUPPORTED)?)?;
                        ensure!(last >= first && usize::from(last - first) < budget, LIMIT);
                        budget -= usize::from(last - first) + 1;
                        for k in first..=last {
                            widths.insert(k, width);
                        }
                    }
                }
            }
        } else if let Ok(w) = d.get_deref(b"Widths", pdf) {
            let first = code(d.get(b"FirstChar")?)?;
            let list = w.as_array()?;
            ensure!(list.len() <= 256, LIMIT);
            for (i, width) in list.iter().enumerate() {
                widths.insert(first.checked_add(i as u16).context(LIMIT)?, units(width)?);
            }
        }
        let bold = ["bold", "black", "demi", "heavy"]
            .iter()
            .any(|v| name.contains(v));
        let italic = ["italic", "oblique", "slanted"]
            .iter()
            .any(|v| name.contains(v))
            || name.ends_with("it");
        Ok(Self {
            face: face(name),
            bold,
            italic,
            encoding,
            double,
            widths,
            default,
        })
    }

    // Character spacing and word spacing are in text space before horizontal scaling.
    pub fn decode(&self, data: &[u8], size: f64, tc: f64, tw: f64) -> Result<(String, f64)> {
        ensure!(
            data.len() <= 64 * 1024 && (!self.double || data.len().is_multiple_of(2)),
            LIMIT
        );
        let text = Pdf::decode_text(&self.encoding, data)?;
        ensure!(!text.is_empty() || data.is_empty(), UNSUPPORTED);
        ensure!(!text.chars().any(|ch|ch.is_control()||matches!(ch,
            '\u{fffd}'|'\u{fffe}'|'\u{ffff}'|'\u{e000}'..='\u{f8ff}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')),UNSUPPORTED);
        let mut delta = 0.;
        let mut chars = text.chars();
        for bytes in data.chunks_exact(if self.double { 2 } else { 1 }) {
            let id = if self.double {
                u16::from_be_bytes([bytes[0], bytes[1]])
            } else {
                u16::from(bytes[0])
            };
            let c = chars.next().unwrap_or('n');
            let units = self
                .widths
                .get(&id)
                .copied()
                .or(self.default)
                .unwrap_or_else(|| self.estimate(c));
            delta += units * size + tc;
            if !self.double && id == 32 {
                delta += tw;
            }
        }
        Ok((text, delta))
    }

    // Standard PDF fonts often omit the widths array entirely.
    fn estimate(&self, c: char) -> f64 {
        if self.face == "Courier New" {
            return 0.6;
        }
        let serif = self.face == "Times New Roman";
        let widths: &[u16; 95] = if serif {
            &[
                250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278,
                500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444,
                921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722,
                556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500,
                333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500,
                500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
            ]
        } else if self.bold {
            &[
                278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
                556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
                975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
                667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
                333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
                611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
            ]
        } else {
            &[
                278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
                556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
                1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
                667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
                333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
                556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
            ]
        };
        if (' '..='~').contains(&c) {
            f64::from(widths[c as usize - 32]) / 1000.
        } else if c as u32 >= 0x2e80 {
            1.
        } else {
            0.55
        }
    }
}
