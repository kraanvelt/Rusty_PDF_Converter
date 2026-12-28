//! Policy for parsing and publishing PDFs. The native viewer does not follow
//! links. A PDF we copy or merge might subsequently be opened by a viewer
//! that does, so reject interactive content before publishing any bytes.
use super::*;
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub(super) const MAX_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_OBJECTS: usize = 100_000;
pub(super) const MAX_PAGES: usize = 10_000;
const MAX_DEPTH: usize = 48;
pub(super) const LIMIT: &str = "This PDF exceeds the processing limits.";
const ACTIVE: &str = "This PDF contains active content or an unsafe link.";
const INVALID: &str = "This PDF is damaged.";

pub(super) fn load(path: &Path, publish: bool) -> Result<Document> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    let len = file.metadata()?.len();
    ensure!(len <= MAX_BYTES, LIMIT);
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, LIMIT);
    if publish {
        // Do not pass through an arbitrary prefix or trailing payload just
        // because the PDF parser found a valid document within the file.
        ensure!(
            bytes.starts_with(b"%PDF-") && bytes.trim_ascii_end().ends_with(b"%%EOF"),
            INVALID
        );
    }
    let doc = Document::load_mem(&bytes).context(INVALID)?;
    drop(bytes);
    ensure!(
        !doc.trailer.has(b"Encrypt") && !doc.is_encrypted(),
        "This PDF is password protected."
    );
    inspect(&doc, publish)?;
    Ok(doc)
}

fn inspect(doc: &Document, publish: bool) -> Result<()> {
    ensure!(doc.objects.len() <= MAX_OBJECTS, LIMIT);
    // Visit each indirect object once, including stream dictionaries and
    // objects outside the page tree. Follow only the direct nesting here.
    let mut budget = 3_000_000;
    inspect_dict(doc, &doc.trailer, publish, 0, &mut budget)?;
    for obj in doc.objects.values() {
        inspect_value(doc, obj, publish, 0, &mut budget)?;
    }
    let root = doc.catalog()?.get(b"Pages")?.as_reference()?;
    let count = page_count(doc, root, None, 0, &mut HashSet::new())?;
    ensure!(count > 0, "The document has no printable pages.");
    Ok(())
}

fn inspect_value(
    doc: &Document,
    value: &Object,
    publish: bool,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    ensure!(depth <= MAX_DEPTH && *budget > 0, LIMIT);
    *budget -= 1;
    match value {
        Object::Dictionary(dict) => inspect_dict(doc, dict, publish, depth, budget)?,
        Object::Stream(stream) => {
            // A stream file specification can redirect a reader to external data.
            ensure!(!publish || !stream.dict.has(b"F"), ACTIVE);
            inspect_dict(doc, &stream.dict, publish, depth, budget)?;
        }
        Object::Array(items) => {
            for item in items {
                inspect_value(doc, item, publish, depth + 1, budget)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn inspect_dict(
    doc: &Document,
    dict: &Dictionary,
    publish: bool,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    if publish {
        check_actions(doc, dict)?;
    }
    for (_, value) in dict.iter() {
        inspect_value(doc, value, publish, depth + 1, budget)?;
    }
    Ok(())
}

fn check_actions(doc: &Document, dict: &Dictionary) -> Result<()> {
    let name = |key: &[u8]| {
        if dict.has(key) {
            dict.get_deref(key, doc).ok().and_then(|v| v.as_name().ok())
        } else {
            None
        }
    };
    // /S is also used for structural tags, transparency and other unrelated
    // data. Check known action names and constrain explicit action dictionaries.
    let action = name(b"S");
    let kind = name(b"Type");
    let subtype = name(b"Subtype");
    ensure!(
        !matches!(
            kind,
            Some(b"EmbeddedFile" | b"Filespec" | b"RichMediaContent" | b"Rendition")
        ),
        ACTIVE
    );
    ensure!(
        !matches!(
            subtype,
            Some(b"FileAttachment" | b"RichMedia" | b"3D" | b"Movie" | b"Sound" | b"Screen")
        ),
        ACTIVE
    );
    // Resource keys (including font aliases) may be arbitrary names. Avoid
    // classifying an innocent /AA or /JS font as an additional action.
    for (key, value) in dict.iter() {
        let key = key.as_slice();
        if !matches!(
            key,
            b"JS"
                | b"JavaScript"
                | b"AA"
                | b"XFA"
                | b"EmbeddedFiles"
                | b"EF"
                | b"AF"
                | b"RichMediaContent"
                | b"3DD"
                | b"PresSteps"
        ) {
            continue;
        }
        let (_, value) = doc.dereference(value).context(ACTIVE)?;
        let flagged = match key {
            b"JS" => matches!(value, Object::String(..) | Object::Stream(_)),
            b"XFA" => matches!(value, Object::Array(_) | Object::Stream(_)),
            b"AF" => matches!(value, Object::Array(_)),
            b"3DD" => matches!(value, Object::Stream(_) | Object::Dictionary(_)),
            b"AA" => matches!(value, Object::Dictionary(d) if d.iter().any(|(k,_)|
                matches!(k.as_slice(), b"E"|b"X"|b"D"|b"U"|b"Fo"|b"Bl"|b"PO"|b"PC"|b"PV"|b"PI"|
                    b"O"|b"C"|b"K"|b"F"|b"V"|b"WC"|b"WS"|b"DS"|b"WP"|b"DP"))),
            _ => matches!(value, Object::Dictionary(_)),
        };
        ensure!(!flagged, ACTIVE);
    }
    if dict.has(b"OpenAction") {
        let open = dict.get_deref(b"OpenAction", doc).context(ACTIVE)?;
        // A PDF may select the initial view with an explicit destination
        // or an internal go-to. Never allow a URL to be opened automatically.
        ensure!(
            matches!(open, Object::Null)
                || (matches!(open, Object::Array(_)) && super::destination(doc, open).is_some())
                || open
                    .as_dict()
                    .ok()
                    .and_then(|a| a.get_deref(b"S", doc).ok())
                    .and_then(|v| v.as_name().ok())
                    == Some(b"GoTo"),
            ACTIVE
        );
    }
    if kind == Some(b"Action") {
        ensure!(matches!(action, Some(b"GoTo" | b"URI" | b"Named")), ACTIVE);
    }
    // /A is also used for noninteractive structural attributes. Restrict
    // only the contexts where it actually means "activate this action".
    if dict.has(b"A")
        && (kind == Some(b"Annot")
            || matches!(subtype, Some(b"Link" | b"Widget"))
            || (dict.has(b"Title") && dict.has(b"Parent"))
            || dict.has(b"FT"))
    {
        let act = dict.get_deref(b"A", doc).context(ACTIVE)?;
        if !matches!(act, Object::Null) {
            let action = act
                .as_dict()
                .and_then(|a| a.get_deref(b"S", doc))
                .and_then(Object::as_name)
                .context(ACTIVE)?;
            ensure!(matches!(action, b"GoTo" | b"URI" | b"Named"), ACTIVE);
        }
    }
    match action {
        Some(
            b"GoToR" | b"GoToE" | b"GoToDp" | b"Launch" | b"Thread" | b"Sound" | b"Movie" | b"Hide"
            | b"SubmitForm" | b"ResetForm" | b"ImportData" | b"JavaScript" | b"SetOCGState"
            | b"Rendition" | b"GoTo3DView" | b"RichMediaExecute",
        ) => bail!(ACTIVE),
        Some(b"URI") => {
            let raw = dict
                .get_deref(b"URI", doc)
                .and_then(Object::as_str)
                .context(ACTIVE)?;
            ensure!(safe_click_link(raw) && !dict.has(b"Next"), ACTIVE);
        }
        Some(b"Named") => ensure!(
            matches!(
                name(b"N"),
                Some(b"FirstPage" | b"LastPage" | b"PrevPage" | b"NextPage")
            ) && !dict.has(b"Next"),
            ACTIVE
        ),
        Some(b"GoTo") => ensure!(!dict.has(b"Next"), ACTIVE),
        _ => {}
    }
    Ok(())
}

fn safe_click_link(raw: &[u8]) -> bool {
    if raw.len() > 8192
        || raw
            .iter()
            .any(|c| c.is_ascii_control() || c.is_ascii_whitespace() || *c == b'\\')
    {
        return false;
    }
    let Ok(link) = std::str::from_utf8(raw) else {
        return false;
    };
    // Office commonly makes a clickable address out of plain text. Keep
    // single addresses only. No client arguments, headers, query parameters,
    // multiple recipients or escaped characters are accepted.
    if let Some((scheme, address)) = link.split_once(':')
        && scheme.eq_ignore_ascii_case("mailto")
    {
        let Some((local, domain)) = address.split_once('@') else {
            return false;
        };
        return address.len() <= 254
            && (1..=64).contains(&local.len())
            && local.as_bytes()[0].is_ascii_alphanumeric()
            && !local.ends_with('.')
            && !local.contains("..")
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            && domain.contains('.')
            && domain.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
    }
    let Some((scheme, _)) = link.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && url::Url::parse(link)
            .is_ok_and(|u| u.has_host() && u.username().is_empty() && u.password().is_none())
}

// Check the actual tree before using the library iterator. Its allocation
// hints use /Count, and inherited resources are read by following /Parent.
fn page_count(
    doc: &Document,
    id: ObjectId,
    parent: Option<ObjectId>,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
) -> Result<usize> {
    ensure!(depth <= MAX_DEPTH, LIMIT);
    ensure!(seen.insert(id), INVALID);
    let node = doc.get_dictionary(id)?;
    if let Some(p) = parent {
        ensure!(
            node.get(b"Parent").and_then(Object::as_reference).ok() == Some(p),
            INVALID
        );
    } else {
        ensure!(!node.has(b"Parent"), INVALID);
    }
    if node.has_type(b"Page") {
        ensure!(parent.is_some(), INVALID);
        return Ok(1);
    }
    ensure!(node.has_type(b"Pages"), INVALID);
    let stated = node.get_deref(b"Count", doc)?.as_i64()?;
    ensure!((0..=MAX_PAGES as i64).contains(&stated), LIMIT);
    let kids = node.get_deref(b"Kids", doc)?.as_array()?;
    let mut total = 0;
    for child in kids {
        total += page_count(doc, child.as_reference()?, Some(id), depth + 1, seen)?;
        ensure!(total <= MAX_PAGES, LIMIT);
    }
    ensure!(total as i64 == stated, INVALID);
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Document, ObjectId, ObjectId, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let root = doc.new_object_id();
        let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>root,
        "MediaBox"=>vec![0.into(),0.into(),200.into(),120.into()]});
        doc.objects.insert(
            root,
            dictionary! {"Type"=>"Pages","Kids"=>vec![page.into()],"Count"=>1}.into(),
        );
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>root});
        doc.trailer.set("Root", catalog);
        (doc, root, page, catalog)
    }

    #[test]
    fn static_form_and_links_survive_a_merge() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("static.pdf");
        let out = dir.path().join("merged.pdf");
        let (mut doc, _, page, catalog) = sample();
        let target = vec![Object::Reference(page), Object::Name(b"Fit".to_vec())];
        let field =
            doc.add_object(dictionary! {"Subtype"=>"Widget","FT"=>"Tx","T"=>text_string("Name")});
        let local = doc.add_object(
            dictionary! {"Subtype"=>"Link","A"=>dictionary!{"S"=>"GoTo","D"=>text_string("home")}},
        );
        let web=doc.add_object(dictionary!{"Subtype"=>"Link","A"=>dictionary!{"S"=>"URI","URI"=>Object::string_literal("https://example.org/docs")}});
        doc.get_object_mut(page)?
            .as_dict_mut()?
            .set("Annots", vec![field.into(), local.into(), web.into()]);
        let dict = doc.get_object_mut(catalog)?.as_dict_mut()?;
        dict.set("OpenAction", target.clone());
        dict.set("Dests", dictionary! {"home"=>target});
        dict.set("AcroForm", dictionary! {"Fields"=>vec![field.into()]});
        doc.save(&src)?;
        super::super::merge(
            &[(src.clone(), "A".into()), (src, "B".into())],
            &out,
            &AtomicBool::new(false),
        )?;
        let merged = load(&out, true)?;
        assert_eq!(merged.page_iter().count(), 2);
        let fields = merged
            .catalog()?
            .get_deref(b"AcroForm", &merged)?
            .as_dict()?
            .get(b"Fields")?
            .as_array()?;
        assert_eq!(fields.len(), 2);
        for id in merged.page_iter() {
            let annots = merged.get_page_annotations(id)?;
            assert_eq!(annots.len(), 3);
            let destination = annots[1].get(b"A")?.as_dict()?.get(b"D")?.as_array()?;
            assert_eq!(destination[0].as_reference()?, id);
        }
        Ok(())
    }

    #[test]
    fn only_explicit_web_and_single_email_links_are_published() {
        assert!(safe_click_link(b"https://example.org/"));
        assert!(safe_click_link(b"HTTP://example.org/help"));
        assert!(safe_click_link(b"mailto:office+docs@example.org"));
        assert!(safe_click_link(b"MAILTO:first.last@example.org"));
        for link in [
            b"relative".as_slice(),
            b"file:///sample",
            b"custom://example.org",
            b"https://person@example.org",
            b"https://example.org/\n",
            b"mailto:name@example.org?subject=note",
            b"mailto:a@example.org,b@example.org",
            b"mailto:first%2Elast@example.org",
            b"mailto:example.org",
            b"mailto:one@two@example.org",
            b"mailto:a@example.org#note",
            b"mailto:a@host..example.org",
            b"mailto:-name@example.org",
            b"mailto:name@example.org\r\n",
        ] {
            assert!(!safe_click_link(link));
        }
    }

    #[test]
    fn rejects_interactive_dictionaries_but_allows_inert_extraction() -> Result<()> {
        // Markers only. No script, attachment, external program or URL is opened.
        for tag in [
            "JavaScript",
            "Launch",
            "SubmitForm",
            "GoToR",
            "ImportData",
            "Rendition",
        ] {
            let (mut doc, _, _, _) = sample();
            let name = doc.add_object(Object::Name(tag.as_bytes().to_vec()));
            doc.add_object(
                dictionary! {"Nested"=>vec![Object::Dictionary(dictionary!{"S"=>name})]},
            );
            assert_eq!(inspect(&doc, true).unwrap_err().to_string(), ACTIVE);
            inspect(&doc, false)?;
        }
        for key in ["XFA", "EmbeddedFiles", "AA", "JS", "RichMediaContent"] {
            let (mut doc, _, _, _) = sample();
            let mut d = Dictionary::new();
            d.set(
                key,
                match key {
                    "JS" => Object::string_literal(""),
                    "XFA" => Object::Array(vec![]),
                    "AA" => Object::Dictionary(dictionary! {"O"=>Object::Null}),
                    _ => Object::Dictionary(Dictionary::new()),
                },
            );
            doc.add_object(lopdf::Stream::new(d, Vec::new()));
            assert_eq!(inspect(&doc, true).unwrap_err().to_string(), ACTIVE);
        }
        Ok(())
    }

    #[test]
    fn printable_text_and_font_aliases_are_not_actions() -> Result<()> {
        use std::io::Write;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("print.pdf");
        let (mut doc, _, page, _) = sample();
        let font =
            doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
        let stream = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"BT /AA 10 Tf (JavaScript and Launch are just words) Tj ET".to_vec(),
        ));
        let p = doc.get_object_mut(page)?.as_dict_mut()?;
        p.set(
            "Resources",
            dictionary! {"Font"=>dictionary!{"AA"=>font,"JS"=>font,"AF"=>font}},
        );
        p.set("Contents", stream);
        doc.save(&path)?;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(b"\r\n \n")?;
        load(&path, true)?;
        Ok(())
    }

    #[test]
    fn rejects_automatic_external_action_before_writing_any_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("interactive.pdf");
        let out = dir.path().join("result.pdf");
        let (mut doc, _, _, catalog) = sample();
        let action = doc.add_object(
            dictionary! {"S"=>"URI","URI"=>Object::string_literal("https://example.org/")},
        );
        doc.get_object_mut(catalog)?
            .as_dict_mut()?
            .set("OpenAction", action);
        doc.save(&src)?;
        assert!(super::super::validate(&src).is_err());
        assert!(super::super::merge(&[(src, "A".into())], &out, &AtomicBool::new(false)).is_err());
        assert!(!out.exists());
        Ok(())
    }

    #[test]
    fn mail_link_needs_a_click_and_no_event_actions() -> Result<()> {
        let (mut doc, _, page, catalog) = sample();
        let action = doc.add_object(
            dictionary! {"S"=>"URI","URI"=>Object::string_literal("mailto:info@example.org")},
        );
        let link = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","A"=>action});
        doc.get_object_mut(page)?
            .as_dict_mut()?
            .set("Annots", vec![link.into()]);
        inspect(&doc, true)?;
        doc.get_object_mut(catalog)?
            .as_dict_mut()?
            .set("OpenAction", action);
        assert_eq!(inspect(&doc, true).unwrap_err().to_string(), ACTIVE);
        doc.get_object_mut(catalog)?
            .as_dict_mut()?
            .remove(b"OpenAction");
        doc.get_object_mut(page)?
            .as_dict_mut()?
            .set("AA", dictionary! {"O"=>action});
        assert_eq!(inspect(&doc, true).unwrap_err().to_string(), ACTIVE);
        Ok(())
    }

    #[test]
    fn page_tree_counts_and_parents_are_verified() -> Result<()> {
        let (mut doc, root, page, _) = sample();
        inspect(&doc, true)?;
        doc.get_object_mut(root)?
            .as_dict_mut()?
            .set("Count", MAX_PAGES as i64 + 1);
        assert_eq!(inspect(&doc, false).unwrap_err().to_string(), LIMIT);
        doc.get_object_mut(root)?.as_dict_mut()?.set("Count", 1);
        doc.get_object_mut(page)?.as_dict_mut()?.remove(b"Parent");
        assert_eq!(inspect(&doc, false).unwrap_err().to_string(), INVALID);
        Ok(())
    }
}
