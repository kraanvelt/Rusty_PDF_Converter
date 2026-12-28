//! Recover only complete rule grids or repeated row bands with consistent text.
//! Never infer a table from text alignment alone.
use super::Line;
use std::collections::HashSet;

pub(in crate::export) struct Table {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub cells: Vec<Cell>,
    pub border: Option<(u32, f64)>,
}
pub(in crate::export) struct Cell {
    pub line: Option<Line>,
    pub fill: Option<u32>,
}
#[derive(Clone, Copy)]
pub(super) struct Mark {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub color: u32,
    pub stroke: f64,
    pub op: usize,
}
const EPS: f64 = 0.55;
const MAX_COLS: usize = 32;
const MAX_ROWS: usize = 256;
const MAX_GRIDS: usize = 64;

impl Mark {
    // Some PDF producers use narrow filled strips instead of stroked rules.
    fn normalize(mut self) -> Self {
        if self.stroke == 0. {
            if self.w >= 6. && self.h > 0. && self.h <= 2. {
                self.stroke = self.h;
                self.y += self.h / 2.;
                self.h = 0.;
            } else if self.h >= 6. && self.w > 0. && self.w <= 2. {
                self.stroke = self.w;
                self.x += self.w / 2.;
                self.w = 0.;
            }
        }
        self
    }
}

struct Grid {
    xs: Vec<f64>,
    ys: Vec<f64>,
    rules: Vec<usize>,
    tolerance: f64,
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPS
}
fn axis(mut vs: Vec<f64>) -> Vec<f64> {
    vs.sort_by(f64::total_cmp);
    vs.dedup_by(|a, b| near(*a, *b));
    vs
}
fn edge(vs: &[f64], v: f64, tolerance: f64) -> Option<usize> {
    let i = vs.partition_point(|p| *p < v - tolerance);
    vs.get(i)
        .filter(|&&p| (p - v).abs() <= tolerance)
        .map(|_| i)
}
fn valid(xs: &[f64], ys: &[f64]) -> bool {
    (3..=MAX_COLS + 1).contains(&xs.len())
        && (3..=MAX_ROWS + 1).contains(&ys.len())
        && xs
            .windows(2)
            .chain(ys.windows(2))
            .all(|ab| ab[1] - ab[0] >= 6.)
}

// Validate each whole rule, including lines made of adjacent cell edges.
fn covered(
    axis: &[f64],
    span: &[f64],
    mut segments: Vec<(f64, f64, f64)>,
    tolerance: f64,
    precision: f64,
) -> bool {
    // Filled strips can butt against either side of a perpendicular strip,
    // or cross it completely. Bridge only at actual grid intersections.
    let snap = |v| {
        if tolerance > precision {
            edge(span, v, tolerance).map_or(v, |i| span[i])
        } else {
            v
        }
    };
    let mut ends = vec![span[0]; axis.len()];
    segments.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (v, a, b) in segments {
        let Some(i) = edge(axis, v, precision) else {
            return false;
        };
        let (a, b) = (snap(a), snap(b));
        if a < span[0] - precision || a > ends[i] + precision {
            return false;
        }
        ends[i] = ends[i].max(b);
    }
    ends.iter()
        .all(|&e| (e - span[span.len() - 1]).abs() <= precision)
}

fn rules(marks: &[Mark], original: &[Mark], grids: &mut Vec<Grid>) {
    let mut seen: Vec<bool> = marks.iter().map(|m| m.stroke == 0.).collect();
    for start in 0..marks.len() {
        if seen[start] || grids.len() >= MAX_GRIDS {
            continue;
        }
        let mut ids = vec![start];
        seen[start] = true;
        let mut i = 0;
        while i < ids.len() {
            // Use visible extents for connectivity, then the normalized
            // centre lines for the editable table geometry.
            let a = original[ids[i]];
            i += 1;
            for (j, b) in original.iter().enumerate() {
                if !seen[j]
                    && a.x <= b.x + b.w + EPS
                    && b.x <= a.x + a.w + EPS
                    && a.y <= b.y + b.h + EPS
                    && b.y <= a.y + a.h + EPS
                {
                    seen[j] = true;
                    ids.push(j);
                }
            }
        }
        let first = marks[start];
        let strips = original[start].stroke == 0.;
        // A frame and two crossing rules can describe an entire 2x2 grid.
        if ids.len() < 3
            || ids.iter().any(|&id| {
                (original[id].stroke == 0.) != strips
                    || marks[id].color != first.color
                    || (marks[id].stroke - first.stroke).abs() > (first.stroke * 0.05).min(0.05)
            })
        {
            continue;
        }
        let mut vertical = vec![];
        let mut horizontal = vec![];
        for &id in &ids {
            let m = marks[id];
            if m.h > 0. {
                vertical.push((m.x, m.y, m.y + m.h));
                if m.w > 0. {
                    vertical.push((m.x + m.w, m.y, m.y + m.h))
                }
            }
            if m.w > 0. {
                horizontal.push((m.y, m.x, m.x + m.w));
                if m.h > 0. {
                    horizontal.push((m.y + m.h, m.x, m.x + m.w))
                }
            }
        }
        let xs = axis(vertical.iter().map(|s| s.0).collect());
        let ys = axis(horizontal.iter().map(|s| s.0).collect());
        // Allow small PDF coordinate rounding, but do not merge parallel thin
        // strips into a single border or bridge a visible gap mid-cell.
        let (tolerance, precision) = if strips {
            let rounding = (first.stroke * 0.25).min(0.03);
            (first.stroke / 2. + rounding, rounding)
        } else {
            (EPS, EPS)
        };
        if valid(&xs, &ys)
            && covered(&xs, &ys, vertical, tolerance, precision)
            && covered(&ys, &xs, horizontal, tolerance, precision)
        {
            grids.push(Grid {
                xs,
                ys,
                rules: ids,
                tolerance,
            });
        }
    }
}

fn band_columns(lines: &[Line], left: f64, right: f64, ys: &[f64]) -> Option<Vec<f64>> {
    let mut rows = vec![Vec::new(); ys.len() - 1];
    for l in lines {
        if l.x >= left && l.x < right && l.y > ys[0] && l.y < ys[ys.len() - 1] {
            let r = ys.partition_point(|&y| y < l.y) - 1;
            rows[r].push(l);
            if rows[r].len() > MAX_COLS {
                return None;
            }
        }
    }
    let count = rows[0].len();
    if count < 2 {
        return None;
    }
    for row in &mut rows {
        if row.len() != count || row.iter().any(|l| (l.y - row[0].y).abs() > 2.) {
            return None;
        }
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    let mut xs = vec![left];
    let mut end = left;
    let padding = rows[0][0].x - left;
    for c in 0..count {
        let a = rows[0][c];
        if ![0., 0.5, 1.].iter().any(|&f| {
            rows.iter().all(|r| {
                let b = r[c];
                ((a.x + f * a.width) - (b.x + f * b.width)).abs() <= 2.5
            })
        }) {
            return None;
        }
        if c > 0 {
            let start = rows.iter().map(|r| r[c].x).fold(right, f64::min);
            if start - end < 4. {
                return None;
            }
            xs.push((start - padding).clamp(end + 1., start - 1.));
        }
        end = rows
            .iter()
            .map(|r| r[c].x + r[c].width)
            .fold(left, f64::max);
    }
    xs.push(right);
    valid(&xs, ys).then_some(xs)
}

fn bands(lines: &[Line], marks: &[Mark], grids: &mut Vec<Grid>) {
    let mut fills: Vec<_> = marks
        .iter()
        .filter(|m| m.stroke == 0. && m.w >= 30. && m.h >= 6.)
        .collect();
    fills.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut used = vec![false; fills.len()];
    let mut attempts = 0;
    for (i, a) in fills.iter().enumerate() {
        if used[i] || grids.len() >= MAX_GRIDS || attempts >= MAX_GRIDS {
            continue;
        }
        let mut ys = vec![a.y, a.y + a.h];
        let mut alternate = false;
        let mut h = a.h;
        for (j, b) in fills.iter().enumerate().skip(i + 1) {
            if used[j] || !near(a.x, b.x) || !near(a.w, b.w) {
                continue;
            }
            let end = ys[ys.len() - 1];
            if near(end + h, b.y) && near(h, b.h) {
                ys.push(b.y);
                alternate = true;
            } else if !near(end, b.y) {
                break;
            }
            ys.push(b.y + b.h);
            used[j] = true;
            h = b.h;
        }
        if ys.len() < 3 || ys.len() > MAX_ROWS + 1 {
            continue;
        }
        attempts += 1;
        if alternate {
            ys.push(ys[ys.len() - 1] + h);
            if let Some(xs) = band_columns(lines, a.x, a.x + a.w, &ys) {
                grids.push(Grid {
                    xs,
                    ys,
                    rules: vec![],
                    tolerance: EPS,
                });
                continue;
            }
            ys.pop();
        }
        if let Some(xs) = band_columns(lines, a.x, a.x + a.w, &ys) {
            grids.push(Grid {
                xs,
                ys,
                rules: vec![],
                tolerance: EPS,
            });
        }
    }
}

fn recover(
    g: Grid,
    lines: &mut Vec<Line>,
    marks: &[Mark],
    blocked: &[[f64; 4]],
    owned: &mut HashSet<usize>,
) -> Option<Table> {
    let Grid {
        xs,
        ys,
        rules,
        tolerance,
    } = g;
    let cols = xs.len() - 1;
    let rows = ys.len() - 1;
    // Changing z-order around an image or unrelated artwork could reveal
    // covered content or hide material that was visible in the source.
    if blocked.iter().any(|&[left, top, right, bottom]| {
        left < xs[cols] && right > xs[0] && top < ys[rows] && bottom > ys[0]
    }) {
        return None;
    }
    let border = rules.first().map(|&i| (marks[i].color, marks[i].stroke));
    let mut cells: Vec<_> = (0..rows * cols)
        .map(|_| Cell {
            line: None,
            fill: None,
        })
        .collect();
    let mut used = vec![false; marks.len()];
    for i in rules {
        used[i] = true
    }
    let mut paint_budget = cells.len() * 4;
    let mut last_backdrop = None::<usize>;
    let margin = border.map_or(EPS, |(_, width)| EPS.max(width / 2.));
    for (i, m) in marks.iter().enumerate() {
        if used[i]
            || m.x + m.w <= xs[0] + EPS
            || m.x >= xs[cols] - EPS
            || m.y + m.h <= ys[0] + EPS
            || m.y >= ys[rows] - EPS
        {
            continue;
        }
        if m.stroke != 0. {
            return None;
        }
        // Keep a surrounding solid background on the artwork layer. It must
        // extend beyond all four edges and precede every table paint operation.
        if m.x < xs[0] - margin
            && m.y < ys[0] - margin
            && m.x + m.w > xs[cols] + margin
            && m.y + m.h > ys[rows] + margin
        {
            last_backdrop = Some(last_backdrop.map_or(m.op, |op| op.max(m.op)));
            continue;
        }
        let x = edge(&xs, m.x, tolerance)?;
        let y = edge(&ys, m.y, tolerance)?;
        let right = edge(&xs, m.x + m.w, tolerance)?;
        let bottom = edge(&ys, m.y + m.h, tolerance)?;
        if right <= x || bottom <= y {
            return None;
        }
        paint_budget = paint_budget.checked_sub((right - x) * (bottom - y))?;
        for r in y..bottom {
            for c in x..right {
                cells[r * cols + c].fill = Some(m.color)
            }
        }
        used[i] = true;
    }
    // A PDF paint operation may own multiple paths. Suppress only complete ops.
    let ops: HashSet<_> = marks
        .iter()
        .zip(&used)
        .filter(|(_, u)| **u)
        .map(|(m, _)| m.op)
        .collect();
    if ops.is_empty()
        || last_backdrop.is_some_and(|last| ops.iter().any(|&op| op <= last))
        || !owned.is_disjoint(&ops)
        || marks
            .iter()
            .zip(used)
            .any(|(m, u)| !u && ops.contains(&m.op))
    {
        return None;
    }
    // Stage indices only. A late rejection leaves all lines in place, and
    // successful recovery moves each line into one cell without cloning text.
    let mut occupied = vec![false; cells.len()];
    let mut slots = vec![None; lines.len()];
    let mut n = 0;
    for (i, l) in lines.iter().enumerate() {
        if l.x + l.width <= xs[0]
            || l.x >= xs[cols]
            || l.y <= ys[0]
            || l.y - l.size * 0.75 >= ys[rows]
        {
            continue;
        }
        let c = xs.partition_point(|&x| x <= l.x + EPS).checked_sub(1)?;
        let r = ys.partition_point(|&y| y < l.y).checked_sub(1)?;
        if c >= cols
            || r >= rows
            || l.x + l.width > xs[c + 1] + EPS
            || l.y - l.size * 0.75 < ys[r] - EPS
            || ys[r + 1] - l.y < 0.22 * l.size
            || ys[r + 1] - ys[r] < 1.18 * l.size
            || occupied[r * cols + c]
        {
            return None;
        }
        occupied[r * cols + c] = true;
        slots[i] = Some(r * cols + c);
        n += 1;
    }
    if n < 4
        || n * 2 < cells.len()
        || occupied.chunks(cols).any(|row| !row.contains(&true))
        || (0..cols).any(|c| !occupied[c..].iter().step_by(cols).any(|&v| v))
    {
        return None;
    }
    let mut remaining = Vec::with_capacity(lines.len() - n);
    for (slot, line) in slots.into_iter().zip(lines.drain(..)) {
        if let Some(cell) = slot {
            cells[cell].line = Some(line);
        } else {
            remaining.push(line);
        }
    }
    *lines = remaining;
    owned.extend(ops);
    Some(Table {
        xs,
        ys,
        cells,
        border,
    })
}

pub(super) fn detect(
    lines: &mut Vec<Line>,
    marks: &[Mark],
    blocked: &[[f64; 4]],
) -> (Vec<Table>, HashSet<usize>) {
    let mut owned = HashSet::new();
    let mut tables = vec![];
    // Cap both the connected-component search and total candidate checks.
    if !(2..=2048).contains(&marks.len())
        || !(4..=8192).contains(&lines.len())
        || blocked.len() > 8192
    {
        return (tables, owned);
    }
    let original = marks;
    let marks: Vec<_> = original.iter().copied().map(Mark::normalize).collect();
    let mut grids = vec![];
    rules(&marks, original, &mut grids);
    bands(lines, &marks, &mut grids);
    for g in grids {
        if let Some(t) = recover(g, lines, &marks, blocked, &mut owned) {
            tables.push(t)
        }
    }
    (tables, owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(x: f64, y: f64, width: f64) -> Line {
        Line {
            x,
            y,
            width,
            size: 10.,
            font: "Arial".into(),
            bold: false,
            italic: false,
            color: 0,
            text: format!("{x},{y}"),
        }
    }
    fn rect(op: usize, x: f64, y: f64, w: f64, h: f64) -> Mark {
        Mark {
            op,
            x,
            y,
            w,
            h,
            stroke: 0.,
            color: 0x517292,
        }
    }
    fn data(rows: usize) -> Vec<Line> {
        (0..rows)
            .flat_map(|r| {
                let y = 14. + 20. * r as f64;
                let width = 12. + 5. * r as f64;
                [line(8., y, 46.), line(152. - width, y, width)]
            })
            .collect()
    }
    fn frame() -> [Mark; 3] {
        [
            rect(0, 0., 0., 160., 40.),
            rect(1, 100., 0., 0., 40.),
            rect(1, 0., 20., 160., 0.),
        ]
        .map(|m| Mark { stroke: 0.75, ..m })
    }

    fn strips(width: f64) -> Vec<Mark> {
        let half = width / 2.;
        let mut marks = vec![];
        for x in [0., 100., 160.] {
            // Vertical strips extend to the outer edge of both horizontal rules.
            marks.push(rect(10 + marks.len(), x - half, -half, width, 40. + width));
        }
        for y in [0., 20., 40.] {
            // Horizontal rules stop at the physical edges of vertical rules.
            marks.push(rect(10 + marks.len(), half, y - half, 100. - width, width));
            marks.push(rect(
                10 + marks.len(),
                100. + half,
                y - half,
                60. - width,
                width,
            ));
        }
        marks
    }

    #[test]
    fn filled_strips_meet_at_intersections_and_preserve_their_centres() {
        for width in [0.12, 0.5, 1., 1.5, 2.] {
            let mut marks = strips(width);
            let mut header = rect(3, width / 2., width / 2., 160. - width, 20. - width);
            header.color = 0xf0eef0;
            marks.insert(0, header);
            let mut lines = data(2);
            let (tables, ops) = detect(&mut lines, &marks, &[]);
            assert_eq!(tables.len(), 1, "strip width {width}");
            assert!(lines.is_empty());
            assert_eq!(ops.len(), marks.len());
            let t = &tables[0];
            assert_eq!(t.border, Some((0x517292, width)));
            assert_eq!(t.xs, [0., 100., 160.]);
            assert_eq!(t.ys, [0., 20., 40.]);
            assert_eq!(t.cells[1].fill, Some(header.color));
            assert_eq!(t.cells[2].fill, None);
        }
    }

    #[test]
    fn merged_cells_mixed_styles_and_mid_cell_gaps_preserve_the_drawing() {
        let mut merged = strips(1.5);
        merged.remove(5);
        let mut recoloured = strips(0.5);
        recoloured[2].color = 0x22aa77;
        let mut thicker = strips(0.2);
        thicker[2].w = 0.24;
        let mut gap = strips(2.);
        gap[5].w = 48.;
        gap.push(rect(30, 50., 19., 49., 2.));
        let mut double = strips(0.12);
        double.push(Mark {
            op: 30,
            x: double[1].x + 0.4,
            ..double[1]
        });
        for marks in [merged, recoloured, thicker, gap, double] {
            let mut lines = data(2);
            let (tables, ops) = detect(&mut lines, &marks, &[]);
            assert!(tables.is_empty() && ops.is_empty());
            assert_eq!(lines.len(), 4);
        }
    }

    #[test]
    fn only_earlier_surrounding_fills_can_remain_in_the_background() {
        let backdrop = rect(1, -20., -15., 200., 90.);
        for grid in [
            strips(0.5),
            vec![rect(3, 0., 0., 160., 20.), rect(4, 0., 20., 160., 20.)],
        ] {
            for (background, accepted) in [
                (backdrop, true),
                (Mark { op: 42, ..backdrop }, false),
                (Mark { x: 0., ..backdrop }, false),
                (Mark { h: 44., ..backdrop }, false),
                (
                    Mark {
                        op: grid[0].op,
                        ..backdrop
                    },
                    false,
                ),
            ] {
                let mut marks = grid.clone();
                marks.push(background);
                marks.sort_by_key(|m| m.op);
                let mut lines = data(2);
                let (tables, ops) = detect(&mut lines, &marks, &[]);
                assert_eq!(tables.len(), usize::from(accepted));
                assert!(!ops.contains(&background.op));
                assert_eq!(ops.len(), if accepted { grid.len() } else { 0 });
                assert_eq!(lines.len(), if accepted { 0 } else { 4 });
            }
        }
    }

    #[test]
    fn framed_grid_and_header_move_exactly_once() {
        let mut lines = data(2);
        lines.push(line(8., 60., 65.));
        let mut marks = frame().to_vec();
        marks.push(rect(2, 0., 0., 160., 20.));
        let (tables, ops) = detect(&mut lines, &marks, &[]);
        assert_eq!(ops, HashSet::from([0, 1, 2]));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].y, 60.);
        let t = &tables[0];
        assert_eq!(t.border, Some((0x517292, 0.75)));
        assert_eq!(t.xs, [0., 100., 160.]);
        assert_eq!(t.ys, [0., 20., 40.]);
        assert_eq!(t.cells[1].fill, Some(0x517292));
        assert_eq!(t.cells[2].fill, None);
        assert_eq!(t.cells[3].line.as_ref().unwrap().text, "135,34");
    }

    #[test]
    fn alternating_rows_recover_right_aligned_column_and_last_plain_row() {
        let mut lines = data(4);
        lines.reverse();
        let marks = [rect(0, 0., 0., 160., 20.), rect(1, 0., 40., 160., 20.)];
        let (tables, ops) = detect(&mut lines, &marks, &[]);
        assert!(lines.is_empty());
        assert_eq!(ops.len(), 2);
        let t = &tables[0];
        assert_eq!(t.border, None);
        assert_eq!(t.ys, [0., 20., 40., 60., 80.]);
        assert_eq!(t.cells[7].line.as_ref().unwrap().text, "125,74");
        assert_eq!(t.cells[7].fill, None);
    }

    #[test]
    fn split_cell_edges_and_separate_row_bands_stay_independent() {
        let mut lines = data(2);
        lines.extend(data(2).into_iter().map(|l| Line { y: l.y + 80., ..l }));
        let mut marks = vec![rect(4, 0., 80., 160., 20.), rect(5, 0., 100., 160., 20.)];
        for i in 0..4 {
            let mut m = rect(i, (i % 2) as f64 * 80., (i / 2) as f64 * 20., 80., 20.);
            m.stroke = 1.;
            marks.push(m);
        }
        let (tables, ops) = detect(&mut lines, &marks, &[]);
        assert_eq!(tables.len(), 2);
        assert_eq!(ops.len(), 6);
        assert!(lines.is_empty());
    }

    #[test]
    fn incomplete_or_partly_shared_paint_is_not_suppressed() {
        let mut broken = frame().to_vec();
        broken[1].h = 20.;
        let mut shared = frame().to_vec();
        shared.push(rect(1, 200., 90., 80., 80.));
        for marks in [broken, shared, vec![rect(0, 0., 0., 160., 40.)], vec![]] {
            let mut lines = data(2);
            let (tables, ops) = detect(&mut lines, &marks, &[]);
            assert!(tables.is_empty() && ops.is_empty());
            assert_eq!(lines.len(), 4);
        }
    }

    #[test]
    fn multiline_and_spanning_content_leave_original_layout_intact() {
        for extra in [line(8., 24., 45.), line(70., 10., 65.)] {
            let mut lines = data(2);
            lines.push(extra);
            let (tables, ops) = detect(&mut lines, &frame(), &[]);
            assert!(tables.is_empty() && ops.is_empty());
            assert_eq!(lines.len(), 5);
            assert_eq!(lines[0].text, "8,14");
        }
    }

    #[test]
    fn art_crossing_any_cell_blocks_conversion_but_nearby_art_does_not() {
        let mut lines = data(2);
        let (tables, ops) = detect(&mut lines, &frame(), &[[158., 14., 220., 76.]]);
        assert!(tables.is_empty() && ops.is_empty());
        assert_eq!(lines.len(), 4);
        let (tables, _) = detect(&mut lines, &frame(), &[[160., 14., 220., 76.]]);
        assert_eq!(tables.len(), 1);
    }

    #[test]
    fn tight_rows_and_clipped_descenders_preserve_the_original_layout() {
        for (size, baseline) in [(10., 18.), (17., 14.)] {
            let mut lines = data(2);
            lines[0].size = size;
            lines[0].y = baseline;
            let (tables, ops) = detect(&mut lines, &frame(), &[]);
            assert!(tables.is_empty() && ops.is_empty());
            assert_eq!(lines.len(), 4);
        }
    }
}
