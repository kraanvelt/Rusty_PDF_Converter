//! One native DrawingML table per grid. Cell runs use the same font metrics
//! and baseline as ordinary shapes, measured relative to the cell origin.
use super::{Frame, Metrics, check_size};
use crate::{check, export::layout::Table};
use anyhow::Result;
use std::{fmt::Write as _, sync::atomic::AtomicBool};

fn borders(border: Option<(u32, f64)>, scale: f64) -> Result<String> {
    let mut xml = String::new();
    for side in ["L", "R", "T", "B"] {
        if let Some((color, stroke)) = border {
            let w = (stroke * scale).round().clamp(1., 20_116_800.) as u32;
            let rgb = color & 0xffffff;
            write!(
                xml,
                r#"<a:ln{side} w="{w}"><a:solidFill><a:srgbClr val="{rgb:06X}"/></a:solidFill><a:prstDash val="solid"/></a:ln{side}>"#
            )?;
        } else {
            write!(xml, "<a:ln{side}><a:noFill/></a:ln{side}>")?;
        }
    }
    Ok(xml)
}

impl Frame {
    pub(super) fn table(
        &self,
        xml: &mut String,
        id: u32,
        table: &Table,
        metrics: &mut Metrics,
        cancel: &AtomicBool,
    ) -> Result<()> {
        // Round the edges once, so the sum of all columns and rows exactly
        // matches the frame extent even when the page was scaled to fit.
        let xs: Vec<_> = table
            .xs
            .iter()
            .map(|x| self.left as i64 + (x * self.sx).round() as i64)
            .collect();
        let ys: Vec<_> = table
            .ys
            .iter()
            .map(|y| self.top as i64 + (y * self.sy).round() as i64)
            .collect();
        let cols = xs.len() - 1;
        let (x, y) = (xs[0], ys[0]);
        let (cx, cy) = (xs[cols] - x, ys[ys.len() - 1] - y);
        let rules = borders(table.border, self.sy)?;
        write!(
            xml,
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Table {id}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>
<p:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></p:xfrm>
<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">
<a:tbl><a:tblPr><a:noFill/></a:tblPr><a:tblGrid>"#
        )?;
        for edges in xs.windows(2) {
            write!(xml, r#"<a:gridCol w="{}"/>"#, edges[1] - edges[0])?;
        }
        xml.push_str("</a:tblGrid>");
        for (edges, row) in ys.windows(2).zip(table.cells.chunks_exact(cols)) {
            check(cancel)?;
            write!(xml, r#"<a:tr h="{}">"#, edges[1] - edges[0])?;
            for (left, cell) in xs.iter().zip(row) {
                xml.push_str(r#"<a:tc><a:txBody><a:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0" anchor="t"><a:noAutofit/></a:bodyPr><a:lstStyle/>"#);
                let (l, t) = if let Some(line) = &cell.line {
                    let run = self.run(line, metrics);
                    run.paragraph(xml)?;
                    ((run.x - left).max(0), (run.y - edges[0]).max(0))
                } else {
                    // An empty cell's default theme font can force the row
                    // to grow. Inherit the lettering size of this row instead.
                    let size = row
                        .iter()
                        .find_map(|c| c.line.as_ref())
                        .map_or(100, |line| self.font_size(line));
                    write!(xml, r#"<a:p><a:endParaRPr sz="{size}"/></a:p>"#)?;
                    (0, 0)
                };
                write!(
                    xml,
                    r#"</a:txBody><a:tcPr marL="{l}" marR="0" marT="{t}" marB="0" anchor="t">{rules}"#
                )?;
                if let Some(color) = cell.fill {
                    write!(
                        xml,
                        r#"<a:solidFill><a:srgbClr val="{:06X}"/></a:solidFill>"#,
                        color & 0xffffff
                    )?;
                } else {
                    xml.push_str("<a:noFill/>");
                }
                xml.push_str("</a:tcPr></a:tc>");
                check_size(xml)?;
            }
            xml.push_str("</a:tr>");
        }
        xml.push_str("</a:tbl></a:graphicData></a:graphic></p:graphicFrame>");
        Ok(())
    }
}
