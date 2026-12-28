//! Less common raster formats. Keep TIFF decoding page-by-page, honour
//! planar data and pixel aspect ratio, and read the merged PSD composite.
use super::*;
use std::io::{Read, Seek};

fn unpack(data: &[u8], width: usize, height: usize, bits: usize) -> Result<Vec<u8>> {
    ensure!(matches!(bits, 1 | 2 | 4 | 8), INVALID);
    let stride = (width * bits).div_ceil(8);
    ensure!(data.len() >= stride * height, DAMAGED);
    let mask = ((1u16 << bits) - 1) as u8;
    let mut samples = Vec::with_capacity(width * height);
    for row in data.chunks_exact(stride).take(height) {
        for x in 0..width {
            let p = x * bits;
            samples.push((row[p / 8] >> (8 - bits - p % 8)) & mask);
        }
    }
    Ok(samples)
}

fn cmyk(mut data: Vec<u8>, inverted: bool) -> Vec<u8> {
    let pixels = data.len() / 4;
    let light = |n: u8| if inverted { n as u16 } else { 255 - n as u16 };
    for i in 0..pixels {
        let k = light(data[4 * i + 3]);
        for c in 0..3 {
            data[i * 3 + c] = ((light(data[i * 4 + c]) * k + 127) / 255) as u8;
        }
    }
    data.truncate(pixels * 3);
    data
}

fn image(w: u32, h: u32, components: usize, data: Vec<u8>) -> Result<DynamicImage> {
    Ok(match components {
        1 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, data).context(DAMAGED)?),
        2 => {
            DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(w, h, data).context(DAMAGED)?)
        }
        3 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, data).context(DAMAGED)?),
        4 => DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, h, data).context(DAMAGED)?),
        _ => bail!(INVALID),
    })
}

pub(super) fn tiff<R: Read + Seek>(
    r: R,
    pdf: &mut Writer,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<()> {
    use ::tiff::{
        ColorType,
        decoder::{Decoder, DecodingResult, ifd::Value},
        tags::Tag,
    };
    let mut limits = ::tiff::decoder::Limits::default();
    limits.decoding_buffer_size = 768 * 1024 * 1024;
    limits.ifd_value_size = 16 * 1024 * 1024;
    let mut d = Decoder::new(r).context(INVALID)?.with_limits(limits);
    let mut pages = 0;
    let mut total = 0u64;
    loop {
        check(cancel)?;
        pages += 1;
        let (w, h) = d.dimensions()?;
        total = total.saturating_add(u64::from(w) * u64::from(h));
        ensure!(
            pages <= crate::guard::MAX_PAGES && total <= 1_500_000_000,
            TOO_LARGE
        );
        let n = pixels(w, h)?;
        let color = d.colortype()?;
        let orientation = d.get_tag_u32(Tag::Orientation).unwrap_or(1) as u8;
        let units = match d.get_tag_u32(Tag::ResolutionUnit) {
            Ok(3) => 2.54,
            Ok(1) => 0.,
            _ => 1.,
        };
        let mut read = |t| match d.get_tag(t).ok()? {
            Value::Rational(x, y) if y > 0 => Some(units * f64::from(x) / f64::from(y)),
            _ => None,
        };
        let dpi = read(Tag::XResolution).zip(read(Tag::YResolution));
        let icc = d.get_tag_u8_vec(Tag::IccProfile).ok();
        let mut decoded = DecodingResult::U8(Vec::new());
        let layout = d.read_image_to_buffer(&mut decoded).context(DAMAGED)?;
        let mut data = match decoded {
            DecodingResult::U8(v) => v,
            DecodingResult::U16(v) => v
                .into_iter()
                .map(|v| ((v as u32 + 128) / 257) as u8)
                .collect(),
            DecodingResult::F32(v) => v.into_iter().map(|v| (v * 255.).round() as u8).collect(),
            DecodingResult::U32(v) => v.into_iter().map(|v| (v >> 24) as u8).collect(),
            DecodingResult::I32(v) => {
                let lo = *v.iter().min().context(DAMAGED)? as f64;
                let hi = *v.iter().max().context(DAMAGED)? as f64;
                let (lo, hi) = if lo >= 0. && hi <= 255. {
                    (0., 255.)
                } else if lo >= 0. && hi <= 65535. {
                    (0., 65535.)
                } else {
                    (lo, hi)
                };
                v.into_iter()
                    .map(|v| (((v as f64 - lo) * 255.) / (hi - lo).max(1.)).round() as u8)
                    .collect()
            }
            _ => bail!(INVALID),
        };
        if layout.planes > 1 {
            ensure!(
                layout.planes <= 4 && data.len() == n * layout.planes,
                DAMAGED
            );
            let mut interleaved = vec![0; data.len()];
            for (i, channel) in data.chunks_exact(n).enumerate() {
                for (pix, &val) in interleaved.chunks_exact_mut(layout.planes).zip(channel) {
                    pix[i] = val;
                }
            }
            data = interleaved;
        }
        let channels = match color {
            ColorType::Gray(bits @ (1 | 2 | 4)) => {
                data = unpack(&data, w as usize, h as usize, bits as usize)?;
                let step = 255 / ((1 << bits) - 1);
                for value in &mut data {
                    *value *= step;
                }
                1
            }
            ColorType::Gray(_) => 1,
            ColorType::GrayA(_) => 2,
            ColorType::RGB(_) => 3,
            ColorType::RGBA(_) => 4,
            ColorType::CMYK(_) => {
                data = cmyk(data, false);
                3
            }
            ColorType::Palette(bits @ (1 | 2 | 4 | 8)) => {
                let map = d.get_tag_u16_vec(Tag::ColorMap)?;
                let count = 1usize << bits;
                ensure!(map.len() >= 3 * count, DAMAGED);
                let indices = unpack(&data, w as usize, h as usize, bits as usize)?;
                data = Vec::with_capacity(n * 3);
                for id in indices {
                    for c in 0..3 {
                        data.push((map[c * count + id as usize] >> 8) as u8);
                    }
                }
                3
            }
            _ => bail!(INVALID),
        };
        let frame = Frame {
            image: image(w, h, channels, data)?,
            orientation,
            dpi,
            icc,
            bilevel: color == ColorType::Gray(1),
            lossy: false,
        };
        frame.save(pdf, opts, cancel)?;
        if !d.more_images() {
            break;
        }
        d.next_image().context(DAMAGED)?;
    }
    Ok(())
}

pub(super) fn pcx(bytes: &[u8]) -> Result<Frame> {
    ensure!(
        bytes.len() >= 128 && bytes[0] == 10 && bytes[2] <= 1,
        INVALID
    );
    let u16le = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]) as usize;
    let w = (u16le(8) + 1).checked_sub(u16le(4)).context(DAMAGED)?;
    let h = (u16le(10) + 1).checked_sub(u16le(6)).context(DAMAGED)?;
    let n = pixels(w as u32, h as u32)?;
    let dpi = Some((u16le(12) as f64, u16le(14) as f64));
    let bits = bytes[3] as usize;
    let planes = bytes[65] as usize;
    let stride = u16le(66);
    ensure!(
        matches!(bits, 1 | 2 | 4 | 8) && stride * 8 >= w * bits,
        INVALID
    );
    ensure!(
        planes * bits <= 4 || (bits == 8 && matches!(planes, 1 | 3 | 4)),
        INVALID
    );
    ensure!(
        planes >= 1 && stride * planes * h <= 1024 * 1024 * 1024,
        TOO_LARGE
    );
    let mut rgb = Vec::with_capacity(n * 3);
    let pal = if bits == 8 && planes == 1 {
        bytes
            .get(bytes.len().saturating_sub(769)..)
            .filter(|p| p.len() == 769 && p[0] == 12)
            .map(|p| &p[1..])
    } else {
        Some(&bytes[16..64])
    };
    let mut input = &bytes[128..];
    let mut row = Vec::with_capacity(stride * planes);
    for _ in 0..h {
        row.clear();
        while row.len() < stride * planes {
            let (&byte, tail) = input.split_first().context(DAMAGED)?;
            input = tail;
            if bytes[2] == 1 && byte >= 192 {
                let count = (byte & 63) as usize;
                ensure!(count > 0 && row.len() + count <= stride * planes, DAMAGED);
                row.resize(row.len() + count, *input.first().context(DAMAGED)?);
                input = &input[1..];
            } else {
                row.push(byte);
            }
        }
        if bits == 8 && planes >= 3 {
            for x in 0..w {
                rgb.extend_from_slice(&[row[x], row[x + stride], row[x + stride * 2]]);
            }
        } else {
            let mut indices = vec![0; w];
            for (i, plane) in row.chunks_exact(stride).enumerate() {
                for (dst, b) in indices.iter_mut().zip(unpack(plane, w, 1, bits)?) {
                    *dst |= b << (i * bits);
                }
            }
            for index in indices {
                let i = index as usize * 3;
                if let Some(palette) = pal {
                    rgb.extend_from_slice(&palette[i..i + 3]);
                } else {
                    rgb.extend_from_slice(&[index; 3]);
                }
            }
        }
    }
    Ok(Frame {
        dpi,
        ..Frame::new(image(w as u32, h as u32, 3, rgb)?)
    })
}

fn u16be(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
fn u32be(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (first, tail) = buf.split_at_checked(n).context(DAMAGED)?;
    *buf = tail;
    Ok(first)
}

fn packbits(mut run: &[u8], out: &mut [u8]) -> Result<()> {
    let mut cursor = 0;
    while cursor < out.len() {
        let code = take(&mut run, 1)?[0] as usize;
        if code == 128 {
            continue;
        }
        let n = if code < 128 { code + 1 } else { 257 - code };
        let slice = out.get_mut(cursor..cursor + n).context(DAMAGED)?;
        if code < 128 {
            slice.copy_from_slice(take(&mut run, n)?);
        } else {
            slice.fill(take(&mut run, 1)?[0]);
        }
        cursor += n;
    }
    Ok(())
}

pub(super) fn psd(mut b: &[u8]) -> Result<Frame> {
    let header = take(&mut b, 26)?;
    ensure!(&header[..6] == b"8BPS\0\x01", INVALID);
    let layers = u16be(&header[12..]) as usize;
    let (h, w) = (u32be(&header[14..]), u32be(&header[18..]));
    let depth = u16be(&header[22..]);
    let mode = u16be(&header[24..]);
    let n = pixels(w, h)?;
    ensure!(matches!(depth, 8 | 16) && layers <= 56, INVALID);
    let channels = match mode {
        1 | 2 => 1,
        3 => 3,
        4 => 4,
        _ => bail!(INVALID),
    };
    ensure!(layers >= channels, INVALID);
    let mut sections = Vec::with_capacity(3);
    for _ in 0..3 {
        let len = u32be(take(&mut b, 4)?) as usize;
        sections.push(take(&mut b, len)?);
    }
    let compression = u16be(take(&mut b, 2)?);
    let stride = (depth / 8) as usize;
    let row_bytes = w as usize * stride;
    let expected = n * channels * stride;
    ensure!(expected <= 1024 * 1024 * 1024, TOO_LARGE);
    let mut interleaved = vec![0; n * channels];
    let mut row = vec![0; row_bytes];
    let mut runs = if compression == 1 {
        take(&mut b, layers * h as usize * 2)?
    } else {
        &[]
    };
    let mut zip = flate2::read::ZlibDecoder::new(b);
    for c in 0..channels {
        for y in 0..h as usize {
            match compression {
                0 => row.copy_from_slice(take(&mut b, row_bytes)?),
                1 => {
                    let len = u16be(take(&mut runs, 2)?) as usize;
                    packbits(take(&mut b, len)?, &mut row)?;
                }
                2 | 3 => {
                    zip.read_exact(&mut row)?;
                    if compression == 3 {
                        if stride == 1 {
                            for j in 1..row.len() {
                                row[j] = row[j].wrapping_add(row[j - 1]);
                            }
                        } else {
                            for j in (2..row.len()).step_by(2) {
                                let x = u16be(&row[j..]).wrapping_add(u16be(&row[j - 2..]));
                                row[j..j + 2].copy_from_slice(&x.to_be_bytes());
                            }
                        }
                    }
                }
                _ => bail!(INVALID),
            }
            for (x, &v) in row.iter().step_by(stride).enumerate() {
                interleaved[(y * w as usize + x) * channels + c] = v;
            }
        }
    }
    let (components, out) = match mode {
        2 => {
            let map = sections[0];
            ensure!(map.len() >= 768, DAMAGED);
            let mut rgb = Vec::with_capacity(n * 3);
            for i in interleaved {
                let j = i as usize;
                rgb.extend_from_slice(&[map[j], map[j + 256], map[j + 512]]);
            }
            (3, rgb)
        }
        4 => (3, cmyk(interleaved, true)),
        _ => (channels, interleaved),
    };
    Ok(Frame::new(image(w, h, components, out)?))
}
