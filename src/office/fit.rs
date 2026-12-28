//! Only rewrite sheets that exceed the printable width. Read worksheet XML as
//! events and copy unaffected ZIP members in their original compressed form.
use crate::check;
use anyhow::{Result, ensure};
use quick_xml::{
    Reader, Writer,
    events::{BytesStart, Event},
};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const MAX_SHEET: u64 = 256 << 20;
const MAX_COL: usize = 16384;

fn attr(e: &BytesStart<'_>, name: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .map(|a| String::from_utf8_lossy(&a.value).into_owned())
}
fn yes(e: &BytesStart<'_>, name: &[u8]) -> bool {
    matches!(attr(e, name).as_deref(), Some("1" | "true"))
}
fn number(e: &BytesStart<'_>, name: &[u8]) -> Option<usize> {
    attr(e, name).and_then(|n| n.parse().ok())
}

#[derive(Clone, Default)]
struct Plan {
    has_properties: bool,
    has_fit: bool,
    has_setup: bool,
    rotate: bool,
    prefix: String,
}
fn inspect(source: impl Read, cancel: &AtomicBool) -> Result<Option<Plan>> {
    let mut reader = Reader::from_reader(BufReader::new(source));
    reader.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut plan = Plan::default();
    let mut default_width = 9.14;
    let mut custom = Vec::new();
    let mut last = 0;
    let mut cell = 0;
    let mut landscape = false;
    let mut worksheet = false;
    loop {
        check(cancel)?;
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) => match e.local_name().as_ref() {
                b"worksheet" => {
                    worksheet = true;
                    if let Some(pre) = e.name().prefix() {
                        plan.prefix = format!("{}:", std::str::from_utf8(pre.as_ref())?);
                    }
                }
                b"sheetPr" => plan.has_properties = true,
                b"pageSetUpPr" => {
                    if yes(&e, b"fitToPage") {
                        return Ok(None);
                    }
                    plan.has_fit = true;
                }
                b"pageSetup" => {
                    plan.has_setup = true;
                    landscape = attr(&e, b"orientation").as_deref() == Some("landscape");
                }
                b"sheetFormatPr" => {
                    if let Some(w) = attr(&e, b"defaultColWidth") {
                        default_width = w.parse::<f64>().unwrap_or(9.14)
                    }
                }
                b"col" => {
                    let from = number(&e, b"min").unwrap_or(1).saturating_sub(1);
                    let to = number(&e, b"max").unwrap_or(0).min(MAX_COL);
                    let width = if yes(&e, b"hidden") {
                        0.0
                    } else {
                        attr(&e, b"width")
                            .and_then(|w| w.parse().ok())
                            .unwrap_or(default_width)
                    };
                    ensure!(custom.len() < MAX_COL * 2, "Too many column definitions.");
                    custom.push((from, to, width));
                }
                b"c" => {
                    cell = 0;
                    for ch in attr(&e, b"r")
                        .unwrap_or_default()
                        .bytes()
                        .take_while(u8::is_ascii_uppercase)
                    {
                        cell = (cell * 26 + usize::from(ch - b'A' + 1)).min(MAX_COL);
                    }
                }
                b"f" | b"v" | b"is" => last = last.max(cell),
                _ => (),
            },
            Event::End(e) if e.local_name().as_ref() == b"c" => cell = 0,
            Event::Eof => break,
            _ => (),
        }
        buf.clear();
    }
    if !worksheet || last == 0 {
        return Ok(None);
    }
    let mut widths = vec![default_width; last];
    for (from, to, w) in custom {
        if let Some(region) = widths.get_mut(from..to.min(last)) {
            region.fill(w)
        }
    }
    let total = widths.iter().sum::<f64>() * 5.5;
    if total <= if landscape { 740.0 } else { 495.0 } {
        return Ok(None);
    }
    plan.rotate = total > 620.0;
    Ok(Some(plan))
}

fn with_attrs(
    event: &BytesStart<'_>,
    remove: &[&[u8]],
    new: &[(&str, &str)],
) -> BytesStart<'static> {
    let mut replacement = event.to_owned();
    replacement.clear_attributes();
    for a in event.attributes().flatten() {
        if !remove.contains(&a.key.as_ref()) {
            replacement.push_attribute(a);
        }
    }
    for a in new {
        replacement.push_attribute(*a)
    }
    replacement
}

fn patch(source: impl Read, out: impl Write, plan: &Plan, cancel: &AtomicBool) -> Result<()> {
    let mut reader = Reader::from_reader(BufReader::new(source));
    reader.config_mut().expand_empty_elements = true;
    let mut writer = Writer::new(out);
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut needs_setup = !plan.has_setup;
    let mut setup = vec![("fitToWidth", "1"), ("fitToHeight", "0")];
    let mut remove: Vec<&[u8]> = vec![b"scale", b"fitToWidth", b"fitToHeight"];
    if plan.rotate {
        setup.push(("orientation", "landscape"));
        remove.push(b"orientation");
    }
    let fit = BytesStart::new(format!("{}pageSetUpPr", plan.prefix))
        .with_attributes([("fitToPage", "1")]);
    let new_setup =
        BytesStart::new(format!("{}pageSetup", plan.prefix)).with_attributes(setup.clone());
    loop {
        check(cancel)?;
        let event = reader.read_event_into(&mut buf)?;
        match event {
            Event::Start(e) => {
                let local = e.local_name();
                let name = local.as_ref();
                // ECMA-376 mandates that pageSetup precedes these worksheet elements.
                if depth == 1
                    && needs_setup
                    && matches!(
                        name,
                        b"headerFooter"
                            | b"rowBreaks"
                            | b"colBreaks"
                            | b"customProperties"
                            | b"cellWatches"
                            | b"ignoredErrors"
                            | b"smartTags"
                            | b"drawing"
                            | b"legacyDrawing"
                            | b"legacyDrawingHF"
                            | b"drawingHF"
                            | b"picture"
                            | b"oleObjects"
                            | b"controls"
                            | b"webPublishItems"
                            | b"tableParts"
                            | b"extLst"
                    )
                {
                    writer.write_event(Event::Empty(new_setup.clone()))?;
                    needs_setup = false;
                }
                let event = match (depth, name) {
                    (1, b"pageSetup") => with_attrs(&e, &remove, &setup),
                    (2, b"pageSetUpPr") => with_attrs(&e, &[b"fitToPage"], &[("fitToPage", "1")]),
                    _ => e,
                };
                writer.write_event(Event::Start(event))?;
                if depth == 0 && !plan.has_properties {
                    let properties = BytesStart::new(format!("{}sheetPr", plan.prefix));
                    writer.write_event(Event::Start(properties.clone()))?;
                    writer.write_event(Event::Empty(fit.clone()))?;
                    writer.write_event(Event::End(properties.to_end()))?;
                }
                depth += 1;
            }
            Event::End(e) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("Invalid worksheet."))?;
                if depth == 1 && e.local_name().as_ref() == b"sheetPr" && !plan.has_fit {
                    writer.write_event(Event::Empty(fit.clone()))?;
                }
                if depth == 0 && needs_setup {
                    writer.write_event(Event::Empty(new_setup.clone()))?;
                    needs_setup = false;
                }
                writer.write_event(Event::End(e))?;
            }
            Event::Eof => break,
            other => writer.write_event(other)?,
        }
        buf.clear();
    }
    Ok(())
}

pub(super) fn fit_xlsx(book: &Path, dest: &Path, cancel: &AtomicBool) -> Result<bool> {
    let mut zip = ZipArchive::new(File::open(book)?)?;
    let mut plans = HashMap::new();
    for n in 0..zip.len() {
        check(cancel)?;
        let item = zip.by_index(n)?;
        let name = item.name()?;
        if name.starts_with("xl/worksheets/")
            && name.ends_with(".xml")
            && item.size() <= MAX_SHEET
            && let Some(plan) = inspect(item.take(MAX_SHEET + 1), cancel)?
        {
            plans.insert(n, plan);
        }
    }
    if plans.is_empty() {
        return Ok(false);
    }
    let mut out = ZipWriter::new(File::create_new(dest)?);
    for n in 0..zip.len() {
        check(cancel)?;
        if let Some(plan) = plans.get(&n) {
            let item = zip.by_index(n)?;
            out.start_file(item.name()?, SimpleFileOptions::default())?;
            patch(item.take(MAX_SHEET + 1), &mut out, plan, cancel)?;
        } else {
            out.raw_copy_file(zip.by_index_raw(n)?)?;
        }
    }
    out.finish()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_format_only_columns_and_preserves_user_fit() {
        let cancel = AtomicBool::new(false);
        let empty=br#"<worksheet><sheetData><row><c r="A1"><v>12</v></c><c r="ZZ1" s="1"/></row></sheetData></worksheet>"#;
        assert!(inspect(&empty[..], &cancel).unwrap().is_none());
        let wide=br#"<worksheet><sheetData><row><c r="AA1"><is><t>data</t></is></c></row></sheetData><headerFooter/></worksheet>"#;
        let plan = inspect(&wide[..], &cancel).unwrap().unwrap();
        let mut patched = Vec::new();
        patch(&wide[..], &mut patched, &plan, &cancel).unwrap();
        let text = std::str::from_utf8(&patched).unwrap();
        assert!(text.contains("orientation=\"landscape\""));
        assert!(text.find("<pageSetup").unwrap() < text.find("<headerFooter").unwrap());
        assert!(inspect(&patched[..], &cancel).unwrap().is_none());
    }
}
