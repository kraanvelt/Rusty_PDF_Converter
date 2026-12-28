//! Local PDF exports. Stage a complete result on the destination volume before
//! publishing it. A cancelled multi-page export never leaves an incomplete album.
mod html;
mod layout;
mod ooxml;
#[cfg(test)]
mod tests;
mod text;

use crate::{check, render::Document};
use anyhow::{Result, bail, ensure};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use windows_sys::Win32::Storage::FileSystem::MoveFileW;

pub fn convert(input: &Path, folder: &Path, format: &str, cancel: &AtomicBool) -> Result<PathBuf> {
    check(cancel)?;
    ensure!(
        matches!(
            format,
            "png" | "jpg" | "txt" | "html" | "docx" | "pptx" | "pptx-image"
        ),
        "Unsupported"
    );
    ensure!(input.is_file(), "The file no longer exists.");
    ensure!(input.metadata()?.len() != 0, "This file is empty.");
    let stem = crate::stem(input);
    fs::create_dir_all(folder)?;
    let staging = tempfile::Builder::new()
        .prefix(".~export-")
        .tempdir_in(folder)?;
    let path = staging.path().join("result");
    match format {
        "png" | "jpg" => {
            let doc = open(input)?;
            if doc.len() > 1 {
                let digits = doc.len().to_string().len().max(3);
                for index in 0..doc.len() {
                    check(cancel)?;
                    let name = format!("{:0digits$}.{format}", index + 1);
                    let mut file = BufWriter::new(File::create_new(staging.path().join(name))?);
                    image(&doc, index, format, &mut file, cancel)?;
                    file.flush()?;
                }
                let album = format!("{stem} ({})", format.to_ascii_uppercase());
                let dest = publish(staging.path(), folder, &album, "", cancel)?;
                let _ = staging.keep();
                return Ok(dest);
            }
            let mut file = BufWriter::new(File::create_new(&path)?);
            image(&doc, 0, format, &mut file, cancel)?;
            file.flush()?;
        }
        "txt" | "html" => {
            let mut file = BufWriter::new(File::create_new(&path)?);
            if format == "html" {
                let doc = open(input)?;
                html::write(input, &doc, &mut file, cancel)?;
            } else {
                text::write(input, &mut file, cancel)?;
            }
            file.flush()?;
        }
        "docx" | "pptx" | "pptx-image" => {
            let doc = open(input)?;
            let mut file = File::create_new(&path)?;
            if format == "docx" {
                ooxml::word(input, &doc, &mut file, cancel)?;
            } else {
                ooxml::slides(input, &doc, &mut file, format == "pptx", cancel)?;
            }
            file.flush()?;
        }
        _ => unreachable!(),
    }
    let extension = crate::export_extension(format);
    publish(&path, folder, &stem, &format!(".{extension}"), cancel)
}

fn open(path: &Path) -> Result<Document> {
    let doc = Document::open(path)?;
    ensure!(doc.len() > 0, "The document has no printable pages.");
    Ok(doc)
}

// MoveFileW, unlike std::fs::rename, cannot replace an existing file. Using
// the same primitive for files and directories also covers concurrent exports.
pub(crate) fn publish(
    src: &Path,
    folder: &Path,
    stem: &str,
    suffix: &str,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    let source = wide(src);
    for n in 0..100_000 {
        check(cancel)?;
        let name = if n == 0 {
            format!("{stem}{suffix}")
        } else {
            format!("{stem} ({n}){suffix}")
        };
        let dest = folder.join(name);
        let target = wide(&dest);
        // SAFETY: Both buffers remain valid and NUL-terminated throughout this call.
        if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } != 0 {
            return Ok(dest);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists && !dest.try_exists()? {
            return Err(error.into());
        }
    }
    bail!("Too many files with the same name.")
}

// 192 dpi for standard paper. Bound the longest edge and pixel count before
// invoking the renderer, including for unusually tall pages.
fn width((w, h): (f64, f64)) -> Result<u32> {
    ensure!(
        w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0,
        "Invalid page size."
    );
    let scale = 2_f64
        .min(8192.0 / w.max(h))
        .min((20_000_000.0 / (w * h)).sqrt());
    let width = (w * scale).floor().max(1.0);
    ensure!(h * width / w <= 8193.0, "Invalid page size.");
    Ok(width as u32)
}

fn image(
    doc: &Document,
    index: u32,
    format: &str,
    sink: impl Write,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let pixels = doc.render(index, width(doc.size(index)?)?)?;
    check(cancel)?;
    let (w, h) = pixels.dimensions();
    let rgb = ExtendedColorType::Rgb8;
    if format == "png" {
        PngEncoder::new(sink).write_image(&pixels, w, h, rgb)?;
    } else {
        JpegEncoder::new_with_quality(sink, 93).write_image(&pixels, w, h, rgb)?;
    }
    check(cancel)
}

/// Find matching pages without retaining a second copy of the document text.
pub(crate) fn matching_pages(path: &Path, query: &str, stop: &AtomicBool) -> Result<Vec<u32>> {
    let doc = text::Pages::open(path)?;
    let normalize = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let query = normalize(query);
    let mut matches = Vec::new();
    let mut readable = false;
    for index in 0..doc.len() {
        check(stop)?;
        let page = doc.page(index, stop)?;
        readable |= !page.trim().is_empty();
        if normalize(&page).contains(&query) {
            matches.push(index as u32);
        }
    }
    ensure!(readable, "This PDF has no extractable text.");
    Ok(matches)
}
