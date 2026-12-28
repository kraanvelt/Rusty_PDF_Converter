//! Worker-thread PDF rendering via Windows.Data.Pdf.

use anyhow::{Context, Result, ensure};
use fast_image_resize as fir;
use image::{DynamicImage, ImageDecoder, RgbImage, codecs::bmp::BmpDecoder};
use std::{
    io::{self, BufReader, Read, Seek, SeekFrom},
    marker::PhantomData,
    path::Path,
    rc::Rc,
};
use windows::{
    Data::Pdf::{PdfDocument, PdfPage, PdfPageRenderOptions},
    Graphics::Imaging::BitmapEncoder,
    Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream},
    UI::Color,
    Win32::System::WinRT::{
        CreateRandomAccessStreamOnFile, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
    },
    core::HSTRING,
};
use windows_sys::Win32::UI::Shell::{DEVICE_PRIMARY, GetScaleFactorForDevice};

fn valid_size(w: u32, h: u32) -> bool {
    (1..=16384).contains(&w)
        && (1..=16384).contains(&h)
        && u64::from(w) * u64::from(h) <= 32_000_000
}

// RoUninitialize must run on the same thread as RoInitialize. Keeping this
// guard !Send also prevents accidentally passing a live document to the UI.
struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn enter() -> Result<Self> {
        // SAFETY: called on the worker thread, paired on every successful
        // return (including S_FALSE) by the non-transferable guard below.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the guard owns exactly one initialization on this thread.
        unsafe { RoUninitialize() }
    }
}

pub struct Document {
    pdf: PdfDocument,
    pages: u32,
    // Fields drop in declaration order, after releasing the PDF itself.
    _apartment: Apartment,
}

impl Document {
    pub fn open(path: &Path) -> Result<Self> {
        let apartment =
            Apartment::enter().context("Could not initialize Windows PDF rendering.")?;
        let path = crate::guard::local_path(path)?;
        let _file = crate::guard::pdf_file(&path)?;
        ensure!(path.metadata()?.len() > 0, "This file is empty.");
        let name = HSTRING::from(path.as_path());
        // SAFETY: the path is a live, NUL-terminated wide string. Use a
        // read-only random-access file stream, not a full copy of the PDF.
        let file: IRandomAccessStream = unsafe { CreateRandomAccessStreamOnFile(&name, 0)? };
        let pdf = PdfDocument::LoadFromStreamAsync(&file)
            .and_then(|operation| operation.join())
            .map_err(|err| {
                if matches!(err.code().0 as u32, 0x80048040 | 0x8007052b | 0x80070056) {
                    // PDF password required / wrong password / invalid password.
                    anyhow::anyhow!("This PDF is password protected.")
                } else {
                    anyhow::Error::new(err).context("This PDF is damaged.")
                }
            })?;
        let pages = pdf.PageCount()?;
        ensure!(
            pages <= crate::guard::MAX_PAGES,
            "This PDF exceeds the processing limits."
        );
        ensure!(pages > 0, "The document has no printable pages.");
        Ok(Self {
            pdf,
            pages,
            _apartment: apartment,
        })
    }

    pub fn len(&self) -> u32 {
        self.pages
    }

    pub fn size(&self, index: u32) -> Result<(f64, f64)> {
        self.with_page(index, |_, size| Ok(size))
    }

    fn stream(
        &self,
        index: u32,
        width: u32,
        encoder: windows::core::GUID,
    ) -> Result<(BitmapStream, u32)> {
        self.with_page(index, |page, (w, h)| {
            let height = (f64::from(width) * h / w).round().max(1.) as u32;
            ensure!(
                valid_size(width, height),
                "Requested PDF page size is out of range."
            );

            let options = PdfPageRenderOptions::new()?;
            // Windows.Data.Pdf takes integer DIPs. Its display scale can
            // differ from the process DPI (e.g. 180% despite 96 dpi).
            // SAFETY: DEVICE_PRIMARY is a valid constant, no pointers involved.
            let scale = unsafe { GetScaleFactorForDevice(DEVICE_PRIMARY) }.max(100) as u32;
            let dips = |px: u32| ((px * 100 + scale / 2) / scale).max(1);
            options.SetDestinationWidth(dips(width))?;
            options.SetDestinationHeight(dips(height))?;
            options.SetIsIgnoringHighContrast(true)?;
            options.SetBackgroundColor(Color {
                A: 255,
                R: 255,
                G: 255,
                B: 255,
            })?;
            options.SetBitmapEncoderId(encoder)?;
            let stream = InMemoryRandomAccessStream::new()?;
            page.RenderWithOptionsToStreamAsync(&stream, &options)?
                .join()?;
            let source = BitmapStream {
                length: stream.Size()?,
                stream,
                offset: 0,
            };
            Ok((source, height))
        })
    }

    // Let Windows encode the page directly when the destination is a
    // proportional artwork layer. Avoid allocating a full RGB copy, scaling
    // it to correct a one-pixel DPI difference, then recompressing it.
    pub fn artwork(&self, index: u32, width: u32) -> Result<Vec<u8>> {
        let (mut stream, h) = self.stream(index, width, BitmapEncoder::JpegEncoderId()?)?;
        ensure!(
            stream.length <= 64 << 20,
            "This PDF exceeds the processing limits."
        );
        let mut data = Vec::with_capacity(stream.length as usize);
        stream.read_to_end(&mut data)?;
        let (dw, dh) =
            image::ImageReader::with_format(io::Cursor::new(&data), image::ImageFormat::Jpeg)
                .into_dimensions()?;
        ensure!(
            dw.abs_diff(width) <= 2 && dh.abs_diff(h) <= 2,
            "Unexpected PDF page dimensions."
        );
        Ok(data)
    }

    pub fn render(&self, index: u32, width: u32) -> Result<RgbImage> {
        let (source, height) = self.stream(index, width, BitmapEncoder::BmpEncoderId()?)?;
        let decoder = BmpDecoder::new(BufReader::with_capacity(512 * 1024, source))?;
        let (dw, dh) = decoder.dimensions();
        ensure!(valid_size(dw, dh), "Unexpected PDF page dimensions.");
        let pixels = DynamicImage::from_decoder(decoder)?.into_rgb8();
        if (dw, dh) == (width, height) {
            return Ok(pixels);
        }
        // Integral destination DIPs can round either edge by a pixel.
        // Preserve the whole page and return the exact requested size.
        let rgb = fir::PixelType::U8x3;
        let original = fir::images::Image::from_vec_u8(dw, dh, pixels.into_raw(), rgb)?;
        let mut output = fir::images::Image::new(width, height, rgb);
        fir::Resizer::new().resize(&original, &mut output, None)?;
        RgbImage::from_raw(width, height, output.into_vec()).context("Invalid bitmap dimensions.")
    }

    fn with_page<T>(
        &self,
        index: u32,
        read: impl FnOnce(&PdfPage, (f64, f64)) -> Result<T>,
    ) -> Result<T> {
        ensure!(index < self.pages, "PDF page index is out of range.");
        let page = self.pdf.GetPage(index)?;
        let result = (|| {
            let size = page.Size()?;
            let (w, h) = (f64::from(size.Width), f64::from(size.Height));
            ensure!(
                w.is_finite() && h.is_finite() && w > 0. && h > 0.,
                "Invalid PDF page dimensions."
            );
            read(&page, (w, h))
        })();
        let _ = page.Close();
        result
    }
}

// Read native BMP scanlines in chunks. No intermediate PNG compression,
// second full-size encoded buffer, scratch files or borrowed COM pointers.
struct BitmapStream {
    stream: InMemoryRandomAccessStream,
    length: u64,
    offset: u64,
}

impl Read for BitmapStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let request = self
            .length
            .saturating_sub(self.offset)
            .min(bytes.len() as u64)
            .min(1024 * 1024);
        if request == 0 {
            return Ok(0);
        }
        let reader = DataReader::CreateDataReader(&self.stream.GetInputStreamAt(self.offset)?)?;
        let n = reader.LoadAsync(request as u32)?.join()? as usize;
        reader.ReadBytes(&mut bytes[..n])?;
        self.offset += n as u64;
        Ok(n)
    }
}

impl Seek for BitmapStream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.offset = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.offset.checked_add_signed(n),
            SeekFrom::End(n) => self.length.checked_add_signed(n),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::fs::OpenOptionsExt};

    // A 2 x 1 inch page with a solid red left half, followed by a blank
    // portrait page. Generate the xref offsets to keep this fixture portable.
    fn sample() -> String {
        let drawing = "1 0 0 rg 0 0 72 72 re f";
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut xref = String::from("xref\n0 6\n0000000000 65535 f \n");
        for (i, object) in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] /Resources <<>> /Contents 4 0 R >>",
            &format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 144] /Resources <<>> >>",
        ].iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        format!(
            "{pdf}{xref}trailer\n<< /Root 1 0 R /Size 6 >>\nstartxref\n{}\n%%EOF\n",
            pdf.len()
        )
    }

    #[test]
    fn dimensions_pixels_limits_and_file_release() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("Näide 例.pdf");
        fs::write(&file, sample())?;
        let doc = Document::open(&file)?;
        assert_eq!(doc.len(), 2);
        assert_eq!(doc.size(0)?, (192., 96.));
        assert_eq!(doc.size(1)?, (96., 192.));
        assert_eq!(doc.render(0, 1001)?.dimensions(), (1001, 501));
        let image = doc.render(0, 400)?;
        assert_eq!(image.dimensions(), (400, 200));
        assert_eq!(image.get_pixel(100, 100).0, [255, 0, 0]);
        assert_eq!(image.get_pixel(300, 100).0, [255; 3]);
        assert_eq!(doc.render(1, 123)?.dimensions(), (123, 246));
        assert!(doc.size(2).is_err());
        assert!(doc.render(u32::MAX, 50).is_err());
        assert!(doc.render(0, 0).is_err());
        assert!(doc.render(0, 16385).is_err());
        assert!(doc.render(1, 4200).is_err());
        drop(doc);
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&file)?;
        Ok(())
    }

    #[test]
    fn rejects_corrupt_pdf() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("invalid.pdf");
        fs::write(&file, b"")?;
        assert_eq!(
            Document::open(&file).err().unwrap().to_string(),
            "This file is empty."
        );
        fs::write(&file, b"%PDF-1.4\nnot a document")?;
        assert_eq!(
            Document::open(&file).err().unwrap().to_string(),
            "This PDF is damaged."
        );
        Ok(())
    }
}
