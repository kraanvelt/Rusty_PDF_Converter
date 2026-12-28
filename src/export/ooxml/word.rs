//! Native floating tables and anchored pictures and text preserve the page
//! layout. The optional background holds artwork that is unsafe to separate.
use super::metrics::Metrics;
use super::*;
use crate::export::layout::{Layout, Line, Table};
use anyhow::ensure;
use quick_xml::escape::escape;
use std::collections::HashSet;

const WPS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
const MAX_BODY: usize = 64 << 20;
const LIMIT: &str = "This PDF exceeds the processing limits.";

struct Sheet {
    w: u32,
    h: u32,
    scale: f64,
}

impl Sheet {
    fn new(w: f64, h: f64) -> Result<Self> {
        ensure!(w.is_finite() && h.is_finite() && w > 0. && h > 0., LIMIT);
        // Word stores page sizes in twips, up to 22 inches per side.
        let scale = (1584.0 / w.max(h)).min(1.);
        let twips = |value: f64| (value * scale * 20.).round().clamp(144., 31680.) as u32;
        Ok(Self {
            w: twips(w),
            h: twips(h),
            scale,
        })
    }

    fn frame(&self, x: f64, y: f64, w: f64, h: f64) -> Result<Anchor> {
        ensure!(
            [x, y, w, h].iter().all(|v| v.is_finite()) && w > 0. && h > 0.,
            LIMIT
        );
        let emu = |v: f64| (v * self.scale * 12700.).round();
        Ok(Anchor {
            x: emu(x) as i32,
            y: emu(y) as i32,
            w: emu(w).max(1.) as u32,
            h: emu(h).max(1.) as u32,
        })
    }

    fn section(&self) -> String {
        let (w, h) = (self.w, self.h);
        let orientation = if w > h { "landscape" } else { "portrait" };
        format!(
            r#"<w:sectPr><w:type w:val="nextPage"/><w:pgSz w:w="{w}" w:h="{h}" w:orient="{orientation}"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0" w:header="0" w:footer="0" w:gutter="0"/></w:sectPr>"#
        )
    }
}

struct Anchor {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

impl Anchor {
    fn begin(&self, xml: &mut String, id: u32, behind: bool, kind: &str) -> Result<()> {
        let Self { x, y, w, h } = self;
        let layer = if behind { 0 } else { 251658240 + id };
        let back = u8::from(behind);
        write!(
            xml,
            r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="{layer}" behindDoc="{back}" locked="0" layoutInCell="1" allowOverlap="1">
<wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{x}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{y}</wp:posOffset></wp:positionV>
<wp:extent cx="{w}" cy="{h}"/><wp:wrapNone/><wp:docPr id="{id}" name="{kind} {id}"/><a:graphic>"#
        )?;
        Ok(())
    }
}
const END: &str = "</a:graphic></wp:anchor></w:drawing></w:r>";

fn artwork(xml: &mut String, sheet: &Sheet, id: u32, n: u32, media: u32) -> Result<()> {
    // One twip = 635 English Metric Units.
    let (w, h) = (sheet.w * 635, sheet.h * 635);
    picture(xml, Anchor { x: 0, y: 0, w, h }, id, media, Some(n), "")
}

fn picture(
    xml: &mut String,
    frame: Anchor,
    id: u32,
    media: u32,
    page: Option<u32>,
    crop: &str,
) -> Result<()> {
    let (kind, label, number) = match page {
        Some(n) => ("Artwork", "Page", n),
        None => ("Picture", "Picture", id),
    };
    frame.begin(xml, id, page.is_some(), kind)?;
    let geometry = picture_geometry(frame.w, frame.h, 0, 0);
    write!(
        xml,
        r#"<a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
<pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="{label} {number}"/><pic:cNvPicPr/></pic:nvPicPr>
<pic:blipFill><a:blip r:embed="rId{media}"/>{crop}<a:stretch><a:fillRect/></a:stretch></pic:blipFill>
<pic:spPr>{geometry}</pic:spPr></pic:pic></a:graphicData>{END}"#
    )?;
    Ok(())
}

fn legal(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}')
}

// Use one set of font and baseline corrections for text boxes and cells.
struct Run {
    half: u32,
    percent: u32,
    top: f64,
}

impl Run {
    fn new(line: &Line, scale: f64, metrics: &mut Metrics) -> Result<Self> {
        ensure!(
            [line.x, line.y, line.width, line.size]
                .iter()
                .all(|v| v.is_finite()),
            LIMIT
        );
        let half = (line.size * scale * 2.).round().clamp(2., 3276.) as u32;
        let size = half as f64 / 2.;

        let (ascent, percent) = metrics.adjust(line, scale, size).unwrap_or((0.94, 100));
        Ok(Self {
            half,
            percent,
            top: line.y * scale - size * ascent,
        })
    }
    fn write(&self, xml: &mut String, line: &Line) -> Result<()> {
        let Self { half, percent, .. } = self;
        let name = line
            .font
            .chars()
            .filter(|&c| legal(c))
            .take(31)
            .collect::<String>();
        let family = escape(if name.is_empty() { "Arial" } else { &name });
        let bold = if line.bold { "<w:b/><w:bCs/>" } else { "" };
        let italic = if line.italic { "<w:i/><w:iCs/>" } else { "" };
        let rgb = line.color & 0xffffff;
        let content = line
            .text
            .chars()
            .map(|c| if legal(c) { c } else { ' ' })
            .collect::<String>();
        let text = escape(&content);
        write!(
            xml,
            r#"<w:r><w:rPr><w:rFonts w:ascii="{family}" w:hAnsi="{family}" w:eastAsia="{family}" w:cs="{family}"/>{bold}{italic}<w:color w:val="{rgb:06X}"/><w:w w:val="{percent}"/><w:sz w:val="{half}"/><w:szCs w:val="{half}"/></w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#
        )?;
        Ok(())
    }
}

fn textbox(
    xml: &mut String,
    sheet: &Sheet,
    id: u32,
    line: &Line,
    metrics: &mut Metrics,
) -> Result<()> {
    let scale = sheet.scale;
    let run = Run::new(line, scale, metrics)?;
    let size = f64::from(run.half) / 2.;
    let x = line.x * scale;
    let y = run.top;
    let cx = (line.width * scale * 1.15 + size)
        .max(size)
        .min((sheet.w as f64 / 20. - x).max(1.));
    let cy = size * 1.42;
    let emu = |v: f64| (v * 12700.).round() as u32;
    let frame = Anchor {
        x: (x * 12700.).round() as i32,
        y: (y * 12700.).round() as i32,
        w: emu(cx),
        h: emu(cy),
    };
    frame.begin(xml, id, false, "Text")?;
    let geometry = picture_geometry(frame.w, frame.h, 0, 0);
    write!(
        xml,
        r#"<a:graphicData uri="{WPS}"><wps:wsp><wps:cNvSpPr txBox="1"/><wps:spPr>{geometry}<a:noFill/><a:ln><a:noFill/></a:ln></wps:spPr>
<wps:txbx><w:txbxContent><w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
"#
    )?;
    run.write(xml, line)?;
    write!(
        xml,
        r#"
</w:p></w:txbxContent></wps:txbx><wps:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0" anchor="t"><a:noAutofit/></wps:bodyPr></wps:wsp></a:graphicData>{END}"#
    )?;
    Ok(())
}

// Round coordinates before subtracting. Rounding each column width or row
// height separately would move the last border on long, tightly spaced grids.
fn edges(values: &[f64], scale: f64) -> Result<Vec<i32>> {
    ensure!(values.iter().all(|value| value.is_finite()), LIMIT);
    let points: Vec<_> = values
        .iter()
        .map(|v| (v * scale * 20.).round() as i32)
        .collect();
    ensure!(
        points.len() >= 2
            && points.iter().all(|v| (-31680..=31680).contains(v))
            && points.windows(2).all(|w| w[1] > w[0]),
        LIMIT
    );
    Ok(points)
}

fn table(
    xml: &mut String,
    sheet: &Sheet,
    grid: &Table,
    metrics: &mut Metrics,
    cancel: &AtomicBool,
) -> Result<()> {
    let xs = edges(&grid.xs, sheet.scale)?;
    let ys = edges(&grid.ys, sheet.scale)?;
    let cols = xs.len() - 1;
    ensure!(grid.cells.len() == cols * (ys.len() - 1), LIMIT);
    // Word places the outer edge of a floating table's border at its
    // anchor. PDF strokes are centred on the grid line instead.
    let inset = grid
        .border
        .map_or(0, |(_, stroke)| (stroke * sheet.scale * 10.).round() as i32);
    let (x, y, width) = (xs[0] + inset, (ys[0] - inset).max(0), xs[cols] - xs[0]);
    write!(
        xml,
        r#"<w:tbl><w:tblPr><w:tblpPr w:leftFromText="0" w:rightFromText="0" w:topFromText="0" w:bottomFromText="0" w:vertAnchor="page" w:horzAnchor="page" w:tblpX="{x}" w:tblpY="{y}"/>
<w:tblOverlap w:val="overlap"/><w:tblW w:w="{width}" w:type="dxa"/><w:tblBorders>"#
    )?;
    let border = if let Some((rgb, stroke)) = grid.border {
        // Word's single-line borders use eighths of a point.
        let size = (stroke * sheet.scale * 8.).round().clamp(2., 96.) as u32;
        format!(
            r#"w:val="single" w:sz="{size}" w:color="{:06X}""#,
            rgb & 0xffffff
        )
    } else {
        r#"w:val="nil""#.to_owned()
    };
    for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
        write!(xml, "<w:{side} {border}/>")?;
    }
    xml.push_str(r#"</w:tblBorders><w:tblLayout w:type="fixed"/><w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="0" w:type="dxa"/></w:tblCellMar></w:tblPr><w:tblGrid>"#);
    for pair in xs.windows(2) {
        write!(xml, r#"<w:gridCol w:w="{}"/>"#, pair[1] - pair[0])?;
    }
    xml.push_str("</w:tblGrid>");
    for (row, vertical) in grid.cells.chunks_exact(cols).zip(ys.windows(2)) {
        check(cancel)?;
        let height = vertical[1] - vertical[0];
        write!(
            xml,
            r#"<w:tr><w:trPr><w:cantSplit/><w:trHeight w:val="{height}" w:hRule="exact"/></w:trPr>"#
        )?;
        for (cell, horizontal) in row.iter().zip(xs.windows(2)) {
            let width = horizontal[1] - horizontal[0];
            write!(xml, r#"<w:tc><w:tcPr><w:tcW w:w="{width}" w:type="dxa"/>"#)?;
            if let Some(fill) = cell.fill {
                write!(
                    xml,
                    r#"<w:shd w:val="clear" w:fill="{:06X}"/>"#,
                    fill & 0xffffff
                )?;
            }
            if let Some(line) = &cell.line {
                let run = Run::new(line, sheet.scale, metrics)?;
                let padding = |point: f64, start: i32, span: i32| {
                    (point * 20. - f64::from(start))
                        .round()
                        .clamp(0., f64::from(span - 1)) as i32
                };
                // Indent the paragraph. A left cell margin shifts the entire floating table in Word.
                let left = padding(line.x * sheet.scale, horizontal[0] + inset, width);
                let top = padding(run.top, vertical[0] + inset, height);
                let half = run.half;
                write!(
                    xml,
                    r#"<w:noWrap/><w:tcMar><w:top w:w="{top}" w:type="dxa"/><w:left w:w="0" w:type="dxa"/></w:tcMar><w:vAlign w:val="top"/></w:tcPr>
<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/><w:ind w:left="{left}"/><w:rPr><w:sz w:val="{half}"/><w:szCs w:val="{half}"/></w:rPr></w:pPr>"#
                )?;
                run.write(xml, line)?;
                xml.push_str("</w:p>");
            } else {
                xml.push_str("</w:tcPr><w:p/>");
            }
            xml.push_str("</w:tc>");
            ensure!(xml.len() <= MAX_BODY, LIMIT);
        }
        xml.push_str("</w:tr>");
    }
    xml.push_str("</w:tbl>");
    Ok(())
}

pub(in crate::export) fn word(
    input: &Path,
    doc: &Document,
    file: &mut File,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let mut layout = Layout::word(input, doc, cancel)?;
    let mut pkg = Package::new(file, "word/document.xml")?;
    let mut relationships = String::new();
    let mut registered = HashSet::new();
    let mut body = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="{OFFICE}" xmlns:a="{DRAW}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="{WPS}"><w:body>"#
    );
    let mut id = 0;
    let mut metrics = Metrics::new();
    layout.visit(input, cancel, |i, page| {
        let n = i + 1;
        let sheet = Sheet::new(page.w, page.h)?;
        for (index, grid) in page.tables.iter().enumerate() {
            // A paragraph prevents Word merging consecutive tables.
            if index > 0 {
                body.push_str(r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="20" w:lineRule="exact"/></w:pPr></w:p>"#);
            }
            table(&mut body, &sheet, grid, &mut metrics, cancel)?;
        }
        // A single small paragraph anchors each PDF page. The final
        // section belongs to the body to avoid an extra blank page.
        let section = sheet.section();
        let end = if n < doc.len() { section.as_str() } else { "" };
        write!(
            body,
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="20" w:lineRule="exact"/>{end}</w:pPr>"#
        )?;
        let objects = pkg.objects("word", n, &page)?;
        let has_image = page.background.is_some();
        if let Some(bytes) = page.background {
            let name = format!("media/page{n}.jpg");
            relationships.push_str(&rel(n, "image", &name));
            pkg.picture(&format!("word/{name}"), &bytes)?;
        }
        if has_image || page.shared.is_some() {
            id += 1;
            artwork(&mut body, &sheet, id, n, page.shared.unwrap_or(n))?;
        }
        for object in objects {
            let (region,number)=(object.region,object.number);
            check(cancel)?;
            let media = doc.len().checked_add(number).ok_or_else(|| anyhow::anyhow!(LIMIT))?;
            if registered.insert(number) {
                relationships.push_str(&rel(media, "image", &object.target()));
            }
            id += 1;
            let frame = sheet.frame(region.x, region.y, region.w, region.h)?;
            picture(&mut body, frame, id, media, None,&object.source_rect())?;
            ensure!(body.len() <= MAX_BODY, LIMIT);
        }
        for line in &page.lines {
            check(cancel)?;
            id += 1;
            textbox(&mut body, &sheet, id, line, &mut metrics)?;
            ensure!(body.len() <= MAX_BODY, LIMIT);
        }
        body.push_str("</w:p>");
        if n == doc.len() {
            body.push_str(&section);
        }
        Ok(())
    })?;
    body.push_str("</w:body></w:document>");
    if !relationships.is_empty() {
        pkg.rels("word/document.xml", &relationships)?;
    }
    pkg.xml("word/document.xml", &body)?;
    pkg.finish(&part("word/document.xml", "wordprocessingml.document.main"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_page_sizes_fit_word_without_enlarging_small_pages() -> Result<()> {
        let small = Sheet::new(288., 216.)?;
        assert_eq!((small.w, small.h), (5760, 4320));
        assert!(small.section().contains(r#"w:orient="landscape""#));
        let poster = Sheet::new(1800., 3600.)?;
        assert_eq!((poster.w, poster.h), (15840, 31680));
        assert_eq!(Sheet::new(612., 792.)?.scale, 1.);
        assert!(Sheet::new(0., 792.).is_err());
        assert!(Sheet::new(f64::INFINITY, 792.).is_err());
        Ok(())
    }

    #[test]
    fn native_table_preserves_position_styling_empty_cells_and_content() -> Result<()> {
        use crate::export::layout::Cell;

        let sheet = Sheet::new(612., 792.)?;
        let cell = |x, y, text: &str, fill| Cell {
            line: (!text.is_empty()).then(|| Line {
                x,
                y,
                text: text.to_owned(),
                font: "Arial".to_owned(),
                color: 0x224477,
                bold: true,
                italic: false,
                size: 12.,
                width: 36.,
            }),
            fill,
        };
        let mut grid = Table {
            xs: vec![40., 211., 327.],
            ys: vec![341., 377., 415.],
            cells: vec![
                cell(50., 363., "A & B", Some(0xDDEEFF)),
                cell(221., 363., "Time", Some(0xDDEEFF)),
                cell(50., 399., "", None),
                cell(221., 399., "07:00", None),
            ],
            border: Some((0x334455, 0.75)),
        };
        let mut metrics = Metrics::new();
        let mut xml = String::new();
        let cancel = AtomicBool::new(false);
        table(&mut xml, &sheet, &grid, &mut metrics, &cancel)?;
        let document = format!(r#"<w:body xmlns:w="urn:word">{xml}</w:body>"#);
        let parsed = roxmltree::Document::parse(&document)?;
        assert_eq!(
            parsed
                .root_element()
                .first_element_child()
                .unwrap()
                .tag_name()
                .name(),
            "tbl"
        );
        assert_eq!(xml.matches("<w:tr>").count(), 2);
        assert_eq!(xml.matches("<w:tc>").count(), 4);
        assert_eq!(xml.matches("<w:tcPr>").count(), 4);
        assert_eq!(xml.matches("<w:p/>").count(), 1);
        assert!(xml.contains(r#"w:tblpX="808" w:tblpY="6812""#));
        assert!(xml.contains(r#"<w:tblLayout w:type="fixed"/>"#));
        assert!(xml.contains(r#"<w:gridCol w:w="3420"/><w:gridCol w:w="2320"/>"#));
        assert!(xml.contains(r#"<w:trHeight w:val="760" w:hRule="exact"/>"#));
        assert_eq!(xml.matches(r#"w:sz="6" w:color="334455""#).count(), 6);
        assert_eq!(xml.matches(r#"w:fill="DDEEFF""#).count(), 2);
        assert_eq!(xml.matches(r#"<w:ind w:left="192"/>"#).count(), 3);
        assert_eq!(xml.matches("A &amp; B").count(), 1);
        assert_eq!(xml.matches("07:00").count(), 1);
        assert!(!xml.contains("txbxContent"));
        grid.border = None;
        xml.clear();
        table(&mut xml, &sheet, &grid, &mut metrics, &cancel)?;
        assert_eq!(xml.matches(r#"w:val="nil""#).count(), 6);
        assert!(
            table(
                &mut xml,
                &sheet,
                &grid,
                &mut metrics,
                &AtomicBool::new(true)
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn table_edges_round_once_after_page_scaling() -> Result<()> {
        let sheet = Sheet::new(1584., 3168.)?;
        let xs = edges(&[9.98, 26.64, 43.30, 59.96], sheet.scale)?;
        assert_eq!(xs, [100, 266, 433, 600]);
        assert!(edges(&[0., f64::NAN], 1.).is_err());
        assert!(edges(&[20., 20.], 1.).is_err());
        Ok(())
    }

    #[test]
    fn reused_picture_has_independent_scaled_foreground_anchors() -> Result<()> {
        let sheet = Sheet::new(1584., 3168.)?;
        let mut xml = String::new();
        picture(&mut xml, sheet.frame(36., 72., 144., 288.)?, 1, 8, None, "")?;
        picture(&mut xml, sheet.frame(432., 72., 72., 144.)?, 2, 8, None, "")?;
        assert_eq!(xml.matches(r#"r:embed="rId8""#).count(), 2);
        assert_eq!(xml.matches(r#"behindDoc="0""#).count(), 2);
        assert!(xml.contains(r#"<wp:docPr id="1" name="Picture 1"/>"#));
        assert!(xml.contains(r#"<wp:docPr id="2" name="Picture 2"/>"#));
        assert!(xml.contains("<wp:posOffset>228600</wp:posOffset>"));
        assert!(xml.contains(r#"<wp:extent cx="914400" cy="1828800"/>"#));
        assert!(xml.contains(r#"<wp:extent cx="457200" cy="914400"/>"#));
        assert!(sheet.frame(0., 20., 0., 10.).is_err());
        Ok(())
    }

    #[test]
    fn artwork_and_editable_text_are_distinct_page_anchored_layers() -> Result<()> {
        let sheet = Sheet::new(612., 792.)?;
        let mut xml = String::new();
        let line = Line {
            x: 36.,
            y: 108.,
            size: 16.,
            width: 120.,
            color: 0x224477,
            font: "Arial".to_owned(),
            bold: true,
            italic: true,
            text: "A < B & C".to_owned(),
        };
        artwork(&mut xml, &sheet, 1, 1, 1)?;
        textbox(&mut xml, &sheet, 2, &line, &mut Metrics::new())?;
        assert_eq!(xml.matches("<wp:anchor ").count(), 2);
        assert_eq!(xml.matches("relativeFrom=\"page\"").count(), 4);
        assert!(xml.contains(r#"behindDoc="1""#) && xml.contains(r#"behindDoc="0""#));
        assert!(xml.contains("<wp:posOffset>457200</wp:posOffset>"));
        assert!(xml.contains(r#"r:embed="rId1""#));
        assert!(xml.contains("<w:txbxContent>"));
        assert_eq!(xml.matches("A &lt; B &amp; C").count(), 1);
        assert!(xml.contains("<w:b/>") && xml.contains("<w:i/>"));
        assert!(xml.contains(r#"<w:color w:val="224477"/>"#));
        assert!(xml.contains(r#"<w:sz w:val="32"/>"#));
        Ok(())
    }
}
