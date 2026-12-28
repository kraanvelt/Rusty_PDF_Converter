//! Stack independent pictures, tables and text above the remaining artwork.
//! Unsupported pages and the optional picture export retain one complete image.
mod table;
use super::metrics::Metrics;
use super::*;
use crate::export::layout::{Layout, Line};
use anyhow::{Context, ensure};
use quick_xml::escape::escape;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const PRESENTATION: &str = "ppt/presentation.xml";
const MASTER: &str = "ppt/slideMasters/slideMaster1.xml";
const LAYOUT: &str = "ppt/slideLayouts/slideLayout1.xml";
const THEME: &str = "ppt/theme/theme1.xml";
const GROUP: &str = r#"<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
<p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/>
<a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#;

// A valid theme and master keep PowerPoint from repairing a presentation
// containing only pictures and a single reusable blank layout.
fn theme() -> String {
    let fill = r#"<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>"#;
    let fills = fill.repeat(3);
    let effects = "<a:effectStyle><a:effectLst/></a:effectStyle>".repeat(3);
    let lines = [6350, 12700, 19050]
        .into_iter()
        .map(|width| format!(r#"<a:ln w="{width}">{fill}<a:prstDash val="solid"/></a:ln>"#))
        .collect::<String>();
    let fonts = r#"<a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/>"#;
    format!(
        r#"<a:theme xmlns:a="{DRAW}" name="Pages"><a:themeElements>
<a:clrScheme name="Pages">
<a:dk1><a:srgbClr val="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>
<a:dk2><a:srgbClr val="202830"/></a:dk2><a:lt2><a:srgbClr val="EEF2F4"/></a:lt2>
<a:accent1><a:srgbClr val="315A90"/></a:accent1><a:accent2><a:srgbClr val="AB4338"/></a:accent2>
<a:accent3><a:srgbClr val="2C7459"/></a:accent3><a:accent4><a:srgbClr val="A3511A"/></a:accent4>
<a:accent5><a:srgbClr val="74519B"/></a:accent5><a:accent6><a:srgbClr val="328390"/></a:accent6>
<a:hlink><a:srgbClr val="104EA4"/></a:hlink><a:folHlink><a:srgbClr val="625292"/></a:folHlink>
</a:clrScheme>
<a:fontScheme name="Pages"><a:majorFont>{fonts}</a:majorFont><a:minorFont>{fonts}</a:minorFont></a:fontScheme>
<a:fmtScheme name="Pages"><a:fillStyleLst>{fills}</a:fillStyleLst><a:lnStyleLst>{lines}</a:lnStyleLst>
<a:effectStyleLst>{effects}</a:effectStyleLst><a:bgFillStyleLst>{fills}</a:bgFillStyleLst></a:fmtScheme>
</a:themeElements></a:theme>"#
    )
}

fn master(pkg: &mut Package<'_>, ns: &str) -> Result<()> {
    pkg.xml(MASTER, &format!(r#"<p:sldMaster {ns}>
<p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill></p:bgPr></p:bg>
<p:spTree>{GROUP}</p:spTree></p:cSld>
<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2"
accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
<p:txStyles><p:titleStyle/><p:bodyStyle/><p:otherStyle/></p:txStyles></p:sldMaster>"#))?;
    pkg.rels(
        MASTER,
        &(rel(1, "slideLayout", "../slideLayouts/slideLayout1.xml")
            + &rel(2, "theme", "../theme/theme1.xml")),
    )?;
    pkg.xml(
        LAYOUT,
        &format!(
            r#"<p:sldLayout {ns} type="blank" preserve="1">
<p:cSld name="Blank"><p:spTree>{GROUP}</p:spTree></p:cSld>
<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
        ),
    )?;
    pkg.rels(
        LAYOUT,
        &rel(1, "slideMaster", "../slideMasters/slideMaster1.xml"),
    )?;
    pkg.xml(THEME, &theme())
}

pub(in crate::export) fn slides(
    input: &Path,
    doc: &Document,
    file: &mut File,
    editable: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let ns = format!(r#"xmlns:p="{POWER}" xmlns:a="{DRAW}" xmlns:r="{OFFICE}""#);
    let mut pkg = Package::new(file, PRESENTATION)?;
    let mut types = part(PRESENTATION, "presentationml.presentation.main")
        + &part(MASTER, "presentationml.slideMaster")
        + &part(LAYOUT, "presentationml.slideLayout")
        + &part(THEME, "theme");
    master(&mut pkg, &ns)?;
    let mut relationships = rel(1, "slideMaster", "slideMasters/slideMaster1.xml");
    let mut slide_ids = String::new();
    // Standard 13 1/3-inch long edge, at least 1 inch on the short edge.
    let (w, h) = fit(doc.size(0)?, 12_192_000, 12_192_000);
    let (w, h) = (w.max(914_400), h.max(914_400));
    let mut pages = if editable {
        Layout::editable_slides(input, doc, cancel, (w as f64 / EMU, h as f64 / EMU))?
    } else {
        Layout::pictures(doc, cancel)?
    };
    let frames: Vec<_> = pages.sizes.iter().map(|&size| fit(size, w, h)).collect();
    // The layout planner can share a drawing stream. Its first use may
    // already point at an earlier identical JPEG, so resolve that alias too.
    let mut media = HashMap::new();
    let mut images: Vec<Option<u32>> = Vec::with_capacity(frames.len());
    let mut metrics = None;
    pages.visit(input, cancel, |index, page| {
        let n = index + 1;
        let objects = pkg.objects("ppt", n, &page)?;
        let picture = if let Some(bytes) = page.background {
            let key = if doc.len() == 1 {
                1
            } else {
                *media.entry(Sha256::digest(&bytes)).or_insert(n)
            };
            if key == n {
                pkg.picture(&format!("ppt/media/page{n}.jpg"), &bytes)?;
            }
            Some(key)
        } else if let Some(owner) = page.shared {
            Some(
                images
                    .get((owner - 1) as usize)
                    .copied()
                    .flatten()
                    .context("Missing slide picture.")?,
            )
        } else {
            None
        };
        images.push(picture);
        let (cw, ch) = frames[index as usize];
        let frame = Frame {
            left: (w - cw) / 2,
            top: (h - ch) / 2,
            sx: cw as f64 / page.w,
            sy: ch as f64 / page.h,
        };
        let path = format!("ppt/slides/slide{n}.xml");
        let mut body = format!(r#"<p:sld {ns}><p:cSld><p:spTree>{GROUP}"#);
        let mut refs = rel(1, "slideLayout", "../slideLayouts/slideLayout1.xml");
        if let Some(picture) = picture {
            refs.push_str(&rel(2, "image", &format!("../media/page{picture}.jpg")));
            let geometry = picture_geometry(cw, ch, frame.left, frame.top);
            add_picture(&mut body, 2, &format!("Page {n}"), &geometry, "")?;
        }
        // The group and optional background reserve IDs 1 and 2. Even when
        // two placements share compressed bytes, they have distinct shapes.
        let mut id = 3;
        for object in objects {
            let region = object.region;
            check(cancel)?;
            let x = frame.left + (region.x * frame.sx).round() as u32;
            let y = frame.top + (region.y * frame.sy).round() as u32;
            let width = (region.w * frame.sx).round().max(1.) as u32;
            let height = (region.h * frame.sy).round().max(1.) as u32;
            let geometry = picture_geometry(width, height, x, y);
            refs.push_str(&rel(id, "image", &format!("../{}", object.target())));
            add_picture(
                &mut body,
                id,
                &format!("Picture {id}"),
                &geometry,
                &object.source_rect(),
            )?;
            id += 1;
        }
        for table in &page.tables {
            check(cancel)?;
            frame.table(
                &mut body,
                id,
                table,
                metrics.get_or_insert_with(Metrics::new),
                cancel,
            )?;
            id += 1;
        }
        for line in &page.lines {
            check(cancel)?;
            frame.text(
                &mut body,
                id,
                line,
                metrics.get_or_insert_with(Metrics::new),
            )?;
            check_size(&body)?;
            id += 1;
        }
        ensure!(picture.is_some() || id > 3, "Empty slide.");
        body.push_str(
            r#"</p:spTree></p:cSld>
<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        );
        pkg.xml(&path, &body)?;
        pkg.rels(&path, &refs)?;
        relationships.push_str(&rel(n + 1, "slide", &format!("slides/slide{n}.xml")));
        write!(
            slide_ids,
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            n + 255,
            n + 1
        )?;
        types.push_str(&part(&path, "presentationml.slide"));
        Ok(())
    })?;
    pkg.xml(
        PRESENTATION,
        &format!(
            r#"<p:presentation {ns}>
<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
<p:sldIdLst>{slide_ids}</p:sldIdLst><p:sldSz cx="{w}" cy="{h}" type="custom"/>
<p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#
        ),
    )?;
    pkg.rels(PRESENTATION, &relationships)?;
    pkg.finish(&types)
}

fn check_size(body: &str) -> Result<()> {
    ensure!(
        body.len() <= 32 << 20,
        "This PDF exceeds the processing limits."
    );
    Ok(())
}

fn add_picture(body: &mut String, id: u32, name: &str, geometry: &str, crop: &str) -> Result<()> {
    write!(
        body,
        r#"
<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="{name}"/>
<p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>
<p:blipFill><a:blip r:embed="rId{id}"/>{crop}<a:stretch><a:fillRect/></a:stretch></p:blipFill>
<p:spPr>{geometry}</p:spPr></p:pic>"#
    )?;
    check_size(body)
}

// English metric units per typographic point.
const EMU: f64 = 12_700.;
struct Frame {
    left: u32,
    top: u32,
    sx: f64,
    sy: f64,
}

struct Run<'a> {
    line: &'a Line,
    size: u32,
    spacing: i32,
    x: i64,
    y: i64,
}

impl Frame {
    fn font_size(&self, line: &Line) -> u32 {
        (100. * line.size * self.sy / EMU)
            .round()
            .clamp(100., 400000.) as u32
    }

    fn run<'a>(&self, line: &'a Line, metrics: &mut Metrics) -> Run<'a> {
        let size = self.font_size(line);
        let pt = size as f64 / 100.;
        let width = line.width * self.sx;
        let measured = metrics.measure(line);
        // PowerPoint's single-spaced first baseline differs slightly from
        // GDI on these Windows faces. Corrections are fractions of an em,
        // measured from rendered regular and bold slides at several sizes.
        let leading = match line.font.as_str() {
            "Arial" => 0.020,
            "Georgia" => 0.029,
            _ => 0.,
        };
        let ascent = measured.map_or(0.94, |m| m.0 + leading);
        // Native DrawingML spacing is in hundredths of a point. Restrict
        // tracking changes to modest corrections on simple text, so shaping
        // and combining marks are left to the script's layout engine.
        let mut spacing = 0;
        if let Some((_, advance)) = measured
            && line.text.is_ascii()
            && line.text.len() > 1
        {
            let delta = (width / EMU - advance * pt) / line.text.len() as f64;
            // Tiny adjustments can accumulate rounding errors across a
            // long line. Leave those runs at the face's natural spacing.
            let hundredths = (delta * 100.).round();
            if hundredths.abs() >= 0.3 * pt && delta.abs() < pt * 0.16 {
                spacing = hundredths.clamp(-4000., 4000.) as i32;
            }
        }
        let x = self.left as i64 + (line.x * self.sx).round() as i64;
        let y = self.top as i64 + (line.y * self.sy - ascent * pt * EMU).round() as i64;
        Run {
            line,
            size,
            spacing,
            x,
            y,
        }
    }

    fn text(&self, xml: &mut String, id: u32, line: &Line, metrics: &mut Metrics) -> Result<()> {
        let run = self.run(line, metrics);
        let (x, y) = (run.x, run.y);
        let pt = run.size as f64 / 100.;
        let cx = (line.width * self.sx + 0.25 * pt * EMU).round().max(1.) as u32;
        let cy = (pt * 1.18 * EMU).round() as u32;
        writeln!(
            xml,
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Text {id}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>
<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/><a:ln><a:noFill/></a:ln></p:spPr>
<p:txBody><a:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0" anchor="t"><a:noAutofit/></a:bodyPr><a:lstStyle/>"#
        )?;
        run.paragraph(xml)?;
        xml.push_str("</p:txBody></p:sp>");
        Ok(())
    }
}

impl Run<'_> {
    fn paragraph(&self, xml: &mut String) -> Result<()> {
        let line = self.line;
        let (size, spacing) = (self.size, self.spacing);
        let bold = u8::from(line.bold);
        let italic = u8::from(line.italic);
        let rgb = line.color & 0xffffff;
        let font = escape(&line.font);
        let text = escape(&line.text);
        write!(
            xml,
            r#"<a:p><a:pPr marL="0" marR="0" indent="0" algn="l"><a:lnSpc><a:spcPct val="100000"/></a:lnSpc><a:spcBef><a:spcPts val="0"/></a:spcBef><a:spcAft><a:spcPts val="0"/></a:spcAft><a:buNone/></a:pPr>
<a:r><a:rPr sz="{size}" b="{bold}" i="{italic}" kern="400000" spc="{spacing}"><a:solidFill><a:srgbClr val="{rgb:06X}"/></a:solidFill><a:latin typeface="{font}"/><a:ea typeface="{font}"/><a:cs typeface="{font}"/></a:rPr><a:t>{text}</a:t></a:r><a:endParaRPr sz="{size}"/></a:p>"#
        )?;
        Ok(())
    }
}
