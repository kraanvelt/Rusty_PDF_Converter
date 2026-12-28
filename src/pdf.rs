//! Keep each original Pages subtree (including inherited resources), remap its
//! references and graft the outline below a collapsed bookmark per input.
use super::*;
use lopdf::{Dictionary, Document, Object, ObjectId, dictionary, text_string};
mod checks;
use checks::{LIMIT, MAX_BYTES, MAX_OBJECTS, MAX_PAGES};

fn open(p: &Path) -> Result<Document> {
    checks::load(p, true)
}
// Text extraction never copies PDF objects or follows actions. Do not reject
// static text solely because a document contains interactive features.
pub(crate) fn for_text(p: &Path) -> Result<Document> {
    checks::load(p, false)
}
pub fn validate(p: &Path) -> Result<()> {
    open(p).map(|_| ())
}

fn sub<'a>(d: &'a Document, k: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    k.get_deref(key, d).ok()?.as_dict().ok()
}
// Only ever copy the small destination array itself. Replacing a name with
// an arbitrary referenced dictionary could recursively expand while walking it.
fn destination(d: &Document, value: &Object) -> Option<Object> {
    let (_, mut obj) = d.dereference(value).ok()?;
    if let Object::Dictionary(dict) = obj {
        obj = dict.get_deref(b"D", d).ok()?;
    }
    let items = obj.as_array().ok()?;
    if !(2..=6).contains(&items.len())
        || items[0].as_reference().is_err()
        || items[1].as_name().ok()?.len() > 16
        || !items[2..].iter().all(|v| {
            matches!(
                v,
                Object::Real(_) | Object::Integer(_) | Object::Null | Object::Reference(_)
            )
        })
    {
        return None;
    }
    Some(obj.clone())
}
fn names(
    d: &Document,
    dict: &Dictionary,
    depth: usize,
    out: &mut BTreeMap<Vec<u8>, Object>,
    seen: &mut HashSet<ObjectId>,
    remaining: &mut usize,
) -> Result<()> {
    ensure!(depth <= 48, LIMIT);
    if let Ok(names) = dict.get_deref(b"Names", d).and_then(Object::as_array) {
        *remaining = remaining.checked_sub(names.len() / 2).context(LIMIT)?;
        for pair in names.chunks_exact(2) {
            if let Ok(k) = pair[0].as_str()
                && let Some(target) = destination(d, &pair[1])
            {
                ensure!(k.len() <= 1024, LIMIT);
                out.insert(k.to_vec(), target);
            }
        }
    }
    if let Ok(nodes) = dict.get_deref(b"Kids", d).and_then(Object::as_array) {
        *remaining = remaining.checked_sub(nodes.len()).context(LIMIT)?;
        for node in nodes {
            if let Ok(id) = node.as_reference()
                && !seen.insert(id)
            {
                continue;
            }
            if let Ok(child) = d.dereference(node).and_then(|(_, o)| o.as_dict()) {
                names(d, child, depth + 1, out, seen, remaining)?;
            }
        }
    }
    Ok(())
}
// Resolve local names inside each part before merging so identically named
// destinations in two documents still lead to the right pages.
fn resolve_destinations(d: &mut Document) -> Result<()> {
    let mut dest = BTreeMap::new();
    let catalog = d.catalog()?;
    let mut remaining = MAX_OBJECTS;
    if let Some(tree) = sub(d, catalog, b"Names").and_then(|t| sub(d, t, b"Dests")) {
        names(d, tree, 0, &mut dest, &mut HashSet::new(), &mut remaining)?;
    }
    if let Some(table) = sub(d, catalog, b"Dests") {
        ensure!(table.len() <= remaining, LIMIT);
        for (k, v) in table.iter() {
            ensure!(k.len() <= 1024, LIMIT);
            if let Some(target) = destination(d, v) {
                dest.insert(k.clone(), target);
            }
        }
    }
    if dest.is_empty() {
        return Ok(());
    }
    d.traverse_objects(|obj| {
        if let Ok(k) = obj.as_dict_mut() {
            let key = if k.get(b"S").and_then(Object::as_name).ok() == Some(b"GoTo") {
                b"D".as_slice()
            } else {
                b"Dest"
            };
            if let Ok(v) = k.get_mut(key)
                && let Ok(name) = v.as_str().or_else(|_| v.as_name())
                && let Some(target) = dest.get(name)
            {
                *v = target.clone();
            }
        }
    });
    Ok(())
}
fn link(doc: &mut Document, root: ObjectId, items: &[ObjectId], closed: bool) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    for (n, id) in items.iter().enumerate() {
        let row = doc.get_object_mut(*id)?.as_dict_mut()?;
        row.set("Parent", root);
        if n > 0 {
            row.set("Prev", items[n - 1]);
        } else {
            row.remove(b"Prev");
        }
        if n + 1 < items.len() {
            row.set("Next", items[n + 1]);
        } else {
            row.remove(b"Next");
        }
    }
    let parent = doc.get_object_mut(root)?.as_dict_mut()?;
    parent.set("First", items[0]);
    parent.set("Last", *items.last().unwrap());
    parent.set("Count", items.len() as i64 * if closed { -1 } else { 1 });
    Ok(())
}
pub fn merge(parts: &[(PathBuf, String)], out: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let outlines = doc.add_object(dictionary! {"Type"=>"Outlines"});
    let mut anchors = vec![];
    let mut roots = vec![];
    let mut count = 0;
    let mut fields = vec![];
    let mut form = Dictionary::new();
    let mut field_names = HashSet::new();
    let mut next_suffix = BTreeMap::new();
    let mut remaining_bytes = MAX_BYTES;
    for (idx, (p, title)) in parts.iter().enumerate() {
        check(cancel)?;
        remaining_bytes = remaining_bytes
            .checked_sub(fs::metadata(p)?.len())
            .context(LIMIT)?;
        let mut part = open(p)?;
        ensure!(
            doc.objects.len() + part.objects.len() + 2 <= MAX_OBJECTS,
            LIMIT
        );
        count += part.page_iter().count();
        ensure!(count <= MAX_PAGES, LIMIT);
        check(cancel)?;
        part.renumber_objects_with(doc.max_id + 1);
        resolve_destinations(&mut part)?;
        let catalog = part.catalog()?;
        let root = catalog.get(b"Pages")?.as_reference()?;
        roots.push(Object::Reference(root));
        let first = part
            .page_iter()
            .next()
            .context("The document has no printable pages.")?;
        let mut children = vec![];
        let mut next = sub(&part, catalog, b"Outlines")
            .and_then(|d| d.get(b"First").ok())
            .and_then(|x| x.as_reference().ok());
        let mut seen = HashSet::new();
        while let Some(row) = next {
            if !seen.insert(row) {
                break;
            }
            let Ok(node) = part.get_object(row).and_then(Object::as_dict) else {
                break;
            };
            children.push(row);
            next = node.get(b"Next").ok().and_then(|x| x.as_reference().ok());
        }
        let mut local = vec![];
        if let Some(dict) = sub(&part, catalog, b"AcroForm") {
            for key in ["DR", "DA", "Q", "NeedAppearances"] {
                if !form.has(key.as_bytes())
                    && let Ok(v) = dict.get(key.as_bytes())
                {
                    form.set(key, v.clone())
                }
            }
            if let Ok(arr) = dict.get_deref(b"Fields", &part).and_then(Object::as_array) {
                local = arr.clone()
            }
        }
        for field in &mut local {
            let value = if let Ok(id) = field.as_reference() {
                part.get_object_mut(id)?
            } else {
                field
            };
            if let Ok(f) = value.as_dict_mut()
                && let Ok(t) = f.get(b"T").and_then(lopdf::decode_text_string)
            {
                ensure!(t.len() <= 4096, LIMIT);
                if !field_names.insert(t.clone()) {
                    let n = next_suffix.entry(t.clone()).or_insert(idx + 1);
                    *n = (*n).max(idx + 1);
                    loop {
                        let key = format!("{t}_{n}");
                        *n += 1;
                        if field_names.insert(key.clone()) {
                            f.set("T", text_string(&key));
                            break;
                        }
                    }
                }
            }
        }
        fields.extend(local);
        part.get_object_mut(root)?
            .as_dict_mut()?
            .set("Parent", pages);
        doc.max_id = part.max_id;
        doc.objects.extend(part.objects);
        if !title.is_empty() {
            let anchor = doc.add_object(
                dictionary! {"Title"=>text_string(title),"Dest"=>vec![first.into(),"Fit".into()]},
            );
            link(&mut doc, anchor, &children, true)?;
            anchors.push(anchor);
        } else {
            anchors.extend(children)
        }
    }
    check(cancel)?;
    ensure!(count > 0, "The document has no printable pages.");
    doc.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>roots,"Count"=>count as i64}.into(),
    );
    let mut catalog = dictionary! {"Type"=>"Catalog","Pages"=>pages};
    if !anchors.is_empty() {
        link(&mut doc, outlines, &anchors, false)?;
        catalog.set("Outlines", outlines);
    }
    if !fields.is_empty() {
        form.set("Fields", fields);
        catalog.set("AcroForm", doc.add_object(form))
    }
    let cat = doc.add_object(catalog);
    doc.trailer.set("Root", cat);
    doc.prune_objects();
    check(cancel)?;
    doc.save(out)?;
    check(cancel)
}
