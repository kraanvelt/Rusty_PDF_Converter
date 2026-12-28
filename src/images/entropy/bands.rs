//! Use the same 4:4:4 encoder on disjoint, block-aligned rows. Only the
//! first DC difference per component changes when the rows are rejoined.
//! Produce a single ordinary scan with the same coefficients as a serial run.
use super::{AtomicBool, DecodeTable, Ordering, repack, visit};
use image::{ExtendedColorType, RgbImage, codecs::jpeg::JpegEncoder};
use std::thread;

pub(crate) fn encode_export_scan(
    pixels: &RgbImage,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<Vec<u8>>> {
    crate::check(cancel)?;
    let (w, h) = pixels.dimensions();
    if !(1_000_000..=20_000_000).contains(&(u64::from(w) * u64::from(h))) || w > 8192 || h > 8193 {
        return Ok(None);
    }
    let lanes = thread::available_parallelism().map_or(1, |n| n.get().min(3));
    if lanes < 2 {
        return Ok(None);
    }
    let result = encode(pixels, lanes, cancel);
    crate::check(cancel)?;
    Ok(result)
}

fn encode(pixels: &RgbImage, lanes: usize, cancel: &AtomicBool) -> Option<Vec<u8>> {
    let stride = pixels.width() as usize * 3;
    let rows = (pixels.height() as usize).div_ceil(lanes * 8) * 8;
    let mut chunks = pixels.as_raw().chunks(stride * rows);
    let first = chunks.next()?;
    let encode_band = |slice: &[u8]| {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 93)
            .encode(
                slice,
                pixels.width(),
                (slice.len() / stride) as u32,
                ExtendedColorType::Rgb8,
            )
            .ok()?;
        Some(out)
    };
    let (head, other) = thread::scope(|scope| {
        let mut jobs = Vec::new();
        for chunk in chunks {
            jobs.push(
                thread::Builder::new()
                    .spawn_scoped(scope, move || encode_band(chunk))
                    .ok()?,
            );
        }
        let head = encode_band(first)?;
        let rest = jobs
            .into_iter()
            .map(|job| job.join().ok()?)
            .collect::<Option<Vec<_>>>()?;
        Some((head, rest))
    })?;
    repack(&head, cancel, true, &other)
}

pub(super) struct Scan<'a> {
    pub height: u16,
    pub original_len: usize,
    parts: Vec<(&'a [u8], usize)>,
}

impl<'a> Scan<'a> {
    pub fn new(
        data: &'a [u8],
        src: &'a [u8],
        mcus: usize,
        height_at: usize,
        more: &'a [Vec<u8>],
    ) -> Option<Self> {
        let rows = |bytes: &[u8]| {
            Some(u16::from_be_bytes(
                bytes.get(height_at..height_at + 2)?.try_into().ok()?,
            ))
        };
        let mut scan = Self {
            height: rows(data)?,
            original_len: data.len(),
            parts: vec![(src, mcus)],
        };
        // Each band must have identical headers (including all tables) except
        // its own height. Only the last one may include a partial block.
        let offset = data.len() - src.len() - 2;
        let blocks_per_row = mcus / usize::from(scan.height).div_ceil(8);
        for part in more {
            if !scan.height.is_multiple_of(8)
                || part.get(..height_at)? != &data[..height_at]
                || part.get(height_at + 2..offset)? != &data[height_at + 2..offset]
            {
                return None;
            }
            let h = rows(part)?;
            let body = part.get(offset..)?.strip_suffix(&[0xff, 0xd9])?;
            scan.parts
                .push((body, usize::from(h).div_ceil(8) * blocks_per_row));
            scan.height = scan.height.checked_add(h)?;
            // Compare against one header and footer, not the separate bands.
            scan.original_len += body.len();
        }
        Some(scan)
    }

    pub fn read(
        &self,
        tables: &[DecodeTable],
        blocks: &[usize],
        cancel: &AtomicBool,
        mut emit: impl FnMut(usize, usize, u8, u8, u32),
    ) -> Option<()> {
        if let &[(src, mcus)] = self.parts.as_slice() {
            return visit(src, tables, blocks, mcus, cancel, emit);
        }
        if blocks != [0, 2, 2] {
            return None;
        }
        let mut previous = [0i32; 3];
        for &(src, mcus) in &self.parts {
            let mut dc = [0i32; 3];
            let mut seen = [false; 3];
            let mut valid = true;
            visit(
                src,
                tables,
                blocks,
                mcus,
                cancel,
                |table, c, pos, symbol, bits| {
                    if pos == 0 {
                        // JPEG represents a negative difference by the one's
                        // complement of its magnitude in exactly 'symbol' bits.
                        let signed = if bits < (1 << symbol) / 2 {
                            bits as i32 + 1 - (1 << symbol)
                        } else {
                            bits as i32
                        };
                        dc[c] += signed;
                        if !seen[c] {
                            seen[c] = true;
                            let diff = signed - previous[c];
                            let size = (32 - diff.unsigned_abs().leading_zeros()) as u8;
                            if size > 11 {
                                valid = false;
                                return;
                            }
                            let value = if diff < 0 {
                                diff + (1 << size) - 1
                            } else {
                                diff
                            };
                            emit(table, c, pos, size, value as u32);
                            return;
                        }
                    }
                    emit(table, c, pos, symbol, bits);
                },
            )?;
            if !valid {
                return None;
            }
            previous = dc;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_bands_match_serial_bytes() {
        let cancel = AtomicBool::new(false);
        for (w, h) in [(231, 201), (256, 256), (257, 258), (193, 320)] {
            let image = RgbImage::from_fn(w, h, |x, y| {
                image::Rgb([(x * y) as u8, (x + y * 7) as u8, (y / 8 * 41) as u8])
            });
            let mut serial = Vec::new();
            JpegEncoder::new_with_quality(&mut serial, 93)
                .encode_image(&image)
                .unwrap();
            let expected = super::super::optimize_export_jpeg(&serial, &cancel)
                .unwrap()
                .unwrap();
            for lanes in [2, 3] {
                let joined = encode(&image, lanes, &cancel).unwrap();
                assert!(joined == expected);
            }
        }
    }
}
