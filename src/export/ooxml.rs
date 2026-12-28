//! Minimal, self-contained Office Open XML packages. Only internal
//! relationships are generated. No external templates, applications or macros.
use super::{
    Document,
    layout::{Page, Region},
};
use crate::check;
use anyhow::Context;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use std::{
    fmt::Write as _,
    fs::File,
    io::{BufWriter, Write as _},
    path::Path,
    sync::atomic::AtomicBool,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const DRAW: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const POWER: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const RELS: &str =
    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#;
const TYPES: &str = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Default Extension="jpg" ContentType="image/jpeg"/>"#;

fn rel(id: u32, kind: &str, target: &str) -> String {
    format!(r#"<Relationship Id="rId{id}" Type="{OFFICE}/{kind}" Target="{target}"/>"#)
}

fn part(path: &str, kind: &str) -> String {
    format!(
        r#"<Override PartName="/{path}" ContentType="application/vnd.openxmlformats-officedocument.{kind}+xml"/>"#
    )
}

#[derive(Clone, Copy)]
struct Placement {
    region: Region,
    number: u32,
    ext: &'static str,
    crop: [u32; 4],
}
impl Placement {
    fn source_rect(&self) -> String {
        let [l, t, r, b] = self.crop;
        if self.crop == [0; 4] {
            String::new()
        } else {
            format!(r#"<a:srcRect l="{l}" t="{t}" r="{r}" b="{b}"/>"#)
        }
    }
    fn target(&self) -> String {
        format!("media/picture{}.{}", self.number, self.ext)
    }
}
struct Package<'a> {
    archive: ZipWriter<BufWriter<&'a mut File>>,
    has_png: bool,
    assets: HashMap<[u8; 32], u32>,
    repeated: HashMap<u32, Vec<Placement>>,
}
impl<'a> Package<'a> {
    fn new(file: &'a mut File, target: &str) -> Result<Self> {
        let mut pkg = Self {
            archive: ZipWriter::new(BufWriter::new(file)),
            has_png: false,
            assets: HashMap::new(),
            repeated: HashMap::new(),
        };
        pkg.rels("", &rel(1, "officeDocument", target))?;
        Ok(pkg)
    }
    fn xml(&mut self, path: &str, body: &str) -> Result<()> {
        // Longer match searches help the repetitive drawing anchors in Word.
        // Bound the extra CPU work for very large bodies.
        let mut options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        if path == "word/document.xml" && (32 << 10..=4 << 20).contains(&body.len()) {
            options = options.compression_level(Some(7));
        }
        self.archive.start_file(path, options)?;
        self.archive.write_all(XML.as_bytes())?;
        self.archive.write_all(body.as_bytes())?;
        Ok(())
    }
    fn rels(&mut self, path: &str, body: &str) -> Result<()> {
        let (folder, name) = path
            .rsplit_once('/')
            .map(|(d, f)| (format!("{d}/"), f))
            .unwrap_or_default();
        self.xml(
            &format!("{folder}_rels/{name}.rels"),
            &format!("{RELS}{body}</Relationships>"),
        )
    }
    // Flat colours and margins still compress well after JPEG coding.
    // Use a fast, lossless ZIP pass for both Office formats.
    fn picture(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        self.archive.start_file(
            path,
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(1)),
        )?;
        self.archive.write_all(bytes)?;
        Ok(())
    }
    // Share identical picture bytes, never shape identities or anchor positions.
    fn objects(&mut self, folder: &str, n: u32, page: &Page) -> Result<Vec<Placement>> {
        if let Some(owner) = page.picture_owner
            && owner != n
        {
            return self
                .repeated
                .get(&owner)
                .cloned()
                .context("Missing picture placements.");
        }
        let mut out = Vec::with_capacity(page.pictures.len());
        for picture in &page.pictures {
            let next = self.assets.len() as u32 + 1;
            let id = *self
                .assets
                .entry(Sha256::digest(&picture.bytes).into())
                .or_insert(next);
            let object = Placement {
                region: picture.region,
                number: id,
                crop: picture.crop,
                ext: if picture.jpeg { "jpg" } else { "png" },
            };
            if id == next {
                let path = format!("{folder}/{}", object.target());
                if picture.jpeg {
                    self.picture(&path, &picture.bytes)?;
                } else {
                    self.has_png = true;
                    self.archive.start_file(
                        path,
                        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                    )?;
                    self.archive.write_all(&picture.bytes)?;
                }
            }
            out.push(object);
        }
        if page.picture_owner.is_some() {
            self.repeated.insert(n, out.clone());
        }
        Ok(out)
    }
    fn finish(mut self, parts: &str) -> Result<()> {
        let png = if !self.has_png {
            ""
        } else {
            r#"<Default Extension="png" ContentType="image/png"/>"#
        };
        self.xml(
            "[Content_Types].xml",
            &format!("{TYPES}{png}{parts}</Types>"),
        )?;
        self.archive.finish()?.flush()?;
        Ok(())
    }
}

// DrawingML works in English Metric Units (914400 per inch).
fn fit((w, h): (f64, f64), max_w: u32, max_h: u32) -> (u32, u32) {
    let scale = (max_w as f64 / w).min(max_h as f64 / h);
    ((w * scale).round() as u32, (h * scale).round() as u32)
}

fn picture_geometry(width: u32, height: u32, x: u32, y: u32) -> String {
    format!(
        r#"<a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{width}" cy="{height}"/></a:xfrm>
<a:prstGeom prst="rect"><a:avLst/></a:prstGeom>"#
    )
}

mod metrics;
mod word;
pub(super) use word::word;

mod slides;
pub(super) use slides::slides;
