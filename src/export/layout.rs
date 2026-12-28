//! Recover editable, positioned text and render the remaining display list
//! separately. Graphics stay in their original stacking order. If an operation
//! cannot be reproduced reliably, retain the complete visible page instead.
mod fonts;
mod interpret;
mod objects;
mod tables;
mod visibility;
#[cfg(test)]
pub(super) use tables::Cell;
pub(super) use tables::Table;
#[derive(Clone, Copy)]
pub(super) struct Region {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    back: u32,
    gutter: bool,
}
pub(super) struct Picture {
    pub jpeg: bool,
    pub crop: [u32; 4],
    pub region: Region,
    pub bytes: Vec<u8>,
}
struct Rendered {
    background: Option<Vec<u8>>,
    pictures: Vec<Picture>,
}
impl Rendered {
    fn flat(bytes: Vec<u8>) -> Self {
        Self {
            background: Some(bytes),
            pictures: vec![],
        }
    }
}
use super::Document;
use crate::check;
use anyhow::{Result, ensure};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use lopdf::{Document as Pdf, Stream, dictionary};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufWriter, Write},
    path::Path,
    sync::{atomic::AtomicBool, mpsc},
    thread,
};

const LIMIT: &str = "This PDF exceeds the processing limits.";
const UNSUPPORTED: &str = "Unsupported page layout.";

pub(super) struct Line {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub size: f64,
    pub font: String,
    pub bold: bool,
    pub italic: bool,
    pub color: u32,
    pub text: String,
}
pub(super) struct Page {
    pub w: f64,
    pub h: f64,
    pub lines: Vec<Line>,
    pub tables: Vec<Table>,
    pub pictures: Vec<Picture>,
    pub picture_owner: Option<u32>,
    pub background: Option<Vec<u8>>,
    // One-based page number of a reusable artwork layer, including its first use.
    pub shared: Option<u32>,
}
struct Plan {
    lines: Vec<Line>,
    art: bool,
    tables: Vec<Table>,
    regions: Vec<Region>,
    residual: bool,
    shared: Option<u32>,
}
pub(super) struct Layout<'a> {
    original: &'a Document,
    // Slide pictures must retain the original 4:4:4 export settings.
    full_colour: bool,
    plans: Vec<Option<Plan>>,
    pub sizes: Vec<(f64, f64)>,
    // The WinRT document must be released before removing the temporary PDF.
    artwork: Option<Document>,
    scratch: Option<tempfile::TempDir>,
}
fn compact(bytes: Vec<u8>, cancel: &AtomicBool) -> Result<Vec<u8>> {
    Ok(crate::images::optimize_export_jpeg(&bytes, cancel)?
        .filter(|packed| packed.len() < bytes.len())
        .unwrap_or(bytes))
}

fn graphics(
    doc: &Document,
    index: u32,
    size: (f64, f64),
    full_colour: bool,
    regions: &[Region],
    residual: bool,
    cancel: &AtomicBool,
) -> Result<Rendered> {
    check(cancel)?;
    ensure!(doc.size(index)? == size, UNSUPPORTED);
    let width = super::width(size)?;
    if !regions.is_empty() {
        let mut pixels = doc.render(index, width)?;
        let pictures = objects::split(&mut pixels, size, regions, cancel)?;
        let background = if residual {
            Some(encode(&pixels, cancel)?)
        } else {
            None
        };
        return Ok(Rendered {
            pictures,
            background,
        });
    }
    // With tiny pages, one rounded device pixel is a significant fraction
    // of the image. Resample to exact dimensions in that case.
    if !full_colour
        && width >= 640
        && let Ok(data) = doc.artwork(index, width)
    {
        check(cancel)?;
        return compact(data, cancel).map(Rendered::flat);
    }
    exact_image(doc, index, size, cancel).map(Rendered::flat)
}
fn exact_image(
    doc: &Document,
    index: u32,
    size: (f64, f64),
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    check(cancel)?;
    let pixels = doc.render(index, super::width(size)?)?;
    encode(&pixels, cancel)
}
fn encode(pixels: &image::RgbImage, cancel: &AtomicBool) -> Result<Vec<u8>> {
    if let Some(bytes) = crate::images::encode_export_scan(pixels, cancel)? {
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 93).encode(
        pixels,
        pixels.width(),
        pixels.height(),
        ExtendedColorType::Rgb8,
    )?;
    compact(bytes, cancel)
}
impl<'a> Layout<'a> {
    // A picture-only export shares the bounded renderer and JPEG encoder
    // without opening a second PDF parser or interpreting text and graphics.
    pub fn pictures(doc: &'a Document, cancel: &AtomicBool) -> Result<Self> {
        check(cancel)?;
        let sizes = (0..doc.len())
            .map(|i| {
                check(cancel)?;
                doc.size(i)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            sizes,
            original: doc,
            full_colour: false,
            plans: vec![],
            artwork: None,
            scratch: None,
        })
    }

    pub fn new(input: &Path, doc: &'a Document, cancel: &AtomicBool) -> Result<Self> {
        Self::plan(input, doc, cancel, false, None)
    }
    pub fn word(input: &Path, doc: &'a Document, cancel: &AtomicBool) -> Result<Self> {
        Self::plan(input, doc, cancel, true, None)
    }

    pub fn editable_slides(
        input: &Path,
        doc: &'a Document,
        cancel: &AtomicBool,
        slide_pts: (f64, f64),
    ) -> Result<Self> {
        Self::plan(input, doc, cancel, true, Some(slide_pts))
    }

    fn plan(
        input: &Path,
        doc: &'a Document,
        cancel: &AtomicBool,
        office: bool,
        slide_pts: Option<(f64, f64)>,
    ) -> Result<Self> {
        let mut result = Self::pictures(doc, cancel)?;
        result.full_colour = slide_pts.is_some();
        let Ok(mut pdf) = crate::pdf::for_text(input) else {
            return Ok(result);
        };
        let ids: Vec<_> = pdf.page_iter().collect();
        if ids.len() != doc.len() as usize {
            return Ok(result);
        }
        let mut plans: Vec<Option<Plan>> = Vec::with_capacity(ids.len());
        let mut layers: HashMap<_, (usize, lopdf::ObjectId, lopdf::ObjectId)> = HashMap::new();
        let mut any_art = false;
        let mut total = 0usize;
        let mut runs = 0usize;
        let mut buffer = 0usize;
        for (index, id) in ids.into_iter().enumerate() {
            check(cancel)?;
            let (w, h) = result.sizes[index];
            let Ok(interpret::Reading {
                lines,
                content,
                tables,
                regions,
                residual,
            }) = interpret::read(&pdf, id, w * 0.75, h * 0.75, office, cancel)
            else {
                plans.push(None);
                continue;
            };
            let all_lines = lines.iter().chain(
                tables
                    .iter()
                    .flat_map(|t| t.cells.iter().filter_map(|c| c.line.as_ref())),
            );
            if let Some((sw, sh)) = slide_pts {
                let scale = (sw / (w * 0.75)).min(sh / (h * 0.75));
                // Preserve a whole page if its scaled lettering cannot be
                // represented by PowerPoint (1 to 4000 points).
                if all_lines
                    .clone()
                    .any(|l| l.width <= 0. || !(1.0..=4000.).contains(&(l.size * scale)))
                {
                    plans.push(None);
                    continue;
                }
            }
            total += all_lines.map(|r| r.text.len()).sum::<usize>();
            runs +=
                lines.len() + regions.len() + tables.iter().map(|t| t.cells.len()).sum::<usize>();
            ensure!(runs <= 150_000 && total <= 32 << 20, LIMIT);
            let art = content.is_some();
            let mut shared = None;
            if let Some(bytes) = content {
                buffer += bytes.len();
                ensure!(buffer <= 128 << 20, LIMIT);
                // Reuse a layer only for identical stripped drawing commands
                // and identical page dictionaries (including resources, parent
                // and boxes). The digest is an index, never proof of equality.
                let key = Sha256::digest(&bytes);
                let page = pdf.get_dictionary(id)?;
                let mut reuse = None;
                if !page.has(b"Annots")
                    && let Some(&(first, other, stream)) = layers.get(&key)
                {
                    let prior = pdf.get_dictionary(other)?;
                    if result.sizes[first] == (w, h)
                        && plans[first].as_ref().is_some_and(|p| {
                            p.residual == residual && p.regions.len() == regions.len()
                        })
                        && prior.len() == page.len()
                        && page
                            .iter()
                            .all(|(k, v)| k == b"Contents" || prior.get(k).ok() == Some(v))
                        && pdf.get_object(stream)?.as_stream()?.content == bytes
                    {
                        shared = Some(first as u32 + 1);
                        plans[first].as_mut().expect("artwork plan").shared = shared;
                        reuse = Some(stream);
                    }
                }
                let stream = reuse.unwrap_or_else(|| {
                    let stream = pdf.add_object(Stream::new(dictionary! {}, bytes));
                    layers.insert(key, (index, id, stream));
                    stream
                });
                pdf.get_object_mut(id)?
                    .as_dict_mut()?
                    .set("Contents", stream);
                any_art = true;
            }
            plans.push(Some(Plan {
                lines,
                art,
                shared,
                regions,
                tables,
                residual,
            }));
        }
        check(cancel)?;
        result.plans = plans;
        if any_art {
            // Write only into a fresh private directory. No input is edited,
            // and no original PDF objects are shipped in the exported document.
            let prepare = || -> Result<(Document, tempfile::TempDir)> {
                // The parent owns this directory and removes it even if
                // the worker is terminated while saving the intermediate.
                let workspace = if cfg!(test) {
                    std::env::temp_dir()
                } else {
                    std::env::current_dir()?
                };
                let dir = tempfile::Builder::new()
                    .prefix("rusty-art-")
                    .tempdir_in(crate::guard::local_path(&workspace)?)?;
                let path = dir.path().join("graphics.pdf");
                let mut out =
                    BufWriter::with_capacity(128 << 10, std::fs::File::create_new(&path)?);
                pdf.save_to(&mut out)?;
                out.flush()?;
                drop(out);
                drop(pdf);
                let bg = Document::open(&path)?;
                ensure!(bg.len() == doc.len(), UNSUPPORTED);
                Ok((bg, dir))
            };
            if let Ok((bg, dir)) = prepare() {
                result.artwork = Some(bg);
                result.scratch = Some(dir);
            }
        }
        check(cancel)?;
        Ok(result)
    }

    // Run at most one additional renderer inside the existing parser job.
    // It owns its WinRT apartment and its document handles. A rendezvous
    // channel bounds look-ahead to one image and preserves page order.
    pub fn visit(
        &mut self,
        input: &Path,
        cancel: &AtomicBool,
        mut emit: impl FnMut(u32, Page) -> Result<()>,
    ) -> Result<()> {
        let full_colour = self.full_colour;
        let mut work = Vec::new();
        let mut cost = [0, 0];
        for (i, &(w, h)) in self.sizes.iter().enumerate().rev() {
            let art = if let Some(plan) = self.plans.get(i).and_then(Option::as_ref) {
                if !plan.art || plan.shared.is_some_and(|n| n != i as u32 + 1) {
                    continue;
                }
                if self.artwork.is_none() {
                    continue;
                }
                true
            } else {
                false
            };
            // Avoid two large bitmaps or two heavyweight documents at once.
            if w * h * 4. > 6_000_000. {
                work.clear();
                break;
            }
            let lane = usize::from(cost[1] < cost[0]);
            if lane == 0 {
                let (regions, residual) = self
                    .plans
                    .get(i)
                    .and_then(Option::as_ref)
                    .map(|p| (p.regions.clone(), p.residual))
                    .unwrap_or_default();
                work.push((i as u32, art, (w, h), regions, residual));
            }
            cost[lane] += if art && !full_colour { 1 } else { 3 };
        }
        let scratch = self
            .scratch
            .as_ref()
            .map(|dir| dir.path().join("graphics.pdf"));
        if work.is_empty() || cost[1] == 0 {
            for i in 0..self.original.len() {
                emit(i, self.page(i, None, cancel)?)?;
            }
            return Ok(());
        }
        let small = |path: &Path| path.metadata().is_ok_and(|m| m.len() <= 96 << 20);
        if !small(input)
            || !scratch.as_deref().is_none_or(small)
            || thread::available_parallelism().is_ok_and(|n| n.get() < 2)
        {
            work.clear();
        }
        thread::scope(|scope| {
            let (tx, rx) = mpsc::sync_channel(0);
            let pending = work.as_slice();
            let mut parallel = !work.is_empty()
                && thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let mut original = None;
                        let mut artwork = None;
                        for &(i, art, size, ref regions, residual) in pending.iter().rev() {
                            if check(cancel).is_err() {
                                break;
                            }
                            let result = if art {
                                artwork
                                    .get_or_insert_with(|| {
                                        scratch.as_deref().and_then(|p| Document::open(p).ok())
                                    })
                                    .as_ref()
                                    .and_then(|doc| {
                                        graphics(
                                            doc,
                                            i,
                                            size,
                                            full_colour,
                                            regions,
                                            residual,
                                            cancel,
                                        )
                                        .ok()
                                    })
                            } else {
                                original
                                    .get_or_insert_with(|| Document::open(input).ok())
                                    .as_ref()
                                    .filter(|doc| doc.size(i).ok() == Some(size))
                                    .and_then(|doc| {
                                        exact_image(doc, i, size, cancel).map(Rendered::flat).ok()
                                    })
                            };
                            if tx.send(result).is_err() {
                                break;
                            }
                        }
                    })
                    .is_ok();
            let mut next = work.iter().rev().peekable();
            for i in 0..self.original.len() {
                check(cancel)?;
                let ready = if parallel && next.peek().is_some_and(|&&(index, ..)| index == i) {
                    next.next();
                    match rx.recv() {
                        Ok(image) => image,
                        Err(_) => {
                            parallel = false;
                            None
                        }
                    }
                } else {
                    None
                };
                emit(i, self.page(i, ready, cancel)?)?;
            }
            Ok(())
        })
    }

    fn page(&mut self, index: u32, ready: Option<Rendered>, cancel: &AtomicBool) -> Result<Page> {
        check(cancel)?;
        let (w, h) = self.sizes[index as usize];
        let mut page = Page {
            w: w * 0.75,
            h: h * 0.75,
            lines: vec![],
            tables: vec![],
            pictures: vec![],
            picture_owner: None,
            background: None,
            shared: None,
        };
        if let Some(plan) = self.plans.get(index as usize).and_then(Option::as_ref) {
            let shared = plan.shared.filter(|&n| {
                self.plans[(n - 1) as usize]
                    .as_ref()
                    .is_some_and(|p| p.shared == Some(n))
            });
            let reuse = shared.is_some_and(|n| n != index + 1);
            if plan.art
                && !reuse
                && let Some(image) = ready.or_else(|| {
                    self.artwork.as_ref().and_then(|art| {
                        graphics(
                            art,
                            index,
                            (w, h),
                            self.full_colour,
                            &plan.regions,
                            plan.residual,
                            cancel,
                        )
                        .ok()
                    })
                })
            {
                page.background = image.background;
                page.pictures = image.pictures;
            }
            if !plan.art || reuse || page.background.is_some() || !page.pictures.is_empty() {
                let plan = self.plans[index as usize].as_mut().unwrap();
                page.shared = shared.filter(|_| plan.residual);
                page.picture_owner = shared.filter(|_| !plan.regions.is_empty());
                page.tables = std::mem::take(&mut plan.tables);
                page.lines = std::mem::take(&mut plan.lines);
                return Ok(page);
            }
            // A failed first rendering must never turn subsequent layers
            // into references to the flattened fallback (which includes text).
            self.plans[index as usize] = None;
        } else if let Some(image) = ready {
            page.background = image.background;
            return Ok(page);
        }
        page.background = Some(exact_image(self.original, index, (w, h), cancel)?);
        Ok(page)
    }
}
