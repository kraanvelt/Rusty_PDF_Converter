//! Standalone, network-free HTML. A responsive SVG viewport uses the same
//! point coordinates as the PDF, with real selectable text for each run.
use super::{
    Document,
    layout::{Layout, Line},
};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use quick_xml::escape::escape;
use std::{collections::BTreeMap, io::Write, path::Path, sync::atomic::AtomicBool};

pub(super) fn write(
    input: &Path,
    doc: &Document,
    mut out: impl Write,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut layout = Layout::new(input, doc, cancel)?;
    writeln!(
        out,
        r#"<!doctype html>
<html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{}</title>
<style>
* {{ box-sizing:border-box }}
body {{ margin:0; background:#e3e6ea; padding:1rem }}
section {{ position:relative; width:var(--w); max-width:100%; aspect-ratio:var(--ratio); margin:0 auto 1rem; background:white; box-shadow:0 2px 8px #1023322b; overflow:hidden }}
svg,img {{ display:block; position:absolute; inset:0; width:100%; height:100% }}
img {{ user-select:none; pointer-events:none }}
text {{ white-space:pre; user-select:text; cursor:text; font-kerning:none; font-variant-ligatures:none }}
text::selection {{ background:#b5d9ff; fill:#172133 }}
@page {{ margin:0 }}
@media print {{
  html,body {{ padding:0; margin:0; background:white }}
  section {{ margin:0; box-shadow:none; break-inside:avoid; max-width:none; print-color-adjust:exact }}
  section+section {{ break-before:page }}
}}"#,
        escape(crate::stem(input))
    )?;
    // Group equal sizes to avoid emitting thousands of duplicate rules.
    let mut papers = BTreeMap::new();
    let mut ids = Vec::new();
    for &(w, h) in &layout.sizes {
        crate::check(cancel)?;
        let key = ((w * 750.).round() as u64, (h * 750.).round() as u64);
        let next = papers.len();
        ids.push(*papers.entry(key).or_insert(next));
    }
    for ((w, h), i) in papers {
        writeln!(
            out,
            "@page p{i} {{ size:{:.3}pt {:.3}pt; margin:0 }}",
            w as f64 / 1000.,
            h as f64 / 1000.
        )?;
    }
    writeln!(out, "</style></head><body>")?;
    layout.visit(input,cancel,|i,page| {
        let paper = ids[i as usize];
        let (n, w, h) = (i + 1, page.w, page.h);
        writeln!(
            out,
            r#"<section data-page="{n}" aria-label="Page {n}" style="page:p{paper};--w:{w:.3}pt;--ratio:{w:.3}/{h:.3}">"#
        )?;
        if let Some(first) = page.shared {
            // A local SVG reference embeds a repeated letterhead just once.
            // Keep the layer printable even with background printing disabled.
            write!(out,r#"<svg aria-hidden="true" style="pointer-events:none">"#)?;
            if let Some(bytes) = page.background {
                write!(out,r#"<image id="a{first}" width="100%" height="100%" preserveAspectRatio="none" href="data:image/jpeg;base64,{}"/>"#,STANDARD.encode(bytes))?;
            } else {
                write!(out,r##"<use href="#a{first}"/>"##)?;
            }
            writeln!(out,"</svg>")?;
        } else if let Some(bytes) = page.background {
            let alt = if page.lines.is_empty() {
                format!("Page {n}")
            } else {
                String::new()
            };
            writeln!(
                out,
                r#"<img src="data:image/jpeg;base64,{}" alt="{alt}" draggable="false">"#,
                STANDARD.encode(bytes)
            )?;
        }
        if !page.lines.is_empty() {
            writeln!(
                out,
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w:.4} {h:.4}" role="group">"#
            )?;
            text_layer(&mut out,&page.lines)?;
            writeln!(out, "</svg>")?;
        }
        writeln!(out, "</section>")?;
        Ok(())
    })?;
    writeln!(out, "</body></html>")?;
    crate::check(cancel)
}

// SVG text inherits the presentation attributes from a group. Pay for the
// group only if at least two successive runs use the same typography.
fn text_layer(out: &mut impl Write, lines: &[Line]) -> Result<()> {
    for group in lines.chunk_by(|a, b| {
        a.bold == b.bold
            && a.italic == b.italic
            && a.size == b.size
            && a.color == b.color
            && a.font == b.font
    }) {
        let first = &group[0];
        let style = format!(
            r##" font-size="{:.4}" font-family="{},sans-serif"{}{} fill="#{:06x}""##,
            first.size,
            escape(&first.font),
            if first.bold {
                r#" font-weight="700""#
            } else {
                ""
            },
            if first.italic {
                r#" font-style="italic""#
            } else {
                ""
            },
            first.color
        );
        let grouped = group.len() > 1;
        if grouped {
            write!(out, "<g{style}>")?;
        }
        for line in group {
            write!(
                out,
                r#"<text x="{}" y="{}"{}"#,
                coordinate(line.x),
                coordinate(line.y),
                if grouped { "" } else { &style }
            )?;
            if line.width > 0. {
                write!(
                    out,
                    r#" textLength="{}" lengthAdjust="spacingAndGlyphs""#,
                    coordinate(line.width)
                )?;
            }
            writeln!(out, ">{}</text>", escape(&line.text))?;
        }
        if grouped {
            write!(out, "</g>")?;
        }
    }
    Ok(())
}

fn coordinate(value: f64) -> String {
    let mut number = format!("{value:.4}");
    number.truncate(number.trim_end_matches('0').trim_end_matches('.').len());
    number
}
