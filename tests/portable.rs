//! Public Windows CLI smoke tests. Every input is generated locally.
//! No installed office suite, browser, Python environment or network is needed.
#![cfg(windows)]

use anyhow::{Context, Result};
use image::{Rgb, RgbImage};
use lopdf::{Document, Stream};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

// Give each test a private conversion workspace as well as private outputs.
// CLI reports are intentional here: a windowed Windows binary has no console.
fn run(dir: &Path, args: &[&str], code: i32) -> Result<()> {
    let scratch = dir.join("scratch");
    fs::create_dir_all(&scratch)?;
    let output = Command::new(env!("CARGO_BIN_EXE_rusty-pdf-converter"))
        .current_dir(dir)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .arg("--convert")
        .args(args)
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(code),
        "Arguments: {args:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        fs::read_dir(&scratch)?.next().is_none(),
        "Conversion left temporary files behind"
    );
    Ok(())
}

fn picture(path: &Path, w: u32, h: u32) -> Result<Vec<u8>> {
    RgbImage::from_fn(w, h, |x, y| {
        Rgb([x as u8, y as u8, ((x * 11) ^ (y * 17)) as u8])
    })
    .save(path)?;
    Ok(fs::read(path)?)
}

// Follow each page's resource references, including after a merge. Object IDs
// and compression choices may differ between builds.
fn images(doc: &Document) -> Result<Vec<&Stream>> {
    doc.page_iter()
        .map(|id| {
            let page = doc.get_object(id)?.as_dict()?;
            let resources = page.get_deref(b"Resources", doc)?.as_dict()?;
            let objects = resources.get_deref(b"XObject", doc)?.as_dict()?;
            let (_, image) = objects.iter().next().context("Page has no image")?;
            let stream = doc.dereference(image)?.1.as_stream()?;
            assert_eq!(stream.dict.get(b"Subtype")?.as_name()?, b"Image");
            assert!(!stream.content.is_empty());
            Ok(stream)
        })
        .collect()
}

fn dimensions(image: &Stream) -> Result<(i64, i64)> {
    Ok((
        image.dict.get(b"Width")?.as_i64()?,
        image.dict.get(b"Height")?.as_i64()?,
    ))
}

fn no_output(path: &Path) -> Result<()> {
    if path.exists() {
        assert!(
            fs::read_dir(path)?.next().is_none(),
            "Unexpected output in {}",
            path.display()
        );
    }
    Ok(())
}

#[test]
fn png_and_jpeg_round_trip_at_each_quality() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let png = picture(&root.join("diagram.png"), 140, 81)?;
    let jpeg = picture(&root.join("Tõnu 1.jpg"), 71, 133)?;
    for quality in ["high", "max", "small"] {
        let log = format!("{quality}.log");
        run(
            root,
            &[
                "--quality",
                quality,
                "-o",
                quality,
                "--log",
                &log,
                "diagram.png",
                "Tõnu 1.jpg",
            ],
            0,
        )?;
        let report = fs::read_to_string(root.join(&log))?;
        assert_eq!(
            report.lines().filter(|s| s.starts_with("OK\t")).count(),
            2,
            "{report}"
        );
        let output = root.join(quality);
        let chart = Document::load(output.join("diagram.pdf"))?;
        let photo = Document::load(output.join("Tõnu 1.pdf"))?;
        let chart_images = images(&chart)?;
        let photo_images = images(&photo)?;
        assert_eq!(chart_images.len(), 1);
        assert_eq!(photo_images.len(), 1);
        assert_eq!(dimensions(chart_images[0])?, (140, 81));
        assert_eq!(dimensions(photo_images[0])?, (71, 133));
        if quality != "small" {
            assert_eq!(
                photo_images[0].content.as_slice(),
                jpeg.as_slice(),
                "Unexpected JPEG recompression"
            );
        }
        assert_eq!(fs::read(root.join("diagram.png"))?, png);
        assert_eq!(fs::read(root.join("Tõnu 1.jpg"))?, jpeg);
    }
    Ok(())
}

#[test]
fn empty_corrupt_and_truncated_inputs_are_reported_without_output() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    fs::write(root.join("empty.png"), b"")?;
    fs::write(root.join("bad.png"), b"not a picture")?;
    let jpg = root.join("truncated.jpg");
    let original = picture(&jpg, 400, 240)?;
    let short = &original[..original.len() / 2];
    fs::write(&jpg, short)?;
    let files = ["empty.png", "bad.png", "truncated.jpg"];
    run(
        root,
        &[
            "-o",
            "out",
            "--log",
            "errors.log",
            files[0],
            files[1],
            files[2],
        ],
        1,
    )?;
    let report = fs::read_to_string(root.join("errors.log"))?;
    for name in files {
        assert!(
            report
                .lines()
                .any(|line| line.starts_with("FAILED\t") && line.contains(name)),
            "{report}"
        );
    }
    assert_eq!(fs::read(jpg)?, short);
    no_output(&root.join("out"))
}

#[test]
fn log_cannot_overwrite_an_input_a_previous_report_or_a_pdf() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let input = picture(&root.join("original.png"), 48, 30)?;
    fs::write(root.join("existing.log"), b"previous log")?;
    fs::write(root.join("existing.pdf"), b"previous PDF")?;
    for name in [
        "original.png",
        "existing.log",
        "report.cmd",
        "report.js",
        "existing.pdf",
        "out/new.PDF",
    ] {
        run(
            root,
            &[
                "-o",
                "out",
                "--combine",
                "new",
                "--log",
                name,
                "original.png",
            ],
            2,
        )?;
        assert_eq!(fs::read(root.join("original.png"))?, input);
        assert_eq!(fs::read(root.join("existing.log"))?, b"previous log");
        assert_eq!(fs::read(root.join("existing.pdf"))?, b"previous PDF");
        no_output(&root.join("out"))?;
    }
    Ok(())
}

#[test]
fn pre_cancelled_combination_cannot_publish_even_when_partial_output_allowed() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    picture(&root.join("one.png"), 52, 76)?;
    picture(&root.join("two.png"), 85, 26)?;
    fs::write(root.join("cancel.flag"), b"")?;
    run(
        root,
        &[
            "--cancel-file",
            "cancel.flag",
            "--allow-partial",
            "--combine",
            "combined",
            "--log",
            "cancel.log",
            "-o",
            "out",
            "one.png",
            "two.png",
        ],
        1,
    )?;
    assert_eq!(
        fs::read_to_string(root.join("cancel.log"))?.trim(),
        "Cancelled"
    );
    no_output(&root.join("out"))
}

#[test]
fn incomplete_merge_requires_opt_in_and_always_reports_the_missing_part() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    picture(&root.join("valid.png"), 42, 29)?;
    fs::write(root.join("corrupt.jpg"), b"invalid JPEG")?;
    for bad in ["corrupt.jpg", "absent.png"] {
        let log = format!("{bad}.log");
        run(
            root,
            &[
                "--combine",
                "all",
                "-o",
                "out",
                "--log",
                &log,
                "valid.png",
                bad,
            ],
            1,
        )?;
        let report = fs::read_to_string(root.join(log))?;
        assert!(
            report
                .lines()
                .any(|s| s.starts_with("FAILED\t") && s.contains(bad)),
            "{report}"
        );
        assert!(!report.contains("COMBINED\t"), "{report}");
        no_output(&root.join("out"))?;
    }
    // Explicitly saving the successful part still signals the failed input.
    run(
        root,
        &[
            "--allow-partial",
            "--combine",
            "partial",
            "-o",
            "out",
            "--log",
            "partial.log",
            "valid.png",
            "corrupt.jpg",
        ],
        1,
    )?;
    let report = fs::read_to_string(root.join("partial.log"))?;
    assert!(
        report.contains("COMBINED\t")
            && report.contains("FAILED\t")
            && report.contains("corrupt.jpg"),
        "{report}"
    );
    let pdf = Document::load(root.join("out/partial.pdf"))?;
    let parts = images(&pdf)?;
    assert_eq!(parts.len(), 1);
    assert_eq!(dimensions(parts[0])?, (42, 29));
    Ok(())
}

#[test]
fn two_image_merge_preserves_argument_order_and_existing_output() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let jpeg = picture(&root.join("z.jpg"), 128, 53)?;
    picture(&root.join("a.png"), 40, 87)?;
    fs::write(root.join("album.pdf"), b"keep me")?;
    run(
        root,
        &[
            "--combine",
            "album.pdf",
            "--log",
            "merge.log",
            "z.jpg",
            "a.png",
        ],
        0,
    )?;
    let report = fs::read_to_string(root.join("merge.log"))?;
    assert!(
        report
            .lines()
            .any(|s| s.starts_with("COMBINED\t") && s.ends_with("album (1).pdf")),
        "{report}"
    );
    assert_eq!(fs::read(root.join("album.pdf"))?, b"keep me");
    let merged = Document::load(root.join("album (1).pdf"))?;
    let parts = images(&merged)?;
    assert_eq!(parts.len(), 2);
    assert_eq!(dimensions(parts[0])?, (128, 53));
    assert_eq!(dimensions(parts[1])?, (40, 87));
    assert_eq!(parts[0].content.as_slice(), jpeg.as_slice());
    assert!(!root.join("z.pdf").exists() && !root.join("a.pdf").exists());
    Ok(())
}

#[test]
fn standalone_exe_includes_licence_notices() -> Result<()> {
    let empty = tempdir()?;
    let output = Command::new(env!("CARGO_BIN_EXE_rusty-pdf-converter"))
        .current_dir(empty.path())
        .arg("--licenses")
        .output()?;
    assert!(output.status.success());
    let mut notices = include_bytes!("../LICENSE").to_vec();
    notices.push(b'\n');
    notices.extend_from_slice(include_bytes!("../resources/THIRD-PARTY-NOTICES.txt"));
    assert_eq!(output.stdout.len(), notices.len());
    assert!(output.stdout == notices);
    assert!(fs::read_dir(empty.path())?.next().is_none());
    Ok(())
}
