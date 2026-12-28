//! Inspect the copy that will actually reach the engine. This is a conservative
//! filter for common active content, not a substitute for a sandbox or updates.
use crate::check;
use anyhow::{Result, bail, ensure};
use quick_xml::{Reader, XmlVersion, events::Event};
use std::{
    collections::HashSet,
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::AtomicBool,
};
use zip::ZipArchive;

const BLOCKED: &str = "Office active content or external data was blocked.";
const INVALID: &str = "This Office document cannot be safely inspected.";
const LARGE: &str = "This Office document exceeds the safety limits.";
const MAX_INPUT: u64 = 256 << 20;
const MAX_TOTAL: u64 = 512 << 20;
const MAX_PART: u64 = 128 << 20;
const MAX_XML: u64 = 64 << 20;

// Check the end record *before* asking the ZIP library to allocate its index.
// Large/ZIP64 and multi-volume packages do not fit our document limits.
fn directory(file: &mut (impl Read + Seek)) -> Result<usize> {
    let len = file.seek(SeekFrom::End(0))?;
    let count = len.min(65_535 + 22) as usize;
    ensure!(count >= 22, INVALID);
    let mut tail = vec![0; count];
    file.seek(SeekFrom::End(-(count as i64)))?;
    file.read_exact(&mut tail)?;
    let offset = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| anyhow::anyhow!(INVALID))?;
    let end = &tail[offset..];
    ensure!(end.len() >= 22, INVALID);
    let word = |i: usize| u16::from_le_bytes([end[i], end[i + 1]]) as usize;
    let long = |i: usize| u32::from_le_bytes([end[i], end[i + 1], end[i + 2], end[i + 3]]) as u64;
    ensure!(
        end.len() == 22 + word(20) && word(4) == 0 && word(6) == 0 && word(8) == word(10),
        INVALID
    );
    ensure!((1..=8192).contains(&word(10)) && long(12) <= 4 << 20, LARGE);
    ensure!(long(16) + long(12) + end.len() as u64 == len, INVALID);
    file.rewind()?;
    Ok(word(10))
}

fn blocked_part(name: &str) -> bool {
    name.split('/').any(|part| {
        matches!(
            part,
            "activex"
                | "vbaroot"
                | "vbaproject.bin"
                | "vbadata.xml"
                | "macrosheets"
                | "dialogsheets"
                | "externallinks"
                | "connections.xml"
                | "querytables"
                | "basic"
                | "scripts"
                | "customui"
                | "oleobject.bin"
        )
    }) || name.ends_with(".exe")
        || name.ends_with(".dll")
}

fn internal(target: &str) -> bool {
    let Ok(value) = percent_encoding::percent_decode_str(target).decode_utf8() else {
        return false;
    };
    let value = value.trim();
    !value.starts_with("//") && !value.contains([':', '\\']) && !value.chars().any(char::is_control)
}
fn hyperlink(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value.starts_with("https://") || value.starts_with("http://") || value.starts_with("mailto:")
}

// Keep field instructions separate from ordinary prose, including when Word
// splits one instruction across formatting runs.
fn check_instruction(s: &str) -> Result<()> {
    let word = s
        .trim()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default();
    ensure!(
        !matches!(
            word.to_ascii_uppercase().as_str(),
            "DDE"
                | "DDEAUTO"
                | "LINK"
                | "INCLUDE"
                | "INCLUDETEXT"
                | "INCLUDEPICTURE"
                | "IMPORT"
                | "DATABASE"
                | "MACROBUTTON"
                | "RD"
        ),
        BLOCKED
    );
    Ok(())
}
fn formula(s: &str) -> Result<()> {
    // A delimiter, URL or function name in a quoted text literal is data.
    // Preserve single-quoted references, which can name an external workbook.
    let mut quoted = false;
    let compact = s
        .chars()
        .filter(|c| {
            if *c == '"' {
                quoted = !quoted;
                return false;
            }
            !quoted && !c.is_whitespace()
        })
        .collect::<String>()
        .to_ascii_uppercase();
    ensure!(
        !compact.contains('|')
            && ![
                "WEBSERVICE(",
                "DDE(",
                "RTD(",
                "IMAGE(",
                "CALL(",
                "EXEC(",
                "REGISTER(",
                "REGISTER.ID(",
                "SQL.REQUEST(",
                "HTTP://",
                "HTTPS://",
                "FILE://",
                "\\\\"
            ]
            .iter()
            .any(|v| compact.contains(v)),
        BLOCKED
    );
    Ok(())
}

fn xml(data: &[u8], cancel: &AtomicBool) -> Result<()> {
    let text = std::str::from_utf8(data).map_err(|_| anyhow::anyhow!(INVALID))?;
    ensure!(!text.contains('\0'), INVALID);
    let mut reader = Reader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    let mut version = XmlVersion::Implicit1_0;
    let mut depth = 0u32;
    let mut root = false;
    let mut field = String::new();
    let mut in_field = false;
    let mut calc = String::new();
    let mut in_calc = false;
    loop {
        check(cancel)?;
        match reader.read_event()? {
            Event::DocType(_) | Event::PI(_) => bail!(BLOCKED),
            Event::Decl(decl) => {
                version = decl.xml_version()?;
                if let Some(encoding) = decl.encoding() {
                    let name = encoding?;
                    ensure!(
                        name.eq_ignore_ascii_case(b"utf-8")
                            || name.eq_ignore_ascii_case(b"us-ascii"),
                        INVALID
                    );
                }
            }
            Event::Start(e) => {
                if depth == 0 {
                    ensure!(!root, INVALID);
                    root = true;
                }
                depth += 1;
                ensure!(depth <= 128 && e.len() <= 1 << 20, LARGE);
                let key = e.local_name();
                let key = key.as_ref();
                match key {
                    b"encryption-data" => bail!(super::PROTECTED),
                    b"oleObject"
                    | b"OLEObject"
                    | b"object-ole"
                    | b"control"
                    | b"activeX"
                    | b"altChunk"
                    | b"ddeLink"
                    | b"dde-source"
                    | b"dde-connection"
                    | b"script"
                    | b"event-listener"
                    | b"connection"
                    | b"externalReference"
                    | b"externalBook"
                    | b"queryTable"
                    | b"webPr"
                    | b"external-data"
                    | b"database-source-sql"
                    | b"database-source-query"
                    | b"database-source-table"
                    | b"plugin"
                    | b"applet"
                    | b"floating-frame"
                    | b"include" => bail!(BLOCKED),
                    b"fldChar" => {
                        check_instruction(&field)?;
                        field.clear();
                    }
                    b"instrText" | b"delInstrText" => in_field = true,
                    b"f" | b"formula" | b"definedName" => {
                        in_calc = true;
                        calc.clear();
                    }
                    _ => {}
                }
                let mut target = None;
                let mut kind = String::new();
                let mut external = false;
                for (n, attr) in e.attributes().enumerate() {
                    ensure!(n < 512, LARGE);
                    let attr = attr?;
                    let local = attr.key.local_name();
                    let name = local.as_ref();
                    if !matches!(
                        name,
                        b"Target"
                            | b"TargetMode"
                            | b"Type"
                            | b"ContentType"
                            | b"href"
                            | b"src"
                            | b"instr"
                            | b"formula"
                            | b"base"
                            | b"action"
                    ) {
                        continue;
                    }
                    let value = attr.decoded_and_normalized_value(version, reader.decoder())?;
                    match name {
                        b"Target" if key == b"Relationship" => target = Some(value),
                        b"TargetMode" if key == b"Relationship" => {
                            external = !value.eq_ignore_ascii_case("internal")
                        }
                        b"Type" if key == b"Relationship" => kind = value.to_ascii_lowercase(),
                        b"ContentType" => {
                            let value = value.to_ascii_lowercase();
                            ensure!(
                                ![
                                    "vbaproject",
                                    "activex",
                                    "macrosheet",
                                    "oleobject",
                                    "externallink",
                                    "querytable"
                                ]
                                .iter()
                                .any(|v| value.contains(v)),
                                BLOCKED
                            );
                        }
                        b"href" | b"src" | b"base" => ensure!(
                            internal(&value) || (key == b"a" && hyperlink(&value)),
                            BLOCKED
                        ),
                        b"instr" => check_instruction(&value)?,
                        b"formula" => formula(&value)?,
                        b"action" => {
                            ensure!(!value.to_ascii_lowercase().contains("macro"), BLOCKED)
                        }
                        _ => {}
                    }
                }
                if key == b"Relationship" {
                    let target = target.ok_or_else(|| anyhow::anyhow!(INVALID))?;
                    ensure!(
                        !matches!(
                            kind.rsplit('/').next().unwrap_or_default(),
                            "vbaproject"
                                | "oleobject"
                                | "activexcontrol"
                                | "control"
                                | "macrosheet"
                                | "xlmacrosheet"
                                | "attachedtemplate"
                                | "afchunk"
                                | "externallink"
                                | "connections"
                                | "querytable"
                        ),
                        BLOCKED
                    );
                    if kind.ends_with("/package") {
                        ensure!(target.to_ascii_lowercase().ends_with(".xlsx"), BLOCKED);
                    }
                    ensure!(
                        (!external && internal(&target))
                            || (kind.ends_with("/hyperlink") && hyperlink(&target)),
                        BLOCKED
                    );
                }
            }
            Event::End(e) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!(INVALID))?;
                match e.local_name().as_ref() {
                    b"instrText" | b"delInstrText" => in_field = false,
                    b"f" | b"formula" | b"definedName" => {
                        formula(&calc)?;
                        in_calc = false;
                    }
                    _ => {}
                }
            }
            Event::Text(e) if in_field || in_calc => {
                let buf = if in_field { &mut field } else { &mut calc };
                buf.push_str(&e.decode()?);
            }
            Event::CData(e) if in_field || in_calc => {
                let buf = if in_field { &mut field } else { &mut calc };
                buf.push_str(&e.decode()?);
            }
            Event::GeneralRef(e) if in_field || in_calc => {
                let buf = if in_field { &mut field } else { &mut calc };
                if let Some(c) = e.resolve_char_ref()? {
                    buf.push(c);
                } else {
                    let entity = quick_xml::escape::resolve_xml_entity(&e.decode()?)
                        .ok_or_else(|| anyhow::anyhow!(INVALID))?;
                    buf.push_str(entity);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        ensure!(field.len() <= 65536 && calc.len() <= 65536, LARGE);
    }
    ensure!(root && depth == 0, INVALID);
    check_instruction(&field)
}

#[derive(Default)]
struct Budget {
    bytes: u64,
    entries: usize,
}

fn package(
    mut file: impl Read + Seek,
    main: &str,
    cancel: &AtomicBool,
    budget: &mut Budget,
    nested: bool,
) -> Result<()> {
    let count = directory(&mut file)?;
    budget.entries += count;
    ensure!(budget.entries <= 8192, LARGE);
    let mut zip = ZipArchive::new(file)?;
    ensure!(zip.offset() == 0 && zip.len() == count, INVALID);
    let mut names = HashSet::new();
    let mut buffer = vec![0; 64 << 10];
    for i in 0..zip.len() {
        check(cancel)?;
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?.to_ascii_lowercase();
        ensure!(
            !entry.is_symlink()
                && entry.enclosed_name().is_some()
                && !name.contains(['\\', ':', '\0'])
                && !name.split('/').any(|part| matches!(part, ".." | "."))
                && names.insert(name.clone()),
            INVALID
        );
        ensure!(!blocked_part(&name), BLOCKED);
        // Ordinary Word and PowerPoint charts often carry a data-only
        // spreadsheet. Inspect it under the same aggregate expansion budget.
        let workbook = name.ends_with(".xlsx");
        if workbook || (!entry.is_dir() && name.split('/').any(|s| s == "embeddings")) {
            ensure!(workbook && !nested, BLOCKED);
        }
        let is_xml = [".xml", ".rels", ".vml", ".svg"]
            .iter()
            .any(|suffix| name.ends_with(suffix));
        let limit = if is_xml { MAX_XML } else { MAX_PART };
        ensure!(entry.size() <= limit, LARGE);
        budget.bytes += entry.size();
        ensure!(budget.bytes <= MAX_TOTAL, LARGE);
        // Verify actual bytes, CRC and cancellation even for non-XML entries.
        // Do not allocate using a size taken from an untrusted ZIP header.
        let mut bytes = Vec::new();
        let mut seen = 0u64;
        loop {
            check(cancel)?;
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            seen += read as u64;
            ensure!(seen <= entry.size(), INVALID);
            if is_xml || workbook {
                bytes.extend_from_slice(&buffer[..read]);
            }
        }
        ensure!(seen == entry.size(), INVALID);
        if is_xml {
            xml(&bytes, cancel)?;
        } else if workbook {
            package(Cursor::new(bytes), "xl/workbook.xml", cancel, budget, true)?;
        }
    }
    ensure!(names.contains(main), INVALID);
    if main != "content.xml" {
        ensure!(
            names.contains("[content_types].xml") && names.contains("_rels/.rels"),
            INVALID
        );
    }
    Ok(())
}

/// Word often records a path back to its author's local template, even
/// in ordinary letters. Drop that dependency from the private copy. Its
/// cached styles remain, and neither Office engine sees the template URI.
pub(super) fn without_template(
    src: &Path,
    ext: &str,
    work: &Path,
    cancel: &AtomicBool,
) -> Result<Option<std::path::PathBuf>> {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    const RELS: &str = "word/_rels/settings.xml.rels";
    const SETTINGS: &str = "word/settings.xml";
    if !matches!(ext, "docx" | "docm" | "dotx" | "dotm") {
        return Ok(None);
    }
    let mut file = File::open(src)?;
    let count = directory(&mut file)?;
    let mut zip = ZipArchive::new(file)?;
    ensure!(zip.offset() == 0 && zip.len() == count, INVALID);
    if zip.index_for_name(RELS).is_none() {
        return Ok(None);
    }
    let replace = |zip: &mut ZipArchive<File>, name: &str| -> Result<Option<String>> {
        const MAX_SETTINGS: u64 = 4 << 20;
        let mut data = String::new();
        let part = zip.by_name(name)?;
        if part.size() > MAX_SETTINGS {
            return Ok(None);
        }
        part.take(MAX_SETTINGS + 1).read_to_string(&mut data)?;
        ensure!(data.len() as u64 <= MAX_SETTINGS, LARGE);
        if !data.contains("attachedTemplate") {
            return Ok(None);
        }
        let doc = roxmltree::Document::parse_with_options(
            &data,
            roxmltree::ParsingOptions {
                nodes_limit: 100_000,
                ..Default::default()
            },
        )?;
        let mut output = String::new();
        let mut offset = 0;
        for entry in doc.root_element().children().filter(|n| n.is_element()) {
            let remove = if name == RELS {
                entry.tag_name().name() == "Relationship"
                    && entry
                        .attribute("Type")
                        .is_some_and(|t| t.ends_with("/attachedTemplate"))
            } else {
                entry.tag_name().name() == "attachedTemplate"
            };
            if remove {
                ensure!(!entry.children().any(|n| n.is_element()), INVALID);
                output.push_str(&data[offset..entry.range().start]);
                offset = entry.range().end;
            }
        }
        if offset == 0 {
            return Ok(None);
        }
        output.push_str(&data[offset..]);
        Ok(Some(output))
    };
    let Some(rels) = replace(&mut zip, RELS)? else {
        return Ok(None);
    };
    let Some(settings) = replace(&mut zip, SETTINGS)? else {
        return Ok(None);
    };
    let path = work.join(format!("detached.{ext}"));
    let mut output = ZipWriter::new(File::create_new(&path)?);
    let mut compressed = 0u64;
    for i in 0..zip.len() {
        check(cancel)?;
        let entry = zip.by_index_raw(i)?;
        ensure!(entry.compressed_size() <= MAX_INPUT, LARGE);
        compressed += entry.compressed_size();
        ensure!(compressed <= MAX_INPUT, LARGE);
        match entry.name()?.as_ref() {
            name @ (RELS | SETTINGS) => {
                output.start_file(name, SimpleFileOptions::default())?;
                output.write_all(if name == RELS {
                    rels.as_bytes()
                } else {
                    settings.as_bytes()
                })?;
            }
            _ => output.raw_copy_file(entry)?,
        }
    }
    output.finish()?;
    Ok(Some(path))
}

pub(super) fn inspect(src: &Path, ext: &str, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let mut file = File::open(src)?;
    ensure!(file.metadata()?.len() <= MAX_INPUT, LARGE);
    let main = match ext {
        "docx" | "dotx" | "docm" | "dotm" => "word/document.xml",
        "xlsx" | "xltx" | "xlsm" | "xltm" => "xl/workbook.xml",
        "xlsb" => "xl/workbook.bin",
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => "ppt/presentation.xml",
        "odt" | "ott" | "ods" | "ots" | "odp" | "otp" | "odg" | "otg" => "content.xml",
        "vsdx" => "visio/document.xml",
        "fodt" | "fods" | "fodg" | "fodp" => {
            let mut bytes = Vec::new();
            file.take(MAX_XML + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= MAX_XML, LARGE);
            return xml(&bytes, cancel);
        }
        // Only the restricted LibreOffice profile receives opaque legacy formats.
        "doc" | "dot" | "xls" | "xlt" | "ppt" | "pot" | "pps" | "pub" | "vsd" | "wps" | "wpd"
        | "emf" | "wmf" | "rtf" => {
            let mut magic = [0; 8];
            file.read_exact(&mut magic)?;
            let ole = magic == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
            let valid = match ext {
                "rtf" => magic[..5].eq_ignore_ascii_case(br"{\rtf"),
                "wpd" => magic.starts_with(b"\xffWPC"),
                "emf" => magic.starts_with(&1u32.to_le_bytes()),
                "wmf" => {
                    magic.starts_with(&0x9ac6cdd7u32.to_le_bytes())
                        || matches!(magic[..4], [1 | 2, 0, 9, 0])
                }
                _ => ole,
            };
            ensure!(valid, INVALID);
            return Ok(());
        }
        _ => bail!(INVALID),
    };
    package(file, main, cancel, &mut Budget::default(), false)
}

pub(super) fn microsoft_allowed(ext: &str) -> bool {
    matches!(
        ext,
        "docx"
            | "dotx"
            | "docm"
            | "dotm"
            | "xlsx"
            | "xltx"
            | "xlsm"
            | "xltm"
            | "pptx"
            | "pptm"
            | "ppsx"
            | "ppsm"
            | "potx"
            | "potm"
            | "odt"
            | "ott"
            | "odp"
            | "otp"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn sample(folder: &Path, parts: &[(&str, &str)]) -> Result<std::path::PathBuf> {
        let path = folder.join("input.docx");
        let mut zip = ZipWriter::new(File::create(&path)?);
        for (name, body) in [
            ("[Content_Types].xml", "<Types/>"),
            ("_rels/.rels", "<Relationships/>"),
            ("word/document.xml", "<document/>"),
        ]
        .into_iter()
        .chain(parts.iter().copied())
        {
            zip.start_file(name, SimpleFileOptions::default())?;
            zip.write_all(body.as_bytes())?;
        }
        zip.finish()?;
        Ok(path)
    }
    #[test]
    fn static_package_and_hyperlinks_are_supported() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = sample(
            dir.path(),
            &[(
                "word/_rels/document.xml.rels",
                r#"<Relationships>
          <Relationship Target="media/cover.jpg" Type="urn:sample/image"/>
          <Relationship Target="https://example.invalid/" TargetMode="External" Type="urn:sample/hyperlink"/>
        </Relationships>"#,
            )],
        )?;
        inspect(&path, "docx", &AtomicBool::new(false))?;
        assert!(inspect(&path, "xlsx", &AtomicBool::new(false)).is_err());
        assert!(inspect(&path, "docx", &AtomicBool::new(true)).is_err());
        Ok(())
    }
    #[test]
    fn reject_untrusted_office_parts_before_engine_selection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for part in [
            ("word/VbaProject.bin", ""),
            ("word/activeX/test.xml", "<item/>"),
            ("word/embeddings/placeholder.bin", ""),
            (
                "word/_rels/document.xml.rels",
                r#"<Relationship Type="urn:sample/image" TargetMode="External" Target="https://example.invalid/"/>"#,
            ),
            (
                "word/settings.xml",
                "<root><instrText>DDE</instrText></root>",
            ),
            (
                "word/settings.xml",
                "<root><instrText>INCLUDE</instrText><instrText>PICTURE</instrText></root>",
            ),
            ("word/settings.xml", "<!DOCTYPE doc><doc/>"),
            ("word/settings.xml", "<broken>"),
            ("word/settings.xml", "<ddeLink/>"),
        ] {
            let path = sample(dir.path(), &[part])?;
            assert!(
                inspect(&path, "docx", &AtomicBool::new(false)).is_err(),
                "{part:?}"
            );
        }
        Ok(())
    }
    #[test]
    fn common_formulas_and_literal_text_are_not_external_calls() -> Result<()> {
        for value in [
            "SUM(B3:B8)",
            r#"IF(A1>0,"DDE","")"#,
            r#"TEXTJOIN("|",TRUE,A1:A6)"#,
            r#"HYPERLINK("https://example.invalid/","Open link")"#,
            r#"A1&"WEBSERVICE(""not a request"")""#,
            r#"FILTERXML(A1,"//record")"#,
        ] {
            formula(value)?;
        }
        assert!(formula("WEBSERVICE(A1)").is_err());
        assert!(formula("RTD(A1)").is_err());
        Ok(())
    }

    #[test]
    fn formulas_and_links_with_xml_references_are_supported() -> Result<()> {
        let cancel = AtomicBool::new(false);
        xml(
            br#"<?xml version="1.0" encoding="UTF-8"?>
                <data>
                  <f>TEXTJOIN(&quot;&#124;&quot;,TRUE,A1:A2)</f>
                  <cell formula="IF(A1&gt;0,&quot;OK&quot;,&quot;Check&quot;)"/>
                  <a href="https://example.invalid/?page=1&amp;lang=et"/>
                </data>"#,
            &cancel,
        )
    }

    #[test]
    fn static_images_and_chart_data_are_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cancel = AtomicBool::new(false);
        let path = sample(
            dir.path(),
            &[
                ("xl/workbook.xml", "<workbook/>"),
                (
                    "xl/worksheets/sheet1.xml",
                    "<worksheet><f>SUM(A1:A3)</f></worksheet>",
                ),
            ],
        )?;
        inspect(&path, "xlsx", &cancel)?;
        let chart = std::fs::read(path)?;
        for (ext, main) in [
            ("docx", "word/document.xml"),
            ("pptx", "ppt/presentation.xml"),
        ] {
            let path = dir.path().join(format!("presentation.{ext}"));
            let mut zip = ZipWriter::new(File::create(&path)?);
            for (name, body) in [
                ("[Content_Types].xml", "<Types/>"),
                ("_rels/.rels", "<Relationships/>"),
                (main, "<main/>"),
                ("ppt/media/slide.png", "image bytes"),
                (
                    "ppt/charts/_rels/chart1.xml.rels",
                    r#"<Relationships><Relationship Type="urn:sample/package" Target="../embeddings/data.xlsx"/></Relationships>"#,
                ),
            ] {
                zip.start_file(name, SimpleFileOptions::default())?;
                zip.write_all(body.as_bytes())?;
            }
            zip.start_file("ppt/embeddings/data.xlsx", SimpleFileOptions::default())?;
            zip.write_all(&chart)?;
            zip.finish()?;
            inspect(&path, ext, &cancel)?;
        }
        for ext in ["odt", "ods", "odp"] {
            let path = sample(
                dir.path(),
                &[
                    (
                        "content.xml",
                        r#"<document><image href="Pictures/joonis-ülevaade.png"/><a href="https://example.invalid/">Notes</a></document>"#,
                    ),
                    ("Pictures/joonis-ülevaade.png", "image bytes"),
                ],
            )?;
            inspect(&path, ext, &cancel)?;
        }
        Ok(())
    }

    #[test]
    fn letter_template_is_detached_without_touching_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = sample(
            dir.path(),
            &[
                (
                    "word/settings.xml",
                    r#"<settings><attachedTemplate/><zoom/></settings>"#,
                ),
                (
                    "word/_rels/settings.xml.rels",
                    r#"<Relationships><Relationship Type="urn:example/attachedTemplate" TargetMode="External" Target="file:///template.dotx"/></Relationships>"#,
                ),
            ],
        )?;
        let original = std::fs::read(&path)?;
        let cancel = AtomicBool::new(false);
        assert!(inspect(&path, "docx", &cancel).is_err());
        let cleaned = without_template(&path, "docx", dir.path(), &cancel)?.unwrap();
        inspect(&cleaned, "docx", &cancel)?;
        assert_eq!(original, std::fs::read(path)?);
        let mut archive = ZipArchive::new(File::open(cleaned)?)?;
        let mut xml = String::new();
        archive
            .by_name("word/settings.xml")?
            .read_to_string(&mut xml)?;
        assert_eq!(xml, "<settings><zoom/></settings>");
        Ok(())
    }

    #[test]
    fn opaque_inputs_do_not_enter_office_automation() {
        for ext in ["xls", "xlsb", "doc", "rtf", "ppt"] {
            assert!(!microsoft_allowed(ext));
        }
        for ext in ["xlsx", "docx", "pptx"] {
            assert!(microsoft_allowed(ext));
        }
    }
}
