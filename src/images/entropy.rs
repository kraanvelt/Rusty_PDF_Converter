//! Lossless entropy repacking for our own Small and export JPEGs. Read the scan
//! twice instead of keeping an image-sized buffer of coefficients. Both the
//! coefficient values and their zigzag positions survive unchanged.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    sync::atomic::{AtomicBool, Ordering},
};
mod bands;
mod progressive;
pub(crate) use bands::encode_export_scan;

// Y DC/AC, then the two tables shared by Cb and Cr.
const IDS: [u8; 4] = [0, 0x10, 1, 0x11];
type Frequencies = [u64; 256];
type Codes = [(u16, u8); 256];

pub(super) fn optimize(data: &[u8], cancel: &AtomicBool) -> anyhow::Result<Option<Vec<u8>>> {
    optimize_jpeg(data, cancel, false)
}

/// PDF exports use baseline Huffman tables only, avoiding progressive scan
/// buffers and additional processing on every page.
pub(crate) fn optimize_export_jpeg(
    data: &[u8],
    cancel: &AtomicBool,
) -> anyhow::Result<Option<Vec<u8>>> {
    optimize_jpeg(data, cancel, true)
}

fn optimize_jpeg(
    data: &[u8],
    cancel: &AtomicBool,
    export: bool,
) -> anyhow::Result<Option<Vec<u8>>> {
    crate::check(cancel)?;
    let result = repack(data, cancel, export, &[]);
    // A cancelled pass stops at an MCU boundary and comes back through here.
    crate::check(cancel)?;
    Ok(result)
}

fn segment<'a>(src: &mut &'a [u8], marker: u8) -> Option<&'a [u8]> {
    let bytes = src.strip_prefix(&[0xff, marker])?;
    let length = u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?) as usize;
    *src = bytes.get(length..)?;
    bytes.get(2..length)
}

fn quantization_tables(src: &mut &[u8], groups: usize) -> Option<()> {
    for id in 0..groups {
        let q = segment(src, 0xdb)?;
        if q.len() != 65 || q[0] != id as u8 || q[1..].contains(&0) {
            return None;
        }
    }
    Some(())
}

fn repack(data: &[u8], cancel: &AtomicBool, export: bool, more: &[Vec<u8>]) -> Option<Vec<u8>> {
    // Only accept the exact single-scan layouts emitted by our encoders.
    // Windows puts its quantization tables before SOF, image puts them after.
    let mut src = data
        .strip_prefix(&[0xff, 0xd8])?
        .strip_suffix(&[0xff, 0xd9])?;
    if !segment(&mut src, 0xe0)?.starts_with(b"JFIF\0") {
        return None;
    }
    let wic = export && src.starts_with(&[0xff, 0xdb]);
    if wic {
        quantization_tables(&mut src, 2)?;
    }
    let frame_marker = data.len() - src.len() - 1;
    let frame = segment(&mut src, 0xc0)?.strip_prefix(&[8])?;
    let height = u16::from_be_bytes(frame.get(..2)?.try_into().ok()?) as usize;
    let width = u16::from_be_bytes(frame.get(2..4)?.try_into().ok()?) as usize;
    const COLOR_SCAN: &[u8] = &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0];
    // Each entry is a block's DC table index in MCU order. 4:2:0 stores
    // four Y blocks followed by a single pair of Cb and Cr blocks.
    let (blocks, scan): (&[usize], &[u8]) = match (wic, frame.get(4..)?) {
        (false, [1, 1, 0x11, 0]) => (&[0], &[1, 1, 0, 0, 63, 0]),
        (false, [3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]) => (&[0, 2, 2], COLOR_SCAN),
        (true, [3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]) => (&[0, 0, 0, 0, 2, 2], COLOR_SCAN),
        _ => return None,
    };
    let side = if wic { 16 } else { 8 };
    let mcus = height.div_ceil(side) * width.div_ceil(side);
    let groups = if blocks.len() == 1 { 1 } else { 2 };
    if !wic {
        quantization_tables(&mut src, groups)?;
    }
    let prefix = &data[..data.len() - src.len() - 2];
    let mut tables = Vec::new();
    for &id in &IDS[..2 * groups] {
        let dht = segment(&mut src, 0xc4)?.strip_prefix(&[id])?;
        tables.push(decode_table(dht, id < 0x10)?);
    }
    let sos = src;
    if segment(&mut src, 0xda)? != scan || mcus == 0 {
        return None;
    }
    let height_at = frame_marker + 4;
    let source = bands::Scan::new(data, src, mcus, height_at, more)?;
    // Collect both alternatives in the same passes. Bound the additional
    // scan buffers and progressive decoding memory (including block padding).
    let mut scans =
        (!export && data.len() > 65536 && data.len() <= 4 * 1024 * 1024 && mcus <= 62500)
            .then(|| progressive::Scans::new(groups == 2));
    let mut freq = [[0; 256]; 4];
    source.read(
        &tables,
        blocks,
        cancel,
        |table, component, first, symbol, value| {
            freq[table][symbol as usize] += 1;
            if let Some(p) = &mut scans {
                p.add(component, first, symbol, value);
            }
        },
    )?;
    scans = scans.and_then(progressive::Scans::prepare);

    let mut out = Vec::with_capacity(source.original_len);
    out.extend_from_slice(prefix);
    out[height_at..height_at + 2].copy_from_slice(&source.height.to_be_bytes());
    // Share a single DHT marker across the new tables.
    out.extend_from_slice(&[0xff, 0xc4, 0, 0]);
    let length_at = out.len() - 2;
    let mut codes = Vec::new();
    for i in 0..tables.len() {
        out.push(IDS[i]);
        codes.push(write_table(&freq[i], &mut out)?);
    }
    let length = (out.len() - length_at) as u16;
    out[length_at..length_at + 2].copy_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&sos[..sos.len() - src.len()]);
    let mut bits = Writer {
        out,
        pending: 0,
        count: 0,
    };
    source.read(
        &tables,
        blocks,
        cancel,
        |table, component, first, symbol, amplitude| {
            let (code, length) = codes[table][symbol as usize];
            let extra = symbol & 15;
            bits.put((u32::from(code) << extra) | amplitude, length + extra);
            if let Some(p) = &mut scans {
                p.add(component, first, symbol, amplitude);
            }
        },
    )?;
    bits.put(0x7f, 7); // Flush the last partial byte with ones.
    bits.out.extend_from_slice(&[0xff, 0xd9]);
    if let Some(packed) =
        scans.and_then(|p| p.finish(prefix, frame_marker, data.len().min(bits.out.len())))
    {
        return Some(packed);
    }
    (bits.out.len() < source.original_len).then_some(bits.out)
}

// The next 16 bits determine one symbol and its length. At most four tables
// (512 KiB altogether), independent of the image dimensions.
type DecodeTable = Vec<(u8, u8)>;

fn decode_table(dht: &[u8], dc: bool) -> Option<DecodeTable> {
    let mut table = vec![(0, 0); 65536];
    let mut seen = [false; 256];
    let mut values = dht.get(16..)?.iter();
    let mut start = 0;
    for (i, &count) in dht[..16].iter().enumerate() {
        for _ in 0..count {
            let value = *values.next()?;
            let valid = if dc {
                value <= 11
            } else {
                matches!(value, 0 | 0xf0) || (1..=10).contains(&(value & 15))
            };
            if !valid || seen[value as usize] {
                return None;
            }
            seen[value as usize] = true;
            let end = start + (1 << (15 - i));
            table.get_mut(start..end)?.fill((value, i as u8 + 1));
            start = end;
        }
    }
    (start < 65536 && values.len() == 0).then_some(table)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pending: u32,
    count: u8,
}

impl Reader<'_> {
    #[inline]
    fn fill(&mut self, needed: u8) -> Option<()> {
        while self.count < needed && !self.bytes.is_empty() {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = if byte == 0xff {
                rest.strip_prefix(&[0])?
            } else {
                rest
            };
            self.pending = (self.pending << 8) | u32::from(byte);
            self.count += 8;
        }
        Some(())
    }

    #[inline]
    fn symbol(&mut self, table: &DecodeTable) -> Option<(u8, u32)> {
        self.fill(16)?;
        if self.count == 0 {
            return None;
        }
        // Zero extension is solely for the lookup at the end of the scan.
        let key = (self.pending << (32 - self.count)) >> 16;
        let (symbol, length) = table[key as usize];
        if length == 0 || length > self.count {
            return None;
        }
        self.count -= length;
        let extra = symbol & 15;
        if self.count < extra {
            self.fill(extra)?;
        }
        self.count = self.count.checked_sub(extra)?;
        Some((symbol, (self.pending >> self.count) & ((1 << extra) - 1)))
    }
}

fn visit(
    bytes: &[u8],
    tables: &[DecodeTable],
    blocks: &[usize],
    mcus: usize,
    cancel: &AtomicBool,
    mut emit: impl FnMut(usize, usize, u8, u8, u32),
) -> Option<()> {
    let mut input = Reader {
        bytes,
        pending: 0,
        count: 0,
    };
    for mcu in 0..mcus {
        if mcu % 512 == 0 && cancel.load(Ordering::Acquire) {
            return None;
        }
        for (component, &dc) in blocks.iter().enumerate() {
            let (category, value) = input.symbol(&tables[dc])?;
            emit(dc, component, 0, category, value);
            let mut next = 1;
            while next < 64 {
                let (run_size, value) = input.symbol(&tables[dc + 1])?;
                emit(dc + 1, component, next, run_size, value);
                if run_size == 0 {
                    break;
                }
                // Includes ZRL (0xf0), which advances by 16 zeroes.
                next += (run_size >> 4) + 1;
                if next > 64 {
                    return None;
                }
            }
        }
    }
    let mask = (1 << input.count) - 1;
    (input.bytes.is_empty() && input.count < 8 && input.pending & mask == mask).then_some(())
}

// JPEG Annex K. Count Huffman tree depths, then redistribute any codes
// deeper than 16 without violating the prefix constraint.
fn write_table(freq: &Frequencies, out: &mut Vec<u8>) -> Option<Codes> {
    let mut symbols: Vec<usize> = (0..256).filter(|&s| freq[s] != 0).collect();
    symbols.sort_by_key(|&s| Reverse(freq[s]));
    let n = symbols.len();
    if n == 0 {
        return None;
    }
    let mut heap = BinaryHeap::new();
    for (i, &s) in symbols.iter().enumerate() {
        heap.push(Reverse((freq[s], i)));
    }
    heap.push(Reverse((1, n))); // Reserve the forbidden all-ones code.
    let mut parent = vec![0; 2 * n + 1];
    for node in n + 1..=2 * n {
        let Reverse((a, x)) = heap.pop()?;
        let Reverse((b, y)) = heap.pop()?;
        parent[x] = node;
        parent[y] = node;
        heap.push(Reverse((a + b, node)));
    }
    let mut counts = vec![0usize; (n + 1).max(17)];
    for leaf in 0..=n {
        let mut node = leaf;
        let mut depth = 0;
        while node != 2 * n {
            node = parent[node];
            depth += 1;
        }
        counts[depth] += 1;
    }
    for deep in (17..counts.len()).rev() {
        while counts[deep] > 0 {
            let short = (1..deep - 1).rev().find(|&i| counts[i] > 0)?;
            counts[deep] = counts[deep].checked_sub(2)?;
            counts[deep - 1] += 1;
            counts[short] -= 1;
            counts[short + 1] += 2;
        }
    }
    let longest = (1..=16).rev().find(|&i| counts[i] > 0)?;
    counts[longest] -= 1;
    let mut codes = [(0, 0); 256];
    let mut code = 0u32;
    let mut iter = symbols.iter();
    for (length, &count) in counts.iter().enumerate().take(17).skip(1) {
        out.push(u8::try_from(count).ok()?);
        code <<= 1;
        for _ in 0..count {
            codes[*iter.next()?] = (code as u16, length as u8);
            code += 1;
        }
    }
    out.extend(symbols.into_iter().map(|s| s as u8));
    Some(codes)
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    pending: u64,
    count: u8,
}

impl Writer {
    #[inline]
    fn put(&mut self, bits: u32, count: u8) {
        self.pending = (self.pending << count) | u64::from(bits);
        self.count += count;
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.pending >> self.count) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{
        ExtendedColorType::{L8, Rgb8},
        codecs::jpeg::JpegEncoder,
    };

    fn jpeg(w: u32, h: u32, channels: usize, pixels: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, 78)
            .encode(pixels, w, h, if channels == 1 { L8 } else { Rgb8 })
            .unwrap();
        buf
    }

    #[test]
    fn identical_decoded_samples_and_no_growth() {
        let cancel = AtomicBool::new(false);
        for channels in [1, 3] {
            let mut noise = 19u32;
            let noisy: Vec<_> = (0..259 * 131 * channels)
                .map(|_| {
                    noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                    (noise >> 24) as u8
                })
                .collect();
            for src in [
                jpeg(1, 1, channels, &vec![128; channels]),
                jpeg(256, 256, channels, &vec![42; 256 * 256 * channels]),
                jpeg(259, 131, channels, &noisy),
            ] {
                let packed = optimize(&src, &cancel).unwrap().unwrap();
                assert!(packed.len() < src.len());
                let before = image::load_from_memory(&src).unwrap();
                let after = image::load_from_memory(&packed).unwrap();
                assert_eq!(before.color(), after.color());
                assert_eq!(before.as_bytes(), after.as_bytes());
                assert!(optimize(&packed, &cancel).unwrap().is_none());
                let exported = optimize_export_jpeg(&src, &cancel).unwrap().unwrap();
                assert!(exported.len() < src.len());
                let exported = image::load_from_memory(&exported).unwrap();
                assert_eq!(before.as_bytes(), exported.as_bytes());
            }
        }
    }

    #[test]
    fn export_preserves_windows_420_with_partial_edge_blocks() {
        // Construct a 17 x 15 WIC-style scan using the standard tables from
        // the image encoder. Move DQT before SOF and set 2x2 Y sampling.
        let mut src = jpeg(17, 15, 3, &[128; 17 * 15 * 3]);
        assert_eq!(&src[20..22], &[0xff, 0xc0]);
        src[20 + 11] = 0x22;
        src[20..20 + 19 + 2 * 69].rotate_left(19);
        let sos = src.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
        src.truncate(sos + 14);
        // Two MCUs. Four Y blocks (DC +31, EOB) then Cb, Cr (DC 0, EOB).
        for _ in 0..2 {
            src.extend_from_slice(&[0xdf, 0xad, 0xfa, 0xdf, 0xad, 0xfa, 0]);
        }
        src.extend_from_slice(&[0xff, 0xd9]);
        let cancel = AtomicBool::new(false);
        assert!(optimize(&src, &cancel).unwrap().is_none());
        assert!(optimize_export_jpeg(&src, &AtomicBool::new(true)).is_err());
        let packed = optimize_export_jpeg(&src, &cancel).unwrap().unwrap();
        assert!(packed.len() < src.len());
        let before = image::load_from_memory(&src).unwrap();
        let after = image::load_from_memory(&packed).unwrap();
        assert_eq!(before.as_bytes(), after.as_bytes());
        let sampling = 20 + 2 * 69 + 11;
        src[sampling] = 0x21;
        assert!(optimize_export_jpeg(&src, &cancel).unwrap().is_none());
        src[sampling] = 0x22;
        src.remove(src.len() - 3);
        assert!(optimize_export_jpeg(&src, &cancel).unwrap().is_none());
    }

    #[test]
    fn progressive_gradient_and_noise_preserve_samples() {
        // Odd image edges, sparse chroma and a high-band EOB run long
        // enough to span the 32767-block limit.
        let (width, height) = (1551, 1393);
        let mut seed = 42u32;
        for noise in [false, true] {
            let mut pixels = Vec::new();
            for y in 0..height {
                for x in 0..width {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let ramp = ((x + y) % 192) as u8;
                    let l = if noise { (seed >> 24) as u8 } else { ramp };
                    pixels.extend_from_slice(&[l, l, if noise { l } else { l + (y / 32) as u8 }]);
                }
            }
            let src = jpeg(width, height, 3, &pixels);
            assert!(src.len() > 65536);
            let packed = optimize(&src, &AtomicBool::new(false)).unwrap().unwrap();
            assert!(packed.len() < src.len());
            assert!(packed.windows(2).any(|p| p == [0xff, 0xc2]));
            let before = image::load_from_memory(&src).unwrap();
            let after = image::load_from_memory(&packed).unwrap();
            assert!(before.as_bytes() == after.as_bytes());
        }
    }

    #[test]
    fn long_codes_are_limited_and_the_all_ones_code_is_unused() {
        let mut freq = [0; 256];
        let mut next = (1, 1);
        for value in freq.iter_mut().take(30) {
            *value = next.0;
            next = (next.1, next.0 + next.1);
        }
        let mut buf = Vec::new();
        let codes = write_table(&freq, &mut buf).unwrap();
        assert_eq!(buf.len(), 16 + 30);
        let mut capacity = 1u32 << 16;
        for &(code, length) in &codes[..30] {
            assert!((1..=16).contains(&length));
            assert!(u32::from(code) < (1 << length) - 1);
            capacity -= 1 << (16 - length);
        }
        assert_eq!(capacity, 1);
    }

    #[test]
    fn cancellation_and_incomplete_scan() {
        let mut src = jpeg(32, 32, 1, &[0; 1024]);
        assert!(optimize(&src, &AtomicBool::new(true)).is_err());
        src.remove(src.len() - 3);
        assert!(optimize(&src, &AtomicBool::new(false)).unwrap().is_none());
    }
}
