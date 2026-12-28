//! The art layer is behind the Word/HTML text. Do not lift text over a
//! later cover, out of a clipping region or out of a hidden graphics state.
//! Bounds here are conservative; uncertainty selects the original rendering.
use super::{
    LIMIT, Line, Pdf, UNSUPPORTED,
    interpret::{Matrix, num},
};
use anyhow::{Context, Result, bail, ensure};
use lopdf::{Dictionary, Object, ObjectId};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Bounds {
    pub(super) left: f64,
    pub(super) right: f64,
    pub(super) bottom: f64,
    pub(super) top: f64,
}
impl Bounds {
    pub fn page(w: f64, h: f64) -> Self {
        Self {
            left: 0.,
            bottom: 0.,
            right: w,
            top: h,
        }
    }
    fn point(t: Matrix, x: f64, y: f64) -> Result<Self> {
        let m = t.shift(x, y);
        ensure!(m.4.is_finite() && m.5.is_finite(), UNSUPPORTED);
        Ok(Self {
            left: m.4,
            bottom: m.5,
            right: m.4,
            top: m.5,
        })
    }
    fn union(self, b: Self) -> Self {
        Self {
            left: self.left.min(b.left),
            right: self.right.max(b.right),
            bottom: self.bottom.min(b.bottom),
            top: self.top.max(b.top),
        }
    }
    pub fn rect(m: Matrix, x: f64, y: f64, w: f64, h: f64) -> Result<Self> {
        Ok(Self::point(m, x, y)?
            .union(Self::point(m, x + w, y)?)
            .union(Self::point(m, x, y + h)?)
            .union(Self::point(m, x + w, y + h)?))
    }
    pub fn clip(self, b: Self) -> Self {
        Self {
            left: self.left.max(b.left),
            right: self.right.min(b.right),
            bottom: self.bottom.max(b.bottom),
            top: self.top.min(b.top),
        }
    }
    pub fn contains(&self, x: f64, baseline: f64, width: f64, size: f64) -> bool {
        x >= self.left - 1.
            && x + width <= self.right + 1.
            && baseline >= self.bottom - 1.
            && baseline + 0.65 * size <= self.top + 1.
    }
    pub(super) fn grow(self, x: f64) -> Self {
        Self {
            left: self.left - x,
            right: self.right + x,
            bottom: self.bottom - x,
            top: self.top + x,
        }
    }
}
pub(super) struct Paint<'a> {
    doc: &'a Pdf,
    res: Option<&'a Dictionary>,
    height: f64,
    pub(super) path: Option<Bounds>,
    simple: bool,
    budget: usize,
}
impl<'a> Paint<'a> {
    pub fn new(doc: &'a Pdf, id: ObjectId, height: f64) -> Result<Self> {
        ensure!(!doc.catalog()?.has(b"OCProperties"), UNSUPPORTED);
        let dict = doc.get_dictionary(id)?;
        if let Ok(annots) = dict.get_deref(b"Annots", doc) {
            for a in annots.as_array()? {
                let a = doc.dereference(a)?.1.as_dict()?;
                ensure!(
                    a.get(b"Subtype")?.as_name()? == b"Link" && !a.has(b"AP"),
                    UNSUPPORTED
                );
            }
        }
        let res = super::interpret::inherited(doc, id, b"Resources").and_then(|r| r.as_dict().ok());
        Ok(Self {
            doc,
            res,
            height,
            path: None,
            simple: false,
            budget: 4_000_000,
        })
    }
    fn resource(&self, kind: &[u8], args: &[Object]) -> Result<&'a Object> {
        let key = args.first().context(UNSUPPORTED)?.as_name()?;
        Ok(self
            .res
            .context(UNSUPPORTED)?
            .get_deref(kind, self.doc)?
            .as_dict()?
            .get_deref(key, self.doc)?)
    }
    pub fn opaque(&self, args: &[Object]) -> Result<bool> {
        let gs = self.resource(b"ExtGState", args)?.as_dict()?;
        Ok(!gs.has(b"Font")
            && !gs.has(b"TR")
            && !gs.has(b"TR2")
            && (!gs.has(b"ca") || gs.get_deref(b"ca", self.doc)?.as_float()? == 1.)
            && (!gs.has(b"SMask") || gs.get_deref(b"SMask", self.doc)?.as_name()? == b"None")
            && (!gs.has(b"BM") || gs.get_deref(b"BM", self.doc)?.as_name()? == b"Normal"))
    }
    pub fn trace(&mut self, op: &str, a: &[Object], m: Matrix) -> Result<()> {
        if op == "re" {
            let b = Bounds::rect(m, num(a, 0)?, num(a, 1)?, num(a, 2)?, num(a, 3)?)?;
            self.simple = self.path.is_none() && m.1 == 0. && m.2 == 0.;
            self.path = Some(self.path.map_or(b, |p| p.union(b)));
        } else {
            self.simple = false;
            for i in (0..a.len()).step_by(2) {
                let b = Bounds::point(m, num(a, i)?, num(a, i + 1)?)?;
                self.path = Some(self.path.map_or(b, |p| p.union(b)));
            }
        }
        Ok(())
    }
    pub fn clip(&self) -> Result<Bounds> {
        ensure!(self.simple, UNSUPPORTED);
        self.path.context(UNSUPPORTED)
    }
    pub fn clear(&mut self) {
        self.path = None;
    }
    pub fn plain_image(&self, a: &[Object]) -> Result<bool> {
        let d = &self.resource(b"XObject", a)?.as_stream()?.dict;
        Ok(d.get(b"Subtype")?.as_name()? == b"Image"
            && !d.has(b"Mask")
            && !d.has(b"SMask")
            && !d.has(b"SMaskInData")
            && !d.has(b"ImageMask")
            && !d.has(b"Alternates"))
    }
    pub fn object(&self, a: &[Object], m: Matrix) -> Result<Bounds> {
        let d = &self.resource(b"XObject", a)?.as_stream()?.dict;
        ensure!(!d.has(b"OC"), UNSUPPORTED);
        match d.get(b"Subtype")?.as_name()? {
            b"Image" => Bounds::rect(m, 0., 0., 1., 1.),
            b"Form" => {
                let t = if d.has(b"Matrix") {
                    Matrix::from(d.get_deref(b"Matrix", self.doc)?.as_array()?)?.then(m)
                } else {
                    m
                };
                let r = d.get_deref(b"BBox", self.doc)?.as_array()?;
                let x = num(r, 0)?;
                let y = num(r, 1)?;
                Bounds::rect(t, x, y, num(r, 2)? - x, num(r, 3)? - y)
            }
            _ => bail!(UNSUPPORTED),
        }
    }
    pub fn painted(&mut self, lines: &[Line], clip: Bounds, padding: f64) -> Result<()> {
        if let Some(path) = self.path.take() {
            self.cover(lines, path.grow(padding).clip(clip))?;
        }
        Ok(())
    }
    pub fn cover(&mut self, lines: &[Line], bounds: Bounds) -> Result<()> {
        if bounds.left >= bounds.right || bounds.top <= bounds.bottom {
            return Ok(());
        }
        self.budget = self.budget.checked_sub(lines.len()).context(LIMIT)?;
        for line in lines {
            let base = self.height - line.y;
            if line.x + line.width > bounds.left
                && line.x < bounds.right
                && base + line.size * 0.74 > bounds.bottom
                && base - 0.08 * line.size < bounds.top
            {
                bail!(UNSUPPORTED);
            }
        }
        Ok(())
    }
}
