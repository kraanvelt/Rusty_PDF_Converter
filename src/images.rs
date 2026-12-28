//! Image conversion. Each decoder produces a single page at a time. Flatten
//! transparency in place, resample only in Small mode, and apply orientation
//! in page coordinates to avoid rotating or copying large bitmaps.
mod entropy;
mod native;
mod pdf;
mod predict;
mod special;

use crate::{Options, check};
use anyhow::{Context, Result, bail, ensure};
pub(crate) use entropy::{encode_export_scan, optimize_export_jpeg};
use fast_image_resize as fir;
use flate2::{Compression, write::ZlibEncoder};
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader};
use pdf::{Encoding, Placement, Writer};
use std::{
    fs,
    io::{BufReader, Cursor, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const INVALID: &str = "This doesn't look like a valid picture file.";
const DAMAGED: &str = "The picture is damaged or incomplete.";
const TOO_LARGE: &str = "This picture is too large to convert.";
const MAX_PIXELS: u64 = 180_000_000;
type Dpi = Option<(f64, f64)>;

fn pixels(w: u32, h: u32) -> Result<usize> {
    ensure!(w > 0 && h > 0, DAMAGED);
    let n = u64::from(w) * u64::from(h);
    ensure!(n <= MAX_PIXELS && w <= 250_000 && h <= 250_000, TOO_LARGE);
    Ok(n as usize)
}

struct Frame {
    image: DynamicImage,
    orientation: u8,
    dpi: Dpi,
    icc: Option<Vec<u8>>,
    lossy: bool,
    bilevel: bool,
}
impl Frame {
    fn new(image: DynamicImage) -> Self {
        Self {
            image,
            orientation: 1,
            dpi: None,
            icc: None,
            lossy: false,
            bilevel: false,
        }
    }

    fn save(self, pdf: &mut Writer, opts: &Options, cancel: &AtomicBool) -> Result<()> {
        check(cancel)?;
        let size = self.image.dimensions();
        pixels(size.0, size.1)?;
        let place = Placement::new(size, self.dpi, self.orientation, opts);
        let (mut data, channels) = flatten(self.image);
        if let Some(profile) = self.icc.filter(|_| channels == 3) {
            normalize(&mut data, &profile, size.0, cancel)?;
        }
        check(cancel)?;
        let small = opts.quality == "small" && !self.bilevel;
        let jpeg = small || (self.lossy && opts.quality == "high");
        let target = if small { place.at_150dpi(size) } else { size };
        if size != target {
            let t = if channels == 3 {
                fir::PixelType::U8x3
            } else {
                fir::PixelType::U8
            };
            let original = fir::images::Image::from_vec_u8(size.0, size.1, data, t)?;
            let mut resized = fir::images::Image::new(target.0, target.1, t);
            fir::Resizer::new().resize(&original, &mut resized, None)?;
            data = resized.into_vec();
            check(cancel)?;
        }
        let (enc, compressed) = if jpeg {
            let mut v = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut v,
                if small { 78 } else { 95 },
            );
            let color = if channels == 3 {
                image::ExtendedColorType::Rgb8
            } else {
                image::ExtendedColorType::L8
            };
            enc.encode(&data, target.0, target.1, color)?;
            // Flat graphics can cost more as JPEG than as lossless deflate,
            // even at 150 dpi. Leave camera and other lossy sources alone.
            if small
                && !self.lossy
                && let Some(bytes) = deflate_smaller(&data, v.len(), cancel)?
            {
                predict::encode(&data, target, channels, Some(bytes), cancel)?
            } else {
                // Decide whether to use lossless graphics compression first,
                // exactly as in 2.0. Repack only the JPEG that would be saved.
                if small && let Some(packed) = entropy::optimize(&v, cancel)? {
                    v = packed;
                }
                (Encoding::Jpeg, v)
            }
        } else if opts.quality != "high" {
            predict::encode(&data, target, channels, None, cancel)?
        } else {
            (Encoding::Deflate, deflate(&data, cancel)?)
        };
        drop(data);
        check(cancel)?;
        pdf.page(place, target, channels, enc, &compressed, None)
    }
}

fn deflate(data: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    for chunk in data.chunks(512 * 1024) {
        check(cancel)?;
        enc.write_all(chunk)?;
    }
    Ok(enc.finish()?)
}

fn deflate_smaller(data: &[u8], limit: usize, cancel: &AtomicBool) -> Result<Option<Vec<u8>>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    for chunk in data.chunks(32 * 1024) {
        check(cancel)?;
        enc.write_all(chunk)?;
        // Once the compressed prefix is as large as the whole JPEG, no
        // remaining input can make deflate the smaller choice.
        if enc.get_ref().len() >= limit {
            return Ok(None);
        }
    }
    check(cancel)?;
    let bytes = enc.finish()?;
    Ok((bytes.len() < limit).then_some(bytes))
}

fn flatten(image: DynamicImage) -> (Vec<u8>, u8) {
    if !image.color().has_alpha() {
        return if image.color().has_color() {
            (image.into_rgb8().into_raw(), 3)
        } else {
            (image.into_luma8().into_raw(), 1)
        };
    }
    let mut rgba = image.into_rgba8().into_raw();
    let count = rgba.len() / 4;
    // Compact left to right. A pixel is always completely read before writing
    // its composited RGB, even when the two slices overlap.
    for i in 0..count {
        let a = rgba[4 * i + 3] as u16;
        for j in 0..3 {
            let channel = rgba[4 * i + j] as u16;
            rgba[3 * i + j] = ((channel * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    rgba.truncate(3 * count);
    (rgba, 3)
}

fn normalize(rgb: &mut [u8], profile: &[u8], width: u32, cancel: &AtomicBool) -> Result<()> {
    use moxcms::{ColorProfile, Layout, TransformOptions};
    let Ok(src) = ColorProfile::new_from_slice(profile) else {
        return Ok(());
    };
    let Ok(transform) = src.create_transform_8bit(
        Layout::Rgb,
        &ColorProfile::new_srgb(),
        Layout::Rgb,
        TransformOptions::default(),
    ) else {
        return Ok(());
    };
    let mut scratch = vec![0; 3 * width as usize];
    for row in rgb.chunks_exact_mut(scratch.len()) {
        check(cancel)?;
        transform.transform(row, &mut scratch)?;
        row.copy_from_slice(&scratch);
    }
    Ok(())
}

fn exif_dpi(data: &[u8]) -> Dpi {
    use exif::{In, Tag, Value};
    let exif = exif::Reader::new().read_raw(data.to_vec()).ok()?;
    let value = |tag| Some(&exif.get_field(tag, In::PRIMARY)?.value);
    let unit = match value(Tag::ResolutionUnit).and_then(|v| v.get_uint(0)) {
        Some(3) => 2.54,
        Some(1) => return None,
        _ => 1.,
    };
    let read = |tag| match value(tag)? {
        Value::Rational(a) => Some(a.first()?.to_f64() * unit),
        _ => None,
    };
    Some((read(Tag::XResolution)?, read(Tag::YResolution)?))
}

fn density(ext: &str, b: &[u8]) -> Dpi {
    let be = |v: &[u8]| u32::from_be_bytes(v.try_into().unwrap()) as f64;
    let le = |v: &[u8]| u32::from_le_bytes(v.try_into().unwrap()) as f64;
    if b.get(6..11) == Some(b"JFIF\0") && b.len() >= 18 {
        let unit = match b[13] {
            1 => 1.,
            2 => 2.54,
            _ => return None,
        };
        return Some((
            unit * u16::from_be_bytes([b[14], b[15]]) as f64,
            unit * u16::from_be_bytes([b[16], b[17]]) as f64,
        ));
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut chunks = &b[8..];
        while chunks.len() >= 12 {
            let n = be(&chunks[..4]) as usize;
            if n + 12 > chunks.len() {
                break;
            }
            match &chunks[4..8] {
                b"IDAT" => break,
                b"pHYs" if n == 9 && chunks[16] == 1 => {
                    return Some((be(&chunks[8..12]) * 0.0254, be(&chunks[12..16]) * 0.0254));
                }
                _ => chunks = &chunks[n + 12..],
            }
        }
    }
    if matches!(ext, "bmp" | "dib") && b.starts_with(b"BM") && b.len() >= 46 {
        let pair = (le(&b[38..42]) * 0.0254, le(&b[42..46]) * 0.0254);
        // Most Windows bitmaps, including Pillow-generated bitmaps, carry
        // rounded pixels-per-metre. The original converter rounds to DPI.
        return Some((pair.0.round(), pair.1.round()));
    }
    None
}

fn jpeg(data: &[u8], pdf: &mut Writer, opts: &Options, cancel: &AtomicBool) -> Result<()> {
    use zune_core::{bytestream::ZCursor, options::DecoderOptions};
    use zune_jpeg::{JpegDecoder, ScanlineReadStatus, ScanlineStatus};
    let options = DecoderOptions::default()
        .set_max_width(65535)
        .set_max_height(65535)
        .set_strict_mode(true);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options);
    dec.decode_headers().context(DAMAGED)?;
    let info = dec.info().context(INVALID)?;
    let size = (u32::from(info.width), u32::from(info.height));
    pixels(size.0, size.1)?;
    let orientation = dec
        .exif()
        .and_then(|v| image::metadata::Orientation::from_exif_chunk(v))
        .map_or(1, |v| v.to_exif());
    let dpi = dec
        .exif()
        .and_then(|v| exif_dpi(v))
        .or_else(|| density("jpg", data));
    let icc = dec.icc_profile();
    if opts.quality == "small" || !matches!(info.components, 1 | 3 | 4) {
        let rgb = dec.decode().context(DAMAGED)?;
        let image = if rgb.len() == size.0 as usize * size.1 as usize {
            DynamicImage::ImageLuma8(
                image::GrayImage::from_raw(size.0, size.1, rgb).context(INVALID)?,
            )
        } else {
            DynamicImage::ImageRgb8(
                image::RgbImage::from_raw(size.0, size.1, rgb).context(INVALID)?,
            )
        };
        return Frame {
            orientation,
            dpi,
            icc,
            lossy: true,
            ..Frame::new(image)
        }
        .save(pdf, opts, cancel);
    }
    // Validate the entropy-coded stream, not just SOF or a trailing EOI.
    // Baseline JPEG needs only a stripe of temporary storage.
    let mut scan = dec.scanline_output();
    ensure!(
        scan.start().context(DAMAGED)? == ScanlineStatus::Ready,
        DAMAGED
    );
    loop {
        check(cancel)?;
        match scan.skip_scanlines(128).context(DAMAGED)? {
            ScanlineReadStatus::RowsProcessed { rows } if rows > 0 => {}
            ScanlineReadStatus::Complete => break,
            _ => bail!(DAMAGED),
        }
    }
    ensure!(
        scan.finish().context(DAMAGED)? == ScanlineStatus::Complete,
        DAMAGED
    );
    pdf.page(
        Placement::new(size, dpi, orientation, opts),
        size,
        info.components,
        Encoding::Jpeg,
        data,
        icc.as_deref(),
    )
}

/// An ordinary opaque PNG stores exactly the predictor stream understood by
/// PDF's FlateDecode filter. Validate one row at a time and reuse those bytes
/// without holding the full decoded picture. Maximum also tries a new
/// row predictor and retains the shorter compressed stream.
fn embed_png(
    bytes: &mut [u8],
    pdf: &mut Writer,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<bool> {
    let mut decoder = png::Decoder::new(Cursor::new(&*bytes));
    decoder.set_ignore_text_chunk(true);
    let mut reader = decoder.read_info().context(DAMAGED)?;
    let info = reader.info();
    let size = (info.width, info.height);
    pixels(size.0, size.1)?;
    if info.interlaced
        || info.bit_depth != png::BitDepth::Eight
        || info.trns.is_some()
        || info.animation_control.is_some()
        || info.icc_profile.is_some()
    {
        return Ok(false);
    }
    let channels = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Grayscale => 1,
        _ => return Ok(false),
    };
    let exif = info.exif_metadata.as_deref();
    let orientation = exif
        .and_then(image::metadata::Orientation::from_exif_chunk)
        .map_or(1, |o| o.to_exif());
    let dpi = exif.and_then(exif_dpi).or_else(|| density("png", bytes));
    let stride = size.0 as usize * channels as usize;
    let mut trial = (opts.quality == "max" && stride <= 4 * 1024 * 1024)
        .then(|| predict::Rows::new(stride, channels, zlib_rs::Strategy::Default, bytes.len()));
    let mut rows = 0;
    while let Some(row) = reader.next_row().context(DAMAGED)? {
        if let Some(t) = &mut trial {
            t.push(row.data())?;
        }
        rows += 1;
        check(cancel)?;
    }
    ensure!(rows == size.1, DAMAGED);
    reader.finish().context(DAMAGED)?;
    drop(reader);
    // Concatenate IDAT in place, omitting every header and CRC. Source
    // offsets grow faster than the write cursor so unread chunks stay intact.
    let (mut start, mut end) = (8usize, 0usize);
    loop {
        ensure!(start + 12 <= bytes.len(), DAMAGED);
        let n = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap()) as usize;
        ensure!(start + 12 + n <= bytes.len(), DAMAGED);
        match &bytes[start + 4..start + 8] {
            b"IDAT" => {
                bytes.copy_within(start + 8..start + 8 + n, end);
                end += n;
            }
            b"IEND" => break,
            _ => {}
        }
        start += 12 + n;
    }
    ensure!(end > 0, DAMAGED);
    let repacked = trial.map(predict::Rows::finish).transpose()?.flatten();
    let stream = repacked
        .as_deref()
        .filter(|v| v.len() < end)
        .unwrap_or(&bytes[..end]);
    check(cancel)?;
    pdf.page(
        Placement::new(size, dpi, orientation, opts),
        size,
        channels,
        Encoding::PngRows,
        stream,
        None,
    )?;
    Ok(true)
}

fn decode(ext: &str, bytes: &[u8]) -> Result<Frame> {
    match ext {
        "heic" | "heif" | "hif" | "avif" => {
            let limits = heifer::Options::new()
                .with_max_pixels(MAX_PIXELS)
                .with_max_threads(1)
                .with_max_memory_bytes(1024 * 1024 * 1024);
            let photo = heifer::decode_srgb_rgba8(bytes, &limits).context(DAMAGED)?;
            let img = image::RgbaImage::from_raw(photo.width, photo.height, photo.data)
                .context(INVALID)?;
            return Ok(Frame {
                lossy: true,
                ..Frame::new(img.into())
            });
        }
        "jp2" | "j2k" | "jpx" => {
            let jp = jpeg2k::Image::from_bytes(bytes).context(DAMAGED)?;
            return Ok(Frame {
                lossy: true,
                ..Frame::new((&jp).try_into()?)
            });
        }
        "dng" | "cr2" | "cr3" | "crw" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "orf" | "rw2"
        | "raf" | "pef" | "srw" => return native::raw(bytes),
        "psd" => return special::psd(bytes),
        "pcx" => return special::pcx(bytes),
        "ico" if bytes.starts_with(b"\0\0\x01\0") && bytes.len() >= 6 => {
            // The image ICO codec rejects non-RGBA PNG payloads. Decode a
            // PNG icon directly, preserving the largest available size.
            let n = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
            let entries = bytes.get(6..6 + 16 * n).context(DAMAGED)?;
            let dim = |v: u8| if v == 0 { 256 } else { v as u32 };
            let entry = entries
                .chunks_exact(16)
                .max_by_key(|e| (dim(e[0]) * dim(e[1]), u16::from_le_bytes([e[6], e[7]])))
                .context(INVALID)?;
            let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            let payload = bytes.get(offset..offset + length).context(DAMAGED)?;
            if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
                return decode("png", payload);
            }
        }
        "emf" | "wmf" => return native::metafile(bytes, ext == "wmf"),
        _ => {}
    }
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    if reader.format().is_none() && ext == "tga" {
        reader.set_format(ImageFormat::Tga);
    }
    if reader.format().is_none() && ext == "dib" {
        let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes))
            .context(DAMAGED)?;
        pixels(decoder.dimensions().0, decoder.dimensions().1)?;
        return Ok(Frame::new(DynamicImage::from_decoder(decoder)?));
    }
    let format = reader.format().context(INVALID)?;
    let mut decoder = reader.into_decoder().context(DAMAGED)?;
    pixels(decoder.dimensions().0, decoder.dimensions().1)?;
    let exif = decoder.exif_metadata().unwrap_or_default();
    let orientation = decoder.orientation().map_or(1, |o| o.to_exif());
    let dpi = exif
        .as_deref()
        .and_then(exif_dpi)
        .or_else(|| density(ext, bytes));
    let icc = decoder.icc_profile().unwrap_or_default();
    let image = DynamicImage::from_decoder(decoder).context(DAMAGED)?;
    Ok(Frame {
        image,
        orientation,
        dpi,
        icc,
        lossy: format == ImageFormat::WebP,
        bilevel: ext == "pbm",
    })
}

pub fn convert(src: &Path, out: &Path, opts: &Options, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let ext = src
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let mut pdf = Writer::new(out)?;
    if matches!(ext.as_str(), "tif" | "tiff") {
        special::tiff(BufReader::new(fs::File::open(src)?), &mut pdf, opts, cancel)?;
    } else {
        ensure!(src.metadata()?.len() <= 1024 * 1024 * 1024, TOO_LARGE);
        let mut bytes = fs::read(src)?;
        if bytes.starts_with(b"\xff\xd8\xff") {
            jpeg(&bytes, &mut pdf, opts, cancel)?;
        } else if !(opts.quality != "small"
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            && embed_png(&mut bytes, &mut pdf, opts, cancel)?)
        {
            let img = decode(&ext, &bytes)?;
            drop(bytes);
            img.save(&mut pdf, opts, cancel)?;
        }
    }
    check(cancel)?;
    pdf.finish()
}
