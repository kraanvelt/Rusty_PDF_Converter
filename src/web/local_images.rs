//! Embed only explicitly referenced raster images beneath the document folder.
//! Browser input never contains a local image path.
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader};
use percent_encoding::percent_decode_str;
use std::{
    fs,
    io::{Cursor, Read},
    os::windows::{fs::MetadataExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, GetFileInformationByHandle,
};

const DISALLOWED: u32 = FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_SYSTEM;
pub(super) struct LocalImages {
    folder: PathBuf,
    bytes: usize,
    references: usize,
}

// A downloaded page cannot opt itself into reading neighbouring files.
// A missing zone marker is common for locally authored documents.
fn local_assets_allowed(src: &Path) -> bool {
    let mut zone = src.as_os_str().to_os_string();
    zone.push(":Zone.Identifier");
    let mut marker = Vec::new();
    let file = match fs::File::open(zone) {
        Ok(file) => file,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(123),
    };
    if file.take(4097).read_to_end(&mut marker).is_err() || marker.len() > 4096 {
        return false;
    }
    String::from_utf8_lossy(&marker)
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once('=')?;
            k.trim()
                .eq_ignore_ascii_case("ZoneId")
                .then(|| matches!(v.trim(), "0" | "1" | "2"))
        })
        .unwrap_or(false)
}

impl LocalImages {
    pub(super) fn new(src: &Path) -> anyhow::Result<Self> {
        let mut folder = crate::guard::local_path(src)?;
        let allow = local_assets_allowed(&folder);
        anyhow::ensure!(folder.pop(), "Invalid local file path.");
        Ok(Self {
            folder,
            bytes: 24 * 1024 * 1024,
            references: if allow { 256 } else { 0 },
        })
    }
    pub(super) fn load(&mut self, url: &str) -> Option<String> {
        if self.references == 0 || self.bytes == 0 || url.len() > 4096 {
            return None;
        }
        self.references -= 1;
        let name = url.split(['?', '#']).next()?;
        let decoded = percent_decode_str(name).decode_utf8().ok()?;
        if decoded.is_empty() || decoded.starts_with(['/', '\\']) || decoded.contains(':') {
            return None;
        }
        let mut path = self.folder.clone();
        let mut components = 0;
        for part in decoded.split(['/', '\\']) {
            if part == "." {
                continue;
            }
            components += 1;
            if components > 16 || part.is_empty() || part.starts_with('.') {
                return None;
            }
            path.push(part);
        }
        let (format, mime) = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jfif" => (ImageFormat::Jpeg, "image/jpeg"),
            "png" => (ImageFormat::Png, "image/png"),
            "gif" => (ImageFormat::Gif, "image/gif"),
            "bmp" => (ImageFormat::Bmp, "image/bmp"),
            "webp" => (ImageFormat::WebP, "image/webp"),
            _ => return None,
        };
        let path = crate::guard::local_path(&path).ok()?;
        let relative = path.strip_prefix(&self.folder).ok()?;
        let mut current = self.folder.clone();
        for part in relative.components() {
            current.push(part);
            if fs::symlink_metadata(&current).ok()?.file_attributes() & DISALLOWED != 0 {
                return None;
            }
        }
        let file = crate::guard::input(&path).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: this file handle stays open throughout the call and info is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
            || info.dwFileAttributes & DISALLOWED != 0
        {
            return None;
        }
        let size = file.metadata().ok()?.len() as usize;
        if size > 12 * 1024 * 1024 || size > self.bytes {
            return None;
        }
        self.bytes -= size;
        let mut bytes = Vec::with_capacity(size);
        file.take(size as u64 + 1).read_to_end(&mut bytes).ok()?;
        if size != bytes.len() || image::guess_format(&bytes).ok()? != format {
            return None;
        }
        let (w, h) = ImageReader::with_format(Cursor::new(&bytes), format)
            .into_dimensions()
            .ok()?;
        if w == 0 || h == 0 || w.max(h) > 16_384 || w as u64 * h as u64 > 25_000_000 {
            return None;
        }
        Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_regular_bounded_raster_images_inside_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("site");
        fs::create_dir_all(root.join("assets")).unwrap();
        let mut assets = LocalImages::new(&root.join("index.html")).unwrap();
        let png = root.join("assets/photo 1.png");
        image::RgbImage::new(2, 2).save(&png).unwrap();
        fs::copy(&png, dir.path().join("outside.png")).unwrap();
        fs::write(root.join("notes.png"), "notes").unwrap();
        assert!(
            assets
                .load("./assets/photo%201.png")
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        for name in [
            "../outside.png",
            "%2e%2e/outside.png",
            "file:///outside.png",
            "//host/file.png",
            "notes.png",
            "assets/photo 1.png:notes",
            "assets/photo 1.png/../notes.png",
        ] {
            assert!(assets.load(name).is_none(), "{name}");
        }
        let doc = root.join("index.html");
        fs::write(&doc, "<p>Local</p>").unwrap();
        assert!(local_assets_allowed(&doc));
        if fs::write(
            root.join("index.html:Zone.Identifier"),
            "[ZoneTransfer]\r\nZoneId=3\r\n",
        )
        .is_ok()
        {
            assert!(!local_assets_allowed(&doc));
            assert!(
                LocalImages::new(&doc)
                    .unwrap()
                    .load("assets/photo%201.png")
                    .is_none()
            );
        }
        assets.bytes = 1;
        assert!(assets.load("assets/photo%201.png").is_none());
    }
}
