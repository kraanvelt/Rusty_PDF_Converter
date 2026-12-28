use super::*;
use lopdf::{Object, Stream, dictionary};
use std::{collections::BTreeMap, io::Read};

const TEXT: &str = "BT /F1 10 Tf 8 56 Td (A <tag> & B) Tj 0 -12 Td [(Two) -230 (words)] TJ ET";
const DRAWING: &str = "1 0 0 rg 0 0 144 72 re f";

fn sample(dir: &Path, pages: &[&str]) -> Result<PathBuf> {
    let mut doc = lopdf::Document::with_version("1.4");
    let tree = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding"
    });
    let mut kids = Vec::<Object>::new();
    for &ops in pages {
        let stream = doc.add_object(Stream::new(dictionary! {}, ops.as_bytes().to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => stream,
            "Resources" => dictionary! {"Font" => dictionary! {"F1" => font}},
            "MediaBox" => vec![0.into(), 0.into(), 144.into(), 72.into()]
        });
        kids.push(page.into());
    }
    doc.objects.insert(
        tree,
        dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => pages.len() as i64
        }
        .into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let path = dir.join("A & B.pdf");
    doc.save(&path)?;
    Ok(path)
}

#[test]
fn editable_text_is_escaped_and_preserves_page_order() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let input = sample(folder, &[TEXT, DRAWING, "BT /F1 10 Tf (End) Tj ET"])?;
    let cancel = AtomicBool::new(false);
    let original = folder.join("A & B.txt");
    fs::write(&original, "keep")?;
    let txt = convert(&input, folder, "txt", &cancel)?;
    assert_eq!(txt, folder.join("A & B (1).txt"));
    assert_eq!(fs::read_to_string(original)?, "keep");
    assert_eq!(
        fs::read_to_string(txt)?,
        "A <tag> & B\nTwo words\n\x0c\n\n\x0c\nEnd"
    );
    let html = fs::read_to_string(convert(&input, folder, "html", &cancel)?)?;
    assert!(html.contains("<title>A &amp; B</title>"));
    assert!(html.contains("A &lt;tag&gt; &amp; B"));
    assert_eq!(html.matches("<section ").count(), 3);
    Ok(())
}

#[test]
fn scan_only_text_failure_and_cancellation_leave_no_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let input = sample(tmp.path(), &[DRAWING])?;
    let folder = tmp.path().join("out");
    let e = convert(&input, &folder, "txt", &AtomicBool::new(false)).unwrap_err();
    assert_eq!(e.to_string(), "This PDF has no extractable text.");
    let output = convert(&input, tmp.path(), "html", &AtomicBool::new(false))?;
    let markup = fs::read_to_string(output)?;
    assert!(markup.contains("data:image/jpeg;base64,") && !markup.contains("<text "));
    for format in ["docx", "pptx", "pptx-image", "png", "jpg", "txt", "html"] {
        let e = convert(&input, &folder, format, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(e.to_string(), "Cancelled");
    }
    assert_eq!(fs::read_dir(folder)?.count(), 0);
    Ok(())
}

#[test]
fn images_are_ordered_and_existing_albums_untouched() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let input = sample(folder, &[TEXT, DRAWING])?;
    let cancel = AtomicBool::new(false);
    let album = folder.join("A & B (PNG)");
    fs::create_dir(&album)?;
    fs::write(album.join("001.png"), "keep")?;
    let out = convert(&input, folder, "png", &cancel)?;
    assert_eq!(out, folder.join("A & B (PNG) (1)"));
    assert_eq!(fs::read_to_string(album.join("001.png"))?, "keep");
    assert_eq!(image::image_dimensions(out.join("001.png"))?, (384, 192));
    let red = image::open(out.join("002.png"))?.into_rgb8();
    assert_eq!(red.get_pixel(99, 60).0, [255, 0, 0]);
    let single = sample(folder, &[DRAWING])?;
    let jpg = convert(&single, folder, "jpg", &cancel)?;
    assert_eq!(jpg, folder.join("A & B.jpg"));
    assert_eq!(image::image_dimensions(jpg)?, (384, 192));
    Ok(())
}

fn office_parts(file: &Path) -> Result<BTreeMap<String, String>> {
    let mut archive = zip::ZipArchive::new(File::open(file)?)?;
    let mut parts = BTreeMap::new();
    for i in 0..archive.len() {
        let mut item = archive.by_index(i)?;
        let mut content = String::new();
        if item.name()?.ends_with(".png") {
            let mut bytes = Vec::new();
            item.read_to_end(&mut bytes)?;
            assert!(image::load_from_memory(&bytes)?.width() > 0);
        } else if item.name()?.ends_with(".jpg") {
            let mut bytes = Vec::new();
            item.read_to_end(&mut bytes)?;
            assert_eq!(image::load_from_memory(&bytes)?.width(), 384);
        } else {
            item.read_to_string(&mut content)?;
            roxmltree::Document::parse(&content)?;
        }
        parts.insert(item.name()?.into_owned(), content);
    }
    assert!(parts.contains_key("_rels/.rels") && parts.contains_key("[Content_Types].xml"));
    Ok(parts)
}

#[test]
fn word_and_editable_slides_keep_text_and_fall_back_on_scans() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let input = sample(folder, &[TEXT, DRAWING])?;
    let cancel = AtomicBool::new(false);
    let word = office_parts(&convert(&input, folder, "docx", &cancel)?)?;
    let body = &word["word/document.xml"];
    assert!(body.contains("A &lt;tag&gt; &amp; B"));
    assert_eq!(body.matches("<w:sectPr>").count(), 2);
    assert!(body.contains("r:embed=\"rId2\""));
    assert!(!word.contains_key("word/media/page1.jpg"));
    assert!(word.contains_key("word/media/page2.jpg"));
    let slides = office_parts(&convert(&input, folder, "pptx", &cancel)?)?;
    assert!(!slides.contains_key("ppt/media/page1.jpg"));
    let first = &slides["ppt/slides/slide1.xml"];
    assert!(first.contains("A &lt;tag&gt; &amp; B"));
    assert_eq!(first.matches("<p:sp>").count(), 2);
    assert!(!first.contains("<p:pic>"));
    assert!(!slides["ppt/slides/_rels/slide1.xml.rels"].contains("/image"));
    assert!(slides.contains_key("ppt/media/page2.jpg"));
    assert!(slides["ppt/slides/_rels/slide2.xml.rels"].contains("../media/page2.jpg"));
    let second = &slides["ppt/slides/slide2.xml"];
    assert!(!second.contains("<a:t>") && second.contains("<p:pic>"));
    Ok(())
}

#[test]
fn rendering_limits_cover_large_and_extreme_pages() -> Result<()> {
    assert_eq!(width((96., 72.))?, 192);
    assert!(width((10_000., 10_000.))?.pow(2) <= 20_000_000);
    assert_eq!(width((25_000., 500.))?, 8192);
    assert!(width((1., 100_000.)).is_err());
    assert!(width((f64::NAN, 70.)).is_err());
    Ok(())
}

#[test]
fn mixed_page_keeps_coloured_text_and_art_without_duplicating_glyphs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let src = sample(
        folder,
        &["0.1 0.2 0.3 rg 0 0 144 72 re f 1 1 1 rg BT /F1 12 Tf 12 40 Td (Mixed) Tj ET"],
    )?;
    let stop = AtomicBool::new(false);
    let doc = open(&src)?;
    let mut layout = layout::Layout::new(&src, &doc, &stop)?;
    let mut pages = Vec::new();
    layout.visit(&src, &stop, |_, page| {
        pages.push(page);
        Ok(())
    })?;
    let page = &pages[0];
    assert_eq!(page.lines.len(), 1);
    let line = &page.lines[0];
    assert_eq!(
        (line.text.as_str(), line.x, line.y, line.size, line.color),
        ("Mixed", 12., 32., 12., 0xffffff)
    );
    let bg = image::load_from_memory(page.background.as_ref().unwrap())?.to_rgb8();
    assert!(bg.pixels().all(|p| p.0[0] < 35));
    let word = office_parts(&convert(&src, folder, "docx", &stop)?)?;
    assert!(word.contains_key("word/media/page1.jpg"));
    let xml = &word["word/document.xml"];
    assert!(xml.contains("Mixed") && xml.contains("txbxContent") && xml.contains("FFFFFF"));
    let html = fs::read_to_string(convert(&src, folder, "html", &stop)?)?;
    assert!(
        html.contains("data:image/jpeg;base64,")
            && html.contains(r##"fill="#ffffff""##)
            && html.contains(">Mixed</text>")
    );
    Ok(())
}

#[test]
fn later_covers_clipping_and_invisible_render_modes_use_visible_page_only() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let src = sample(
        folder.path(),
        &[
            "BT /F1 12 Tf 12 40 Td (Private) Tj ET 0 0 0 rg 32 30 50 30 re f",
            "q 0 0 20 10 re W n BT /F1 12 Tf 12 40 Td (Private) Tj ET Q",
            "BT /F1 12 Tf 3 Tr 12 40 Td (Private) Tj ET",
            "1 g BT /F1 12 Tf 12 40 Td (Private) Tj ET",
        ],
    )?;
    let stop = AtomicBool::new(false);
    let html = fs::read_to_string(convert(&src, folder.path(), "html", &stop)?)?;
    assert!(!html.contains("Private"));
    assert_eq!(html.matches("<img ").count(), 4);
    let word = office_parts(&convert(&src, folder.path(), "docx", &stop)?)?;
    let body = &word["word/document.xml"];
    assert!(!body.contains("Private"));
    assert_eq!(body.matches("r:embed=").count(), 4);
    let deck = office_parts(&convert(&src, folder.path(), "pptx", &stop)?)?;
    assert!(
        !deck
            .values()
            .any(|part| part.contains("Private") || part.contains("<a:t>"))
    );
    for n in 1..=4 {
        assert!(deck[&format!("ppt/slides/slide{n}.xml")].contains("<p:pic>"));
    }
    Ok(())
}

#[test]
fn repeated_art_keeps_distinct_editable_text_and_unique_drawing_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let first = "1 0 0 rg 0 0 144 72 re f 1 1 1 rg BT /F1 12 Tf 12 40 Td (First) Tj ET";
    let second = first.replace("First", "Second");
    let third = first
        .replace("First", "Third")
        .replace("1 0 0 rg", "0 0 1 rg");
    let input = sample(folder, &[first, &second, &third])?;
    let stop = AtomicBool::new(false);
    let markup = fs::read_to_string(convert(&input, folder, "html", &stop)?)?;
    assert_eq!(markup.matches("data:image/jpeg;base64,").count(), 2);
    assert_eq!(markup.matches(r##"<use href="#a1"/>"##).count(), 1);
    assert_eq!(markup.matches("<text ").count(), 3);
    let word = office_parts(&convert(&input, folder, "docx", &stop)?)?;
    let xml = &word["word/document.xml"];
    assert!(word.contains_key("word/media/page1.jpg"));
    assert!(!word.contains_key("word/media/page2.jpg"));
    assert!(word.contains_key("word/media/page3.jpg"));
    assert_eq!(xml.matches(r#"r:embed="rId1""#).count(), 2);
    for id in 1..=6 {
        assert_eq!(xml.matches(&format!(r#"<wp:docPr id="{id}""#)).count(), 1);
    }
    for expected in ["First", "Second", "Third"] {
        assert_eq!(xml.matches(expected).count(), 1);
        assert_eq!(markup.matches(expected).count(), 1);
    }
    Ok(())
}

#[test]
fn equal_drawing_commands_with_different_resources_cannot_share_artwork() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let ops = "1 0 0 rg 0 0 144 72 re f 1 1 1 rg BT /F1 12 Tf 12 40 Td (Content) Tj ET";
    let src = sample(folder, &[ops, ops])?;
    let mut pdf = lopdf::Document::load(&src)?;
    let page = pdf.page_iter().nth(1).unwrap();
    let resources = pdf
        .get_object_mut(page)?
        .as_dict_mut()?
        .get_mut(b"Resources")?
        .as_dict_mut()?;
    resources.set("ProcSet", vec![Object::Name(b"PDF".to_vec())]);
    pdf.save(&src)?;
    let stop = AtomicBool::new(false);
    let html = fs::read_to_string(convert(&src, folder, "html", &stop)?)?;
    assert_eq!(html.matches("data:image/jpeg;base64,").count(), 2);
    assert_eq!(html.matches("<text ").count(), 2);
    Ok(())
}

#[test]
fn picture_slides_share_only_identical_images_and_match_the_jpeg_export() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let a = "0.16 0.3 0.8 rg 0 0 144 72 re f 1 g BT /F1 12 Tf 12 32 Td (Chart 1) Tj ET";
    let b = a.replace("Chart 1", "Chart 2");
    let input = sample(folder, &[a, &b, a])?;
    let stop = AtomicBool::new(false);
    let album = convert(&input, folder, "jpg", &stop)?;
    let deck = convert(&input, folder, "pptx-image", &stop)?;
    assert_eq!(deck.extension().unwrap(), "pptx");
    let parts = office_parts(&deck)?;
    assert_eq!(parts.keys().filter(|p| p.ends_with(".jpg")).count(), 2);
    assert_eq!(
        parts["ppt/presentation.xml"].matches("<p:sldId ").count(),
        3
    );
    let mut zip = zip::ZipArchive::new(File::open(deck)?)?;
    for (slide, picture) in [(1, 1), (2, 2), (3, 1)] {
        let rels = &parts[&format!("ppt/slides/_rels/slide{slide}.xml.rels")];
        assert!(rels.contains(&format!("../media/page{picture}.jpg")));
        let mut entry = zip.by_name(&format!("ppt/media/page{picture}.jpg"))?;
        assert_eq!(entry.compression(), zip::CompressionMethod::Deflated);
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        let current = image::load_from_memory(&bytes)?.into_rgb8();
        let reference = image::open(album.join(format!("{slide:03}.jpg")))?.into_rgb8();
        assert!(
            current == reference,
            "slide {slide} changed after compression"
        );
    }
    Ok(())
}

#[test]
fn landscape_and_portrait_slides_preserve_fit_and_centering() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let input = sample(folder, &[DRAWING, DRAWING])?;
    let mut pdf = lopdf::Document::load(&input)?;
    let second = pdf.page_iter().nth(1).unwrap();
    pdf.get_object_mut(second)?.as_dict_mut()?.set(
        "MediaBox",
        vec![Object::from(0), 0.into(), 72.into(), 144.into()],
    );
    pdf.save(&input)?;
    let deck = convert(&input, folder, "pptx", &AtomicBool::new(false))?;
    let mut zip = zip::ZipArchive::new(File::open(deck)?)?;
    let mut xml = String::new();
    zip.by_name("ppt/slides/slide2.xml")?
        .read_to_string(&mut xml)?;
    assert!(xml.contains(r#"<a:off x="4572000" y="0"/><a:ext cx="3048000" cy="6096000"/>"#));
    assert!(zip.by_name("ppt/media/page2.jpg").is_ok());
    Ok(())
}

#[test]
fn editable_slides_share_art_but_keep_independent_labels_and_aliases() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let label = "0 0 1 rg 0 0 144 72 re f 1 g BT /F1 12 Tf 12 32 Td (Chart 1) Tj ET";
    let other = label.replace("Chart 1", "Chart 2");
    // The bare rectangle and stripped label pages render the same blue.
    // Slide 3 shares slide 2's stream, which already reused slide 1's JPEG.
    let input = sample(folder, &["0 0 1 rg 0 0 144 72 re f", label, &other])?;
    let stop = AtomicBool::new(false);
    let deck = convert(&input, folder, "pptx", &stop)?;
    let parts = office_parts(&deck)?;
    assert_eq!(
        parts.keys().filter(|path| path.ends_with(".jpg")).count(),
        1
    );
    let mut archive = zip::ZipArchive::new(File::open(&deck)?)?;
    let mut bytes = Vec::new();
    archive
        .by_name("ppt/media/page1.jpg")?
        .read_to_end(&mut bytes)?;
    let image = image::load_from_memory(&bytes)?.into_rgb8();
    assert!(
        image
            .pixels()
            .all(|p| p.0[0] < 8 && p.0[1] < 8 && p.0[2] > 246)
    );
    for n in 2..=3 {
        let slide = &parts[&format!("ppt/slides/slide{n}.xml")];
        assert!(slide.contains(&format!("<a:t>Chart {}</a:t>", n - 1)));
        assert_eq!(slide.matches("<p:sp>").count(), 1);
        assert!(slide.contains(r#"txBox="1""#));
        assert!(slide.contains(r#"<a:srgbClr val="FFFFFF"/>"#));
        assert!(slide.find("<p:pic>") < slide.find("<p:sp>"));
        assert!(
            parts[&format!("ppt/slides/_rels/slide{n}.xml.rels")].contains("../media/page1.jpg")
        );
    }
    Ok(())
}
#[test]
fn both_office_writers_emit_real_cells_and_independent_reusable_pictures() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let ops = "q 36 0 0 18 9 51 cm /Photo Do Q q 36 0 0 18 99 51 cm /Photo Do Q
    0.75 w 0.1 0.2 0.3 RG 8 4 m 136 4 l 8 24 m 136 24 l 8 44 m 136 44 l
    8 4 m 8 44 l 72 4 m 72 44 l 136 4 m 136 44 l S
    BT /F1 9 Tf 12 32 Td (A & B) Tj 64 0 Td (Water) Tj -64 -20 Td (Jetty) Tj 64 0 Td (Blue) Tj ET";
    let input = with_photos(folder, &[ops, ops])?;
    let stop = AtomicBool::new(false);
    for (format, main, table, cell, picture, count) in [
        (
            "docx",
            "word/document.xml",
            "<w:tbl>",
            "<w:tc>",
            "<pic:pic>",
            2,
        ),
        (
            "pptx",
            "ppt/slides/slide1.xml",
            "<a:tbl>",
            "<a:tc>",
            "<p:pic>",
            1,
        ),
    ] {
        let parts = office_parts(&convert(&input, folder, format, &stop)?)?;
        let xml = &parts[main];
        assert_eq!(xml.matches(table).count(), count);
        assert_eq!(xml.matches(cell).count(), count * 4);
        assert_eq!(xml.matches(picture).count(), count * 2);
        assert_eq!(xml.matches("A &amp; B").count(), count);
        assert!(parts.keys().all(|n| !n.ends_with(".jpg")));
        // Different positions can have different antialiased edge pixels.
        // Repeated pages must still refer to the exact same media.
        let count_images = parts.keys().filter(|n| n.ends_with(".png")).count();
        assert!((1..=2).contains(&count_images));
        assert!(parts["[Content_Types].xml"].contains("image/png"));
        if format == "pptx" {
            assert_eq!(parts["ppt/slides/slide2.xml"].matches("<p:pic>").count(), 2);
            let links = &parts["ppt/slides/_rels/slide2.xml.rels"];
            assert_eq!(links.matches(".png").count(), 2);
            assert_eq!(links, &parts["ppt/slides/_rels/slide1.xml.rels"]);
        } else {
            let file = roxmltree::Document::parse(xml)?;
            let ids: Vec<_> = file
                .descendants()
                .filter(|n| n.tag_name().name() == "blip")
                .map(|n| {
                    n.attributes()
                        .find(|a| a.name() == "embed")
                        .unwrap()
                        .value()
                })
                .collect();
            assert_eq!(ids.len(), 4);
            assert_eq!(ids[..2], ids[2..]);
        }
    }
    let html = fs::read_to_string(convert(&input, folder, "html", &stop)?)?;
    assert!(html.contains("data:image/jpeg;base64,") && html.contains("Jetty"));
    Ok(())
}

fn with_photos(dir: &Path, pages: &[&str]) -> Result<PathBuf> {
    let path = sample(dir, pages)?;
    let mut pdf = lopdf::Document::load(&path)?;
    let image = pdf.add_object(Stream::new(
        dictionary! {
            "Type"=>"XObject","Subtype"=>"Image","Width"=>2,"Height"=>2,
            "ColorSpace"=>"DeviceRGB","BitsPerComponent"=>8
        },
        [0, 150, 50].repeat(4),
    ));
    for id in pdf.get_pages().values() {
        pdf.get_object_mut(*id)?
            .as_dict_mut()?
            .get_mut(b"Resources")?
            .as_dict_mut()?
            .set("XObject", dictionary! {"Photo"=>image});
    }
    pdf.save(&path)?;
    Ok(path)
}

#[test]
fn overlapping_covered_or_clipped_images_are_never_detached() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let src = with_photos(
        folder,
        &[
            "q 96 0 0 40 8 6 cm /Photo Do Q 0 g 16 8 72 18 re f BT /F1 9 Tf 10 55 Td (One) Tj ET",
            "q 16 12 64 28 re W n 96 0 0 40 8 6 cm /Photo Do Q BT /F1 9 Tf 10 55 Td (Two) Tj ET",
            "q 96 0 0 40 8 6 cm /Photo Do Q q 30 0 0 20 2 3 cm /Photo Do Q BT /F1 9 Tf 10 55 Td (Three) Tj ET",
        ],
    )?;
    for fmt in ["docx", "pptx"] {
        let parts = office_parts(&convert(&src, folder, fmt, &AtomicBool::new(false))?)?;
        assert!(parts.keys().all(|n| !n.contains("/media/picture")));
        assert_eq!(parts.keys().filter(|n| n.ends_with(".jpg")).count(), 3);
    }
    Ok(())
}
