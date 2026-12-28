//! Two narrow native interfaces: LibRaw's stable C API for cameras, and
//! Windows GDI when a vector-capable Office engine isn't available.
use super::*;
use std::{ffi::c_void, ptr::null_mut, slice};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};

const BAD_RAW: &str = "This camera RAW file is damaged or from an unsupported camera.";
type Raw = *mut c_void;
struct Camera(Raw, unsafe extern "C" fn(Raw));
impl Drop for Camera {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

#[repr(C)]
struct Bitmap {
    kind: i32,
    height: u16,
    width: u16,
    channels: u16,
    bits: u16,
    bytes: u32,
}

use libloading::os::windows::Library;
const MISSING: &str = "The camera RAW decoder is missing.";
const CHANGED: &str = "The camera RAW decoder failed its integrity check.";

fn checked_dll(path: &Path) -> Result<fs::File> {
    use sha2::{Digest, Sha256};
    use std::{io::Read, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let name = path.file_name().and_then(|s| s.to_str()).context(CHANGED)?;
    let trusted = include_str!("../../resources/images/TRUSTED_SHA256.txt")
        .lines()
        .filter_map(|l| l.split_once("  "))
        .find(|(_, n)| *n == name)
        .context(CHANGED)?
        .0;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(crate::guard::local_path(path)?)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 16 << 20,
        CHANGED
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(format!("{:x}", Sha256::digest(&bytes)) == trusted, CHANGED);
    Ok(file)
}

fn camera_libraries() -> Result<Vec<Library>> {
    use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
    let raw = crate::guard::local_path(&crate::resource("images/raw_r.dll"))?;
    ensure!(raw.is_file(), MISSING);
    // Preload only the pinned runtime files. Resolve any other imports in
    // Windows system directories, never in the working or document folder.
    let mut verified = Vec::new();
    for name in [
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "vcomp140.dll",
        "raw_r.dll",
    ] {
        let path = raw.with_file_name(name);
        if name == "raw_r.dll" || path.try_exists()? {
            verified.push((path.clone(), checked_dll(&path).context(CHANGED)?));
        }
    }
    // Keep the non-writable file handles until the loader has finished.
    verified
        .iter()
        .map(|(path, _)| unsafe {
            Library::load_with_flags(path, LOAD_LIBRARY_SEARCH_SYSTEM32).context(MISSING)
        })
        .collect()
}

pub(super) fn raw(data: &[u8]) -> Result<Frame> {
    // The worker keeps the OpenMP runtime loaded for its lifetime.
    static LIBRARIES: std::sync::OnceLock<Vec<Library>> = std::sync::OnceLock::new();
    if LIBRARIES.get().is_none() {
        let _ = LIBRARIES.set(camera_libraries()?);
    }
    let lib = LIBRARIES
        .get()
        .and_then(|libs| libs.last())
        .context(MISSING)?;
    unsafe {
        macro_rules! load {
            ($name:literal,$ty:ty) => {
                *lib.get::<$ty>(concat!("libraw_", $name, "\0").as_bytes())?
            };
        }
        let init = load!("init", unsafe extern "C" fn(u32) -> Raw);
        let close = load!("close", unsafe extern "C" fn(Raw));
        let open = load!(
            "open_buffer",
            unsafe extern "C" fn(Raw, *const u8, usize) -> i32
        );
        let unpack = load!("unpack", unsafe extern "C" fn(Raw) -> i32);
        let balance = load!("get_cam_mul", unsafe extern "C" fn(Raw, i32) -> f32);
        let set_balance = load!("set_user_mul", unsafe extern "C" fn(Raw, i32, f32));
        let process = load!("dcraw_process", unsafe extern "C" fn(Raw) -> i32);
        let make = load!(
            "dcraw_make_mem_image",
            unsafe extern "C" fn(Raw, *mut i32) -> Raw
        );
        let free = load!("dcraw_clear_mem", unsafe extern "C" fn(Raw));
        let p = init(0);
        ensure!(!p.is_null(), BAD_RAW);
        let _camera = Camera(p, close);
        ensure!(
            open(p, data.as_ptr(), data.len()) == 0 && unpack(p) == 0,
            BAD_RAW
        );
        let factors = [balance(p, 0), balance(p, 1), balance(p, 2), balance(p, 3)];
        if factors[0] > 1e-5 && factors[2] > 1e-5 {
            for (i, &scale) in factors.iter().enumerate() {
                set_balance(p, i as i32, scale);
            }
        }
        ensure!(process(p) == 0, BAD_RAW);
        let mut error = 0;
        let bitmap = make(p, &mut error);
        ensure!(!bitmap.is_null(), BAD_RAW);
        let _bitmap = Camera(bitmap, free);
        let header = &*bitmap.cast::<Bitmap>();
        let (w, h) = (header.width as u32, header.height as u32);
        ensure!(
            header.kind == 2 && header.bits == 8 && matches!(header.channels, 1 | 3),
            BAD_RAW
        );
        let n = pixels(w, h)? * header.channels as usize;
        ensure!(n == header.bytes as usize, BAD_RAW);
        let data = slice::from_raw_parts(bitmap.cast::<Bitmap>().add(1).cast::<u8>(), n).to_vec();
        let img = if header.channels == 3 {
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, data).context(BAD_RAW)?)
        } else {
            DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, data).context(BAD_RAW)?)
        };
        Ok(Frame {
            lossy: true,
            ..Frame::new(img)
        })
    }
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn SetWinMetaFileBits(
        len: u32,
        bytes: *const u8,
        context: HDC,
        bounds: *const c_void,
    ) -> HENHMETAFILE;
}
struct Canvas {
    dc: HDC,
    metafile: HENHMETAFILE,
    bitmap: HBITMAP,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            // Release the DC before deleting its selected bitmap.
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.metafile.is_null() {
                DeleteEnhMetaFile(self.metafile);
            }
        }
    }
}

pub(super) fn metafile(bytes: &[u8], wmf: bool) -> Result<Frame> {
    // A placeable WMF has an extra 22-byte Aldus header. GDI accepts
    // the underlying Windows metafile records.
    let b = if wmf && bytes.starts_with(&[0xd7, 0xcd, 0xc6, 0x9a]) {
        bytes.get(22..).context(INVALID)?
    } else {
        bytes
    };
    ensure!(b.len() >= 18, INVALID);
    unsafe {
        let mut canvas = Canvas {
            dc: CreateCompatibleDC(null_mut()),
            metafile: null_mut(),
            bitmap: null_mut(),
        };
        ensure!(!canvas.dc.is_null(), DAMAGED);
        canvas.metafile = if wmf {
            SetWinMetaFileBits(b.len() as u32, b.as_ptr(), canvas.dc, std::ptr::null())
        } else {
            SetEnhMetaFileBits(b.len() as u32, b.as_ptr())
        };
        ensure!(!canvas.metafile.is_null(), INVALID);
        let mut meta = ENHMETAHEADER::default();
        ensure!(
            GetEnhMetaFileHeader(
                canvas.metafile,
                size_of::<ENHMETAHEADER>() as u32,
                &mut meta
            ) > 0,
            INVALID
        );
        let frame = meta.rclFrame;
        let fw = (f64::from(frame.right) - f64::from(frame.left)) / 2540.;
        let fh = (f64::from(frame.bottom) - f64::from(frame.top)) / 2540.;
        ensure!(fw > 0. && fh > 0., INVALID);
        let dpi = (6000. / fw.max(fh)).min(300.);
        let w = (fw * dpi).round().max(1.) as i32;
        let h = (fh * dpi).round().max(1.) as i32;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = null_mut();
        canvas.bitmap = CreateDIBSection(canvas.dc, &bmi, DIB_RGB_COLORS, &mut buf, null_mut(), 0);
        ensure!(!canvas.bitmap.is_null() && !buf.is_null(), DAMAGED);
        ensure!(!SelectObject(canvas.dc, canvas.bitmap).is_null(), DAMAGED);
        let n = pixels(w as u32, h as u32)?;
        buf.cast::<u8>().write_bytes(255, n * 4);
        let bounds = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        ensure!(
            PlayEnhMetaFile(canvas.dc, canvas.metafile, &bounds) != 0,
            DAMAGED
        );
        GdiFlush();
        let mut rgb = Vec::with_capacity(3 * n);
        for p in slice::from_raw_parts(buf.cast::<u8>(), 4 * n).chunks_exact(4) {
            rgb.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        let image = image::RgbImage::from_raw(w as u32, h as u32, rgb).context(DAMAGED)?;
        Ok(Frame {
            dpi: Some((dpi, dpi)),
            ..Frame::new(image.into())
        })
    }
}

#[cfg(test)]
#[test]
fn emf_fallback_without_office() {
    use std::ptr::null;
    let bytes = unsafe {
        let dc = CreateEnhMetaFileW(null_mut(), null(), null(), null());
        assert!(!dc.is_null());
        let rect = RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 150,
        };
        let brush = CreateSolidBrush(200 | (30 << 8) | (40 << 16));
        assert_ne!(FillRect(dc, &rect, brush), 0);
        DeleteObject(brush);
        let metafile = CloseEnhMetaFile(dc);
        assert!(!metafile.is_null());
        let n = GetEnhMetaFileBits(metafile, 0, null_mut());
        let mut bytes = vec![0; n as usize];
        assert_eq!(GetEnhMetaFileBits(metafile, n, bytes.as_mut_ptr()), n);
        DeleteEnhMetaFile(metafile);
        bytes
    };
    let img = metafile(&bytes, false).unwrap().image.into_rgb8();
    assert!(img.width() > img.height());
    assert_eq!(img[(img.width() / 2, img.height() / 2)].0, [200, 30, 40]);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unrecognised_decoder_cannot_be_loaded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("raw_r.dll");
        fs::write(&path, b"Not a camera decoder")?;
        assert!(checked_dll(&path).is_err());
        Ok(())
    }
}
