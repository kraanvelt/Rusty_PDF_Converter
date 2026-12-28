//! Restricted interpreter for horizontal PDF text. Keep unrepresentable
//! pages intact instead of publishing partly reconstructed text.
use super::visibility::{Bounds, Paint};
use super::{LIMIT, Line, Pdf, UNSUPPORTED, fonts::Font};
use super::{Region, Table, objects::Objects};
use crate::{check, export::text::append_stream};
use anyhow::{Context, Result, bail, ensure};
use lopdf::{Object, ObjectId, content::Content};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

#[derive(Clone, Copy)]
pub(super) struct Matrix(
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
    pub(super) f64,
);
const ID: Matrix = Matrix(1., 0., 0., 1., 0., 0.);
pub(super) fn num(args: &[Object], i: usize) -> Result<f64> {
    let v = f64::from(args.get(i).context(UNSUPPORTED)?.as_float()?);
    ensure!(v.is_finite() && v.abs() <= 1e8, UNSUPPORTED);
    Ok(v)
}
impl Matrix {
    pub(super) fn from(a: &[Object]) -> Result<Self> {
        Ok(Self(
            num(a, 0)?,
            num(a, 1)?,
            num(a, 2)?,
            num(a, 3)?,
            num(a, 4)?,
            num(a, 5)?,
        ))
    }
    pub(super) fn then(self, t: Self) -> Self {
        let Self(a, b, c, d, e, f) = self;
        let Self(g, h, i, j, k, l) = t;
        Self(
            g * a + i * b,
            h * a + j * b,
            g * c + i * d,
            h * c + j * d,
            g * e + i * f + k,
            h * e + j * f + l,
        )
    }
    pub(super) fn shift(self, x: f64, y: f64) -> Self {
        Self(1., 0., 0., 1., x, y).then(self)
    }
}

#[derive(Clone)]
struct State {
    ctm: Matrix,
    font: Vec<u8>,
    size: f64,
    scroll: f64,
    space: f64,
    word: f64,
    rise: f64,
    stretch: f64,
    color: u32,
    stroke: Option<u32>,
    solid: bool,
    simple: bool,
    mode: i32,
    clip: Bounds,
    opaque: bool,
    pen: f64,
}
fn rgb(args: &[Object]) -> Result<u32> {
    let unit = |n| num(args, n).map(|v| v.clamp(0., 1.));
    let [r, g, b] = match args.len() {
        1 => [unit(0)?; 3],
        3 => [unit(0)?, unit(1)?, unit(2)?],
        4 => {
            let k = unit(3)?;
            [unit(0)?, unit(1)?, unit(2)?].map(|v| (1. - v) * (1. - k))
        }
        _ => bail!(UNSUPPORTED),
    };
    let part = |v: f64| (v * 255.).round() as u32;
    Ok((part(r) << 16) | (part(g) << 8) | part(b))
}

struct Canvas {
    lines: Vec<Line>,
    matrix: Matrix,
    line: Matrix,
    height: f64,
    width: f64,
    bytes: usize,
}
impl Canvas {
    fn show(&mut self, state: &State, font: &Font<'_>, obj: &Object) -> Result<()> {
        let elements = if let Object::Array(v) = obj {
            v.as_slice()
        } else {
            std::slice::from_ref(obj)
        };
        for span in elements {
            let Object::String(data, _) = span else {
                let adj = -f64::from(span.as_float()?) * state.size * state.stretch / 1000.;
                self.matrix = self.matrix.shift(adj, 0.);
                continue;
            };
            if data.is_empty() {
                continue;
            }
            let (mut text, delta) = font.decode(data, state.size, state.space, state.word)?;
            self.bytes += text.len();
            ensure!(self.bytes <= 2 << 20 && self.lines.len() < 8192, LIMIT);
            let m = self.matrix.shift(0., state.rise).then(state.ctm);
            let advance = state.stretch * delta;
            self.matrix = self.matrix.shift(advance, 0.);
            let size = m.3 * state.size;
            let x = m.4;
            let y = self.height - m.5;
            let width = m.0 * advance;
            ensure!(
                m.0 > 0.
                    && m.3 > 0.
                    && m.1.abs() < m.0 * 0.01
                    && m.2.abs() < m.3 * 0.01
                    && (1.0..=400.).contains(&size)
                    && (0.0..=self.width * 2.).contains(&width)
                    && (-1.0..=self.width).contains(&x)
                    && (0.0..=self.height + 1.).contains(&y)
                    && state.mode == 0,
                UNSUPPORTED
            );
            if !text.trim().is_empty() {
                ensure!(
                    state.opaque && state.clip.contains(x, m.5, width, size),
                    UNSUPPORTED
                );
            }
            if let Some(last) = self.lines.last_mut() {
                let gap = x - last.x - last.width;
                if (y - last.y).abs() < 0.1
                    && (last.size - size).abs() < 0.05
                    && last.font == font.face
                    && last.bold == font.bold
                    && last.italic == font.italic
                    && last.color == state.color
                    && (-0.25 * size..0.8 * size).contains(&gap)
                    && last.text.len() + text.len() < 8192
                {
                    if gap > size * 0.12
                        && !last.text.ends_with(char::is_whitespace)
                        && !text.starts_with(char::is_whitespace)
                    {
                        last.text.push(' ');
                    }
                    last.text.push_str(&text);
                    last.width = (x + width - last.x).max(last.width);
                    continue;
                }
            }
            if text.trim().is_empty() {
                continue;
            }
            if text.starts_with('\u{feff}') {
                text.remove(0);
            }
            self.lines.push(Line {
                x,
                y,
                size,
                width,
                text,
                font: font.face.to_owned(),
                bold: font.bold,
                italic: font.italic,
                color: state.color,
            });
        }
        Ok(())
    }
}
pub(super) fn inherited<'a>(doc: &'a Pdf, mut id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    for _ in 0..48 {
        let d = doc.get_dictionary(id).ok()?;
        if let Ok(value) = d.get_deref(key, doc) {
            return Some(value);
        }
        id = d.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

pub(super) struct Reading {
    pub lines: Vec<Line>,
    pub tables: Vec<Table>,
    pub regions: Vec<Region>,
    pub content: Option<Vec<u8>>,
    pub residual: bool,
}

pub(super) fn read(
    doc: &Pdf,
    id: ObjectId,
    w: f64,
    h: f64,
    office: bool,
    cancel: &AtomicBool,
) -> Result<Reading> {
    let bounds = inherited(doc, id, b"CropBox")
        .or_else(|| inherited(doc, id, b"MediaBox"))
        .context(UNSUPPORTED)?
        .as_array()?;
    let (left, bottom) = (num(bounds, 0)?, num(bounds, 1)?);
    let sx = w / (num(bounds, 2)? - left);
    let sy = h / (num(bounds, 3)? - bottom);
    let rotation = inherited(doc, id, b"Rotate")
        .map(Object::as_i64)
        .transpose()?
        .unwrap_or(0);
    ensure!(
        rotation % 360 == 0 && sx > 0. && sy > 0. && (sx / sy - 1.).abs() < 0.01,
        UNSUPPORTED
    );
    let ids = doc.get_page_contents(id);
    ensure!(ids.len() <= 4096, LIMIT);
    let mut bytes = Vec::new();
    for stream in ids {
        append_stream(doc.get_object(stream)?.as_stream()?, &mut bytes, 16 << 20)?;
        bytes.push(b'\n');
    }
    let mut content = Content::decode_strict(&bytes)?;
    ensure!(content.operations.len() <= 500_000, LIMIT);
    let dictionaries = doc.get_page_fonts(id)?;
    ensure!(dictionaries.len() <= 512, LIMIT);
    let mut fonts = BTreeMap::new();
    let mut canvas = Canvas {
        lines: Vec::new(),
        matrix: ID,
        line: ID,
        width: w,
        height: h,
        bytes: 0,
    };
    let mut stack = vec![];
    let mut s = State {
        ctm: Matrix(sx, 0., 0., sy, -left * sx, -bottom * sy),
        font: vec![],
        size: 0.,
        scroll: 0.,
        space: 0.,
        word: 0.,
        rise: 0.,
        stretch: 1.,
        color: 0,
        stroke: Some(0),
        solid: true,
        simple: true,
        mode: 0,
        clip: Bounds::page(w, h),
        opaque: true,
        pen: 1.,
    };
    let mut paint = Paint::new(doc, id, h)?;
    let annotations = doc.get_dictionary(id)?.has(b"Annots");
    let mut objects = Objects::new(office && !annotations, h);
    let mut paints = usize::from(annotations);
    let mut active = false;
    for (i, op) in content.operations.iter().enumerate() {
        if i % 512 == 0 {
            check(cancel)?;
        }
        let a = &op.operands;
        let tag = op.operator.as_str();
        match tag {
            "q" => {
                ensure!(stack.len() < 128, LIMIT);
                stack.push(s.clone());
            }
            "Q" => s = stack.pop().context(UNSUPPORTED)?,
            "cm" => s.ctm = Matrix::from(a)?.then(s.ctm),
            "rg" | "g" | "k" | "sc" | "scn" => s.color = rgb(a)?,
            "BI" | "ID" | "EI" => bail!(UNSUPPORTED),
            "gs" => {
                s.opaque &= paint.opaque(a)?;
                s.simple = false;
            }
            "CS" | "cs" => s.simple = false,
            "RG" | "G" | "K" => s.stroke = rgb(a).ok(),
            "SC" | "SCN" => s.stroke = None,
            "d" => {
                s.solid = a
                    .first()
                    .and_then(|v| v.as_array().ok())
                    .is_some_and(|v| v.is_empty())
            }
            "BDC" | "BMC" if a.first().and_then(|v| v.as_name().ok()) == Some(b"OC") => {
                bail!(UNSUPPORTED)
            }
            "w" => s.pen = num(a, 0)?.abs(),
            "re" | "m" | "l" | "c" | "v" | "y" => {
                paint.trace(tag, a, s.ctm)?;
                objects.trace(tag, a, s.ctm)?;
            }
            "h" => objects.trace(tag, a, s.ctm)?,
            "n" => {
                paint.clear();
                objects.clear();
            }
            "W" | "W*" => s.clip = s.clip.clip(paint.clip()?),
            "Do" => {
                paints += 1;
                let b = paint.object(a, s.ctm)?;
                if objects.enabled {
                    let simple = s.simple
                        && s.opaque
                        && s.ctm.1 == 0.
                        && s.ctm.2 == 0.
                        && paint.plain_image(a)?;
                    objects.image(b, s.clip, simple);
                }
                paint.cover(&canvas.lines, b.clip(s.clip))?;
            }
            "sh" => {
                paints += 1;
                objects.block(s.clip);
                paint.cover(&canvas.lines, s.clip)?;
            }
            "f" | "f*" | "F" | "S" | "s" | "B" | "B*" | "b" | "b*" => {
                paints += 1;
                let pad = if matches!(tag, "f" | "f*" | "F") {
                    0.
                } else {
                    s.pen * 0.5 * s.ctm.0.hypot(s.ctm.1).max(s.ctm.2.hypot(s.ctm.3))
                };
                if let Some(path) = paint.path
                    && objects.enabled
                {
                    let style = match tag {
                        "f" | "f*" | "F" if s.simple && s.opaque => Some((s.color, 0.)),
                        "S" if s.simple
                            && s.opaque
                            && s.solid
                            && pad > 0.
                            && pad <= 4.
                            && (s.ctm.0.abs() - s.ctm.3.abs()).abs() < 0.01 =>
                        {
                            s.stroke.map(|color| (color, pad * 2.))
                        }
                        _ => None,
                    };
                    objects.paint(i, path, s.clip, pad, style);
                }
                objects.clear();
                paint.painted(&canvas.lines, s.clip, pad)?;
            }
            "BT" => {
                ensure!(!active, UNSUPPORTED);
                active = true;
                canvas.matrix = ID;
                canvas.line = ID;
            }
            "ET" => active = false,
            "Tf" => {
                let key = a.first().context(UNSUPPORTED)?.as_name()?;
                ensure!(key.len() <= 256, LIMIT);
                s.font = key.to_vec();
                s.size = num(a, 1)?;
            }
            "Tr" => s.mode = num(a, 0)? as i32,
            "Tw" => s.word = num(a, 0)?,
            "Tc" => s.space = num(a, 0)?,
            "Ts" => s.rise = num(a, 0)?,
            "Tz" => s.stretch = num(a, 0)? / 100.,
            "TL" => s.scroll = num(a, 0)?,
            "Tm" => {
                canvas.line = Matrix::from(a)?;
                canvas.matrix = canvas.line;
            }
            "Td" | "TD" | "T*" => {
                let (dx, dy) = if tag == "T*" {
                    (0., -s.scroll)
                } else {
                    (num(a, 0)?, num(a, 1)?)
                };
                if tag == "TD" {
                    s.scroll = -dy;
                }
                canvas.line = canvas.line.shift(dx, dy);
                canvas.matrix = canvas.line;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                ensure!(active, UNSUPPORTED);
                if tag == "\"" {
                    s.word = num(a, 0)?;
                    s.space = num(a, 1)?;
                }
                if matches!(tag, "'" | "\"") {
                    canvas.line = canvas.line.shift(0., -s.scroll);
                    canvas.matrix = canvas.line;
                }
                if !fonts.contains_key(&s.font) {
                    let dictionary = dictionaries.get(&s.font).context(UNSUPPORTED)?;
                    fonts.insert(s.font.clone(), Font::new(doc, dictionary)?);
                }
                canvas.show(&s, &fonts[&s.font], a.last().context(UNSUPPORTED)?)?;
            }
            _ => {}
        }
    }
    ensure!(!active && stack.is_empty(), UNSUPPORTED);
    let has_text = !canvas.lines.is_empty();
    ensure!(
        paints > 0 || !canvas.lines.iter().any(|l| l.color == 0xffffff),
        UNSUPPORTED
    );
    let layers = objects.finish(&mut canvas.lines);
    // A single full-page scan stays on the original high-quality scan path.
    ensure!(
        has_text
            || layers.regions.len() > 1
            || layers
                .regions
                .first()
                .is_some_and(|r| r.w * r.h < w * h * 0.90),
        UNSUPPORTED
    );
    for &index in &layers.removed {
        // End the path without painting. Keep the original graphics state.
        content.operations[index].operator = "n".into();
    }
    let art = paints > layers.removed.len();
    let residual = paints > layers.removed.len() + layers.regions.len();
    let graphics = if art {
        content
            .operations
            .retain(|op| !matches!(op.operator.as_str(), "Tj" | "TJ" | "'" | "\""));
        Some(content.encode()?)
    } else {
        None
    };
    Ok(Reading {
        lines: canvas.lines,
        content: graphics,
        regions: layers.regions,
        tables: layers.tables,
        residual,
    })
}
