//! The content stream for a photograph is just one affine transformation
//! and one image. Stream each page to the job's private PDF immediately, so
//! converting a many-page scan doesn't require keeping previous pages alive.
use crate::Options;
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{BufWriter, Seek, Write},
    path::Path,
};

#[derive(Clone, Copy)]
pub struct Placement {
    sheet: (f64, f64),
    drawn: (f64, f64),
    orientation: u8,
}

impl Placement {
    pub fn new((x, y): (u32, u32), dpi: Option<(f64, f64)>, o: u8, opts: &Options) -> Self {
        let (mut dx, mut dy) = dpi
            .filter(|(x, y)| (30.0..=5000.0).contains(x) && (30.0..=5000.0).contains(y))
            .unwrap_or((96., 96.));
        let (mut w, mut h) = (f64::from(x), f64::from(y));
        if o >= 5 {
            std::mem::swap(&mut w, &mut h);
            std::mem::swap(&mut dx, &mut dy);
        }
        let m = opts.picture_margin_mm * 72. / 25.4;
        let (sheet, drawn) = if opts.picture_page == "image" {
            w *= 72. / dx;
            h *= 72. / dy;
            let k = (3. / w.min(h)).max(1.).min((14400. - 2. * m) / w.max(h));
            (
                ((w * k + 2. * m).max(3.), (h * k + 2. * m).max(3.)),
                (w * k, h * k),
            )
        } else {
            let (mut pw, mut ph) = crate::paper(&opts.page_size);
            let r = dx / dy;
            if (0.2..5.).contains(&r) {
                h *= r;
            }
            if w > h {
                std::mem::swap(&mut pw, &mut ph);
            }
            let k = ((pw - 2. * m) / w).min((ph - 2. * m) / h).min(72. / 96.);
            ((pw, ph), (w * k, h * k))
        };
        Self {
            sheet,
            drawn,
            orientation: o,
        }
    }
    pub fn at_150dpi(self, (x, y): (u32, u32)) -> (u32, u32) {
        let (mut w, mut h) = self.drawn;
        if self.orientation >= 5 {
            std::mem::swap(&mut w, &mut h);
        }
        let k = ((w / x as f64).max(h / y as f64)) * 150. / 72.;
        if k < 0.95 {
            (
                ((x as f64 * k).round() as u32).max(1),
                ((y as f64 * k).round() as u32).max(1),
            )
        } else {
            (x, y)
        }
    }
    // EXIF 2, 4, 5 and 7 are reflections. Applying all eight orientations
    // in the PDF preserves JPEG bytes even for a mirrored photo.
    fn content(self) -> String {
        let (w, h) = self.drawn;
        let (x, y) = ((self.sheet.0 - w) * 0.5, (self.sheet.1 - h) * 0.5);
        let (a, b, c, d, e, f) = match self.orientation {
            2 => (-w, 0., 0., h, x + w, y),
            3 => (-w, 0., 0., -h, x + w, y + h),
            4 => (w, 0., 0., -h, x, y + h),
            5 => (0., -h, -w, 0., x + w, y + h),
            6 => (0., -h, w, 0., x, y + h),
            7 => (0., h, w, 0., x, y),
            8 => (0., h, -w, 0., x + w, y),
            _ => (w, 0., 0., h, x, y),
        };
        format!("q {a:.7} {b:.7} {c:.7} {d:.7} {e:.7} {f:.7} cm /Photo Do Q\n")
    }
}

pub enum Encoding {
    Jpeg,
    Deflate,
    PngRows,
}

pub struct Writer {
    f: BufWriter<File>,
    offsets: Vec<u64>,
    pages: Vec<usize>,
}

impl Writer {
    pub fn new(out: &Path) -> Result<Self> {
        let mut f = BufWriter::with_capacity(64 * 1024, File::create_new(out)?);
        f.write_all(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")?;
        Ok(Self {
            f,
            offsets: vec![0, 0, 0],
            pages: Vec::new(),
        })
    }
    fn begin(&mut self, id: usize) -> Result<()> {
        let p = self.f.stream_position()?;
        ensure!(p < 10_000_000_000, "The resulting PDF is too large.");
        if id == self.offsets.len() {
            self.offsets.push(p);
        } else {
            self.offsets[id] = p;
        }
        writeln!(self.f, "{id} 0 obj")?;
        Ok(())
    }
    pub fn page(
        &mut self,
        layout: Placement,
        size: (u32, u32),
        channels: u8,
        format: Encoding,
        data: &[u8],
        icc: Option<&[u8]>,
    ) -> Result<()> {
        let mut cs = match channels {
            1 => "/DeviceGray",
            4 => "/DeviceCMYK",
            _ => "/DeviceRGB",
        }
        .to_owned();
        let decode = if channels == 4 {
            "/Decode [1 0 1 0 1 0 1 0]"
        } else {
            ""
        };
        if let Some(profile) = icc.filter(|v| v.len() >= 128 && v.get(36..40) == Some(b"acsp")) {
            let id = self.offsets.len();
            self.begin(id)?;
            writeln!(
                self.f,
                "<< /Length {} /N {channels} /Alternate {cs} >>\nstream",
                profile.len()
            )?;
            self.f.write_all(profile)?;
            writeln!(self.f, "\nendstream\nendobj")?;
            cs = format!("[/ICCBased {id} 0 R]");
        }
        let im = self.offsets.len();
        let filter = match format {
            Encoding::Jpeg => "DCTDecode".to_owned(),
            Encoding::Deflate => "FlateDecode".to_owned(),
            Encoding::PngRows => format!(
                "FlateDecode /DecodeParms << /Predictor 15 /Colors {channels} /Columns {} /BitsPerComponent 8 >>",
                size.0
            ),
        };
        self.begin(im)?;
        writeln!(
            self.f,
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {cs} /BitsPerComponent 8 {decode} /Filter /{filter} /Length {} >>\nstream",
            size.0,
            size.1,
            data.len()
        )?;
        self.f.write_all(data)?;
        writeln!(self.f, "\nendstream\nendobj")?;
        let content = layout.content();
        let id = self.offsets.len();
        self.begin(id)?;
        writeln!(
            self.f,
            "<< /Length {} >>\nstream\n{content}endstream\nendobj",
            content.len()
        )?;
        let page = self.offsets.len();
        self.begin(page)?;
        let (w, h) = layout.sheet;
        writeln!(
            self.f,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.7} {h:.7}] /Resources << /XObject << /Photo {im} 0 R >> >> /Contents {id} 0 R >>\nendobj"
        )?;
        self.pages.push(page);
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        self.begin(1)?;
        writeln!(self.f, "<< /Type /Catalog /Pages 2 0 R >>\nendobj")?;
        self.begin(2)?;
        write!(
            self.f,
            "<< /Type /Pages /Count {} /Kids [",
            self.pages.len()
        )?;
        for id in self.pages {
            write!(self.f, "{id} 0 R ")?;
        }
        writeln!(self.f, "] >>\nendobj")?;
        let p = self.f.stream_position()?;
        let n = self.offsets.len();
        writeln!(self.f, "xref\n0 {n}\n0000000000 65535 f ")?;
        for off in &self.offsets[1..] {
            writeln!(self.f, "{off:010} 00000 n ")?;
        }
        writeln!(
            self.f,
            "trailer\n<< /Size {n} /Root 1 0 R >>\nstartxref\n{p}\n%%EOF"
        )?;
        self.f.flush()?;
        Ok(())
    }
}
