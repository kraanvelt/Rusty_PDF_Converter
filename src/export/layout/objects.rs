//! Identify disjoint objects using paint order. Work on visible page pixels
//! only. Never extract a PDF stream, its metadata or its hidden margins.
use super::{
    Line, Picture, Region, Table, UNSUPPORTED, check,
    interpret::{Matrix, num},
    tables::{self, Mark},
    visibility::Bounds,
};
use anyhow::{Result, ensure};
use image::{
    ExtendedColorType, ImageEncoder, RgbImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use lopdf::Object;
use std::{collections::HashSet, sync::atomic::AtomicBool};

#[derive(Default)]
pub(super) struct Objects {
    pub enabled: bool,
    height: f64,
    marks: Vec<Mark>,
    blocked: Vec<[f64; 4]>,
    previous: Vec<(Bounds, Option<u32>)>,
    images: Vec<(Bounds, u32)>,
    path: Vec<Bounds>,
    cursor: Option<Matrix>,
    complex: bool,
}
fn overlaps(a: Bounds, b: Bounds) -> bool {
    a.left < b.right && b.left < a.right && a.bottom < b.top && b.bottom < a.top
}
fn inside(a: Bounds, b: Bounds) -> bool {
    a.left >= b.left && a.right <= b.right && a.bottom >= b.bottom && a.top <= b.top
}
pub(super) struct Layers {
    pub tables: Vec<Table>,
    pub removed: HashSet<usize>,
    pub regions: Vec<Region>,
}
impl Objects {
    pub fn new(enabled: bool, height: f64) -> Self {
        Self {
            enabled,
            height,
            ..Self::default()
        }
    }
    pub fn clear(&mut self) {
        self.path.clear();
        self.cursor = None;
        self.complex = false;
    }
    pub fn trace(&mut self, tag: &str, a: &[Object], m: Matrix) -> Result<()> {
        if !self.enabled || self.complex {
            return Ok(());
        }
        if self.path.len() >= 2048 || m.1 != 0. || m.2 != 0. {
            self.complex = true;
            return Ok(());
        }
        match tag {
            "re" => {
                self.path.push(Bounds::rect(
                    m,
                    num(a, 0)?,
                    num(a, 1)?,
                    num(a, 2)?,
                    num(a, 3)?,
                )?);
                self.cursor = None;
            }
            "m" | "l" => {
                let to = m.shift(num(a, 0)?, num(a, 1)?);
                if tag == "l" {
                    if let Some(from) = self.cursor
                        && (from.4 == to.4 || from.5 == to.5)
                    {
                        self.path.push(Bounds {
                            left: from.4.min(to.4),
                            right: from.4.max(to.4),
                            bottom: from.5.min(to.5),
                            top: from.5.max(to.5),
                        });
                    } else {
                        self.complex = true;
                    }
                }
                self.cursor = Some(to);
            }
            _ => self.complex = true,
        }
        Ok(())
    }
    pub fn paint(
        &mut self,
        op: usize,
        path: Bounds,
        clip: Bounds,
        pad: f64,
        style: Option<(u32, f64)>,
    ) {
        if !self.enabled {
            return;
        }
        let visible = path.grow(pad).clip(clip);
        if let Some((color, stroke)) = style
            && !self.complex
            && inside(path, clip)
            && !self.path.is_empty()
            && (stroke > 0. || (self.path.len() == 1 && self.cursor.is_none()))
            && self.marks.len() + self.path.len() <= 2048
        {
            for b in &self.path {
                self.marks.push(Mark {
                    x: b.left,
                    y: self.height - b.top,
                    w: b.right - b.left,
                    h: b.top - b.bottom,
                    color,
                    stroke,
                    op,
                });
            }
            self.record(visible, (stroke == 0.).then_some(color), false, false);
        } else {
            self.block(visible);
        }
    }
    pub fn block(&mut self, b: Bounds) {
        self.record(b, None, true, false)
    }
    pub fn image(&mut self, b: Bounds, clip: Bounds, simple: bool) {
        self.record(b.clip(clip), None, true, simple && inside(b, clip));
    }
    fn record(&mut self, b: Bounds, fill: Option<u32>, block: bool, picture: bool) {
        if !self.enabled || b.right <= b.left || b.top <= b.bottom {
            return;
        }
        if self.previous.len() >= 2048 {
            self.enabled = false;
            return;
        }
        if block {
            self.blocked
                .push([b.left, self.height - b.top, b.right, self.height - b.bottom]);
        }
        // Later drawing over a photo makes its original pixels ambiguous.
        // A preceding solid rectangle may safely supply the backing colour.
        self.images.retain(|(p, _)| !overlaps(*p, b));
        if picture && b.right - b.left >= 3. && b.top - b.bottom >= 3. && self.images.len() < 64 {
            let back = self
                .previous
                .iter()
                .rev()
                .find(|(p, _)| overlaps(*p, b))
                .map_or(Some(0xffffff), |(p, c)| c.filter(|_| inside(b, *p)));
            if let Some(color) = back {
                self.images.push((b, color));
            }
        }
        self.previous.push((b, fill));
    }
    pub fn finish(self, lines: &mut Vec<Line>) -> Layers {
        if !self.enabled {
            return Layers {
                tables: vec![],
                removed: HashSet::new(),
                regions: vec![],
            };
        }
        let (tables, removed) = tables::detect(lines, &self.marks, &self.blocked);
        let regions = self
            .images
            .into_iter()
            .map(|(b, back)| Region {
                x: b.left,
                y: self.height - b.top,
                w: b.right - b.left,
                h: b.top - b.bottom,
                back,
                // Leave a gutter around unrelated drawings. At 192 dpi the
                // renderer can spread an image two pixels beyond its bounds.
                gutter: self.previous.iter().all(|(p, c)| {
                    *p == b || !overlaps(b.grow(2.), *p) || (c.is_some() && inside(b.grow(2.), *p))
                }),
            })
            .collect();
        Layers {
            tables,
            removed,
            regions,
        }
    }
}

// Render once, before JPEG encoding. Split each visible crop out
// and remove its pixels from the remaining artwork so moving it in Office
// leaves the original backdrop. The PDF page pixel budget applies to all
// non-overlapping crops together.
pub(super) fn split(
    pixels: &mut RgbImage,
    size: (f64, f64),
    regions: &[Region],
    cancel: &AtomicBool,
) -> Result<Vec<Picture>> {
    let (w, h) = pixels.dimensions();
    let sx = w as f64 / (size.0 * 0.75);
    let sy = h as f64 / (size.1 * 0.75);
    let mut pictures = Vec::with_capacity(regions.len());
    for r in regions {
        check(cancel)?;
        let mut left = (r.x * sx).floor() as u32;
        let mut right = (((r.x + r.w) * sx).ceil() as u32).min(w);
        let mut top = (r.y * sy).floor() as u32;
        let mut bottom = (((r.y + r.h) * sy).ceil() as u32).min(h);
        ensure!(right > left && bottom > top, UNSUPPORTED);
        let [_, red, green, blue] = r.back.to_be_bytes();
        let mut backing = [red, green, blue];
        if r.gutter && sx >= 2. && sy >= 2. {
            let x = left.saturating_sub(3);
            let y = top.saturating_sub(3);
            let sample = pixels.get_pixel(x, y).0;
            if sample.iter().zip(backing).all(|(&a, b)| a.abs_diff(b) <= 2) && left >= 3 && top >= 3
            {
                backing = sample;
            }
            // Include only the anti-aliased fringe, not a white frame.
            let visible = |x, y| pixels.get_pixel(x, y).0 != backing;
            let (l, t, r, b) = (
                left.saturating_sub(2),
                top.saturating_sub(2),
                (right + 2).min(w),
                (bottom + 2).min(h),
            );
            left = (l..left)
                .find(|&i| (t..b).any(|j| visible(i, j)))
                .unwrap_or(left);
            right = (right..r)
                .rev()
                .find(|&i| (t..b).any(|j| visible(i, j)))
                .map_or(right, |i| i + 1);
            top = (t..top)
                .find(|&j| (l..r).any(|i| visible(i, j)))
                .unwrap_or(top);
            bottom = (bottom..b)
                .rev()
                .find(|&j| (l..r).any(|i| visible(i, j)))
                .map_or(bottom, |j| j + 1);
        }
        // Align larger photos with the page's original 8-pixel JPEG
        // lattice. This preserves the previous 4:4:4 quantisation and
        // resolution without a second JPEG pass. Synthesize the padding
        // from white only, never neighbouring page content. The Office
        // crop excludes this padding. Keep icons and coloured edges PNG.
        let jpeg = r.back == 0xffffff && (right - left) * (bottom - top) >= 100_000;
        let (x, y, end, base) = if jpeg {
            (
                left / 8 * 8,
                top / 8 * 8,
                right.next_multiple_of(8).min(w),
                bottom.next_multiple_of(8).min(h),
            )
        } else {
            (left, top, right, bottom)
        };
        let mut data = RgbImage::from_pixel(end - x, base - y, image::Rgb([255; 3]));

        for j in top..bottom {
            let row =
                &mut pixels.as_mut()[((j * w + left) * 3) as usize..((j * w + right) * 3) as usize];
            let start = (((j - y) * (end - x) + left - x) * 3) as usize;
            data.as_mut()[start..start + row.len()].copy_from_slice(row);
            for px in row.chunks_exact_mut(3) {
                px.copy_from_slice(&backing);
            }
        }
        let bytes = if jpeg {
            super::encode(&data, cancel)?
        } else {
            let mut bytes = Vec::new();
            PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Adaptive)
                .write_image(&data, data.width(), data.height(), ExtendedColorType::Rgb8)?;
            bytes
        };
        let percent = |n: u32, span: u32| (n * 100_000 + span / 2) / span;
        let crop = [
            percent(left - x, end - x),
            percent(top - y, base - y),
            percent(end - right, end - x),
            percent(base - bottom, base - y),
        ];
        pictures.push(Picture {
            jpeg,
            crop,
            region: Region {
                x: left as f64 / sx,
                y: top as f64 / sy,
                w: (right - left) as f64 / sx,
                h: (bottom - top) as f64 / sy,
                ..*r
            },
            bytes,
        });
    }
    Ok(pictures)
}
