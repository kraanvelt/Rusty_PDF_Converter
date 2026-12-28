//! Reversible PNG scanline prediction for PDF FlateDecode (Predictor 15).
//! No colour quantization, subsampling or changes to the page transform.
use super::{Encoding, check};
use anyhow::{Result, ensure};
use std::sync::atomic::AtomicBool;
use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, Status, Strategy};

const SLAB: usize = 64 * 1024;
// A PngRows stream needs a DecodeParms dictionary absent from plain Deflate.
const EXTRA: usize = 90;

struct Stream {
    encoder: Deflate,
    output: Vec<u8>,
    buf: Vec<u8>,
}

impl Stream {
    fn new(strategy: Strategy) -> Self {
        let config = DeflateConfig {
            strategy,
            level: 6,
            mem_level: 9,
            ..Default::default()
        };
        Self {
            encoder: Deflate::new_with_config(config),
            output: Vec::new(),
            buf: vec![0; SLAB],
        }
    }

    fn write(&mut self, mut src: &[u8], finish: bool) -> Result<()> {
        let flush = if finish {
            DeflateFlush::Finish
        } else {
            DeflateFlush::NoFlush
        };
        while !src.is_empty() || finish {
            let (read, written) = (self.encoder.total_in(), self.encoder.total_out());
            let status = self
                .encoder
                .compress(src, &mut self.buf, flush)
                .map_err(|e| anyhow::anyhow!("{}", e.as_str()))?;
            let used = (self.encoder.total_in() - read) as usize;
            let n = (self.encoder.total_out() - written) as usize;
            self.output.extend_from_slice(&self.buf[..n]);
            src = &src[used..];
            if status == Status::StreamEnd {
                ensure!(src.is_empty() && finish, "Incomplete compression");
                break;
            }
            ensure!(used + n > 0, "No compression progress");
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        self.write(&[], true)?;
        Ok(self.output)
    }
}

// Score the four spatial predictors with the sum of absolute signed bytes.
// Keep only the selected row, even on multi-page scans.
fn filter<const C: usize>(dst: &mut [u8], row: &[u8], prev: &[u8]) {
    debug_assert_eq!(row.len(), prev.len());
    debug_assert_eq!(row.len() + 1, dst.len());
    let mut costs = [0u64; 5];
    for i in 0..row.len() {
        let x = row[i];
        let (a, b, c) = (
            if i >= C { row[i - C] } else { 0 },
            prev[i],
            if i >= C { prev[i - C] } else { 0 },
        );
        for (cost, pred) in costs
            .iter_mut()
            .zip([0, a, b, average(a, b), paeth(a, b, c)])
        {
            *cost += (x.wrapping_sub(pred) as i8).unsigned_abs() as u64;
        }
    }
    let mode = costs.iter().enumerate().min_by_key(|&(_, v)| v).unwrap().0;
    dst[0] = mode as u8;
    let out = &mut dst[1..];
    match mode {
        0 => out.copy_from_slice(row),
        1 => {
            out[..C].copy_from_slice(&row[..C]);
            for i in C..row.len() {
                out[i] = row[i].wrapping_sub(row[i - C]);
            }
        }
        2 => {
            for i in 0..row.len() {
                out[i] = row[i].wrapping_sub(prev[i]);
            }
        }
        3 => {
            for i in 0..row.len() {
                out[i] = row[i].wrapping_sub(average(if i >= C { row[i - C] } else { 0 }, prev[i]));
            }
        }
        _ => {
            for i in 0..C {
                out[i] = row[i].wrapping_sub(prev[i]);
            }
            for i in C..row.len() {
                out[i] = row[i].wrapping_sub(paeth(row[i - C], prev[i], prev[i - C]));
            }
        }
    }
}
#[inline]
fn average(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b)) >> 1) as u8
}
#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let x = i16::from(b) - i16::from(c);
    let y = i16::from(a) - i16::from(c);
    if x.abs() <= y.abs() && x.abs() <= (x + y).abs() {
        a
    } else if y.abs() <= (x + y).abs() {
        b
    } else {
        c
    }
}

pub(super) struct Rows {
    channels: u8,
    stride: usize,
    prev: Vec<u8>,
    row: Vec<u8>,
    stream: Option<Stream>,
    limit: usize,
}
impl Rows {
    pub(super) fn new(stride: usize, channels: u8, strategy: Strategy, limit: usize) -> Self {
        Self {
            channels,
            stride,
            prev: vec![0; stride],
            row: vec![0; stride + 1],
            stream: Some(Stream::new(strategy)),
            limit,
        }
    }
    pub(super) fn push(&mut self, row: &[u8]) -> Result<()> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(());
        };
        ensure!(row.len() == self.stride, "Unexpected scanline size");
        if self.channels == 3 {
            filter::<3>(&mut self.row, row, &self.prev)
        } else {
            filter::<1>(&mut self.row, row, &self.prev)
        }
        stream.write(&self.row, false)?;
        if stream.output.len() >= self.limit {
            self.stream = None;
        } else {
            self.prev.copy_from_slice(row);
        }
        Ok(())
    }
    pub(super) fn finish(self) -> Result<Option<Vec<u8>>> {
        let Some(stream) = self.stream else {
            return Ok(None);
        };
        let packed = stream.finish()?;
        Ok((packed.len() < self.limit).then_some(packed))
    }
}

// A short distributed sample distinguishes camera noise (run-length coding
// avoids expensive, unproductive match searches) from repeating detail.
fn strategy(data: &[u8], stride: usize, channels: u8, cancel: &AtomicBool) -> Result<Strategy> {
    if data.len() < SLAB * 4 || stride > SLAB {
        return Ok(Strategy::Default);
    }
    let count = (2 * SLAB / stride).min(128);
    let mut sample = Vec::with_capacity(count * (stride + 1));
    for n in 0..count {
        check(cancel)?;
        let pos = (n + 1) * (data.len() / stride) / (count + 1) * stride;
        let i = sample.len();
        sample.resize(i + stride + 1, 0);
        let row = &data[pos..pos + stride];
        let prev = &data[pos - stride..pos];
        if channels == 3 {
            filter::<3>(&mut sample[i..], row, prev)
        } else {
            filter::<1>(&mut sample[i..], row, prev)
        }
    }
    let trial = |strategy| -> Result<usize> {
        let mut s = Stream::new(strategy);
        s.write(&sample, false)?;
        Ok(s.finish()?.len())
    };
    let rle = trial(Strategy::Rle)?;
    let normal = trial(Strategy::Default)?;
    Ok(if rle <= normal {
        Strategy::Rle
    } else {
        Strategy::Default
    })
}

pub(super) fn encode(
    data: &[u8],
    size: (u32, u32),
    channels: u8,
    prior: Option<Vec<u8>>,
    cancel: &AtomicBool,
) -> Result<(Encoding, Vec<u8>)> {
    let stride = size.0 as usize * channels as usize;
    ensure!(
        matches!(channels, 1 | 3)
            && stride != 0
            && size.1 != 0
            && data.len() == stride * size.1 as usize,
        "Invalid pixel buffer"
    );
    // Large, very wide panoramas should not require enormous row buffers.
    if stride > 4 * 1024 * 1024 {
        return Ok((
            Encoding::Deflate,
            match prior {
                Some(v) => v,
                None => super::deflate(data, cancel)?,
            },
        ));
    }
    let method = strategy(data, stride, channels, cancel)?;
    let limit = prior
        .as_ref()
        .map_or(usize::MAX, |v| v.len().saturating_sub(EXTRA));
    let mut rows = Rows::new(stride, channels, method, limit);
    for row in data.chunks_exact(stride) {
        check(cancel)?;
        rows.push(row)?;
    }
    let predicted = rows.finish()?;
    if let Some(v) = predicted {
        // For tiny images, uniform colours and incompressible noise the
        // original stream can win including the cost of the PDF dictionary.
        if prior.is_none()
            && (data.len() < SLAB || v.len() < data.len() / 100 || v.len() > data.len() * 9 / 10)
            && let Some(plain) = super::deflate_smaller(data, v.len() + EXTRA + 1, cancel)?
        {
            return Ok((Encoding::Deflate, plain));
        }
        return Ok((Encoding::PngRows, v));
    }
    Ok((
        Encoding::Deflate,
        prior.expect("unlimited stream always returns Some"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn cancel_or_invalid_dimensions() {
        let stop = AtomicBool::new(true);
        assert!(encode(&[9; 48], (4, 4), 3, None, &stop).is_err());
        let run = AtomicBool::new(false);
        assert!(encode(&[1; 3], (2, 1), 3, None, &run).is_err());
    }
    #[test]
    fn limit_preserves_original() {
        let prior = vec![1, 2, 3];
        let (kind, bytes) = encode(
            &[64; 32 * 32],
            (32, 32),
            1,
            Some(prior.clone()),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(matches!(kind, Encoding::Deflate));
        assert_eq!(bytes, prior);
    }
    #[test]
    fn predictor_rows_round_trip_with_short_and_wide_strides() {
        for (w, c) in [(1usize, 1usize), (19, 3), (27249, 3)] {
            let stride = w * c;
            let mut noise = 336u32;
            let mut input = vec![0; stride * 9];
            for b in &mut input {
                noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (noise >> 24) as u8;
            }
            input.copy_within(0..stride, stride);
            for strategy in [Strategy::Rle, Strategy::Default] {
                let mut stream = Rows::new(stride, c as u8, strategy, usize::MAX);
                for row in input.chunks(stride) {
                    stream.push(row).unwrap();
                }
                let packed = stream.finish().unwrap().unwrap();
                let mut decoded = Vec::new();
                flate2::read::ZlibDecoder::new(&packed[..])
                    .read_to_end(&mut decoded)
                    .unwrap();
                let mut bytes = Vec::new();
                for row in decoded.chunks(stride + 1) {
                    for (i, &x) in row[1..].iter().enumerate() {
                        let n = bytes.len();
                        let a = if i < c { 0 } else { bytes[n - c] };
                        let b = if n < stride { 0 } else { bytes[n - stride] };
                        let d = if i < c || n < stride {
                            0
                        } else {
                            bytes[n - stride - c]
                        };
                        let estimate = match row[0] {
                            0 => 0,
                            1 => a,
                            2 => b,
                            3 => ((a as u16 + b as u16) / 2) as u8,
                            4 => {
                                let p = a as i16 + b as i16 - d as i16;
                                [a, b, d]
                                    .into_iter()
                                    .min_by_key(|&v| (p - v as i16).abs())
                                    .unwrap()
                            }
                            _ => panic!("invalid PNG filter"),
                        };
                        bytes.push(x.wrapping_add(estimate));
                    }
                }
                assert_eq!(input, bytes);
            }
        }
    }
}
