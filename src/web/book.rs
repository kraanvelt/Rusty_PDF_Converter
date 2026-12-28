//! EPUB resources stay in the archive. Only the current print pages are
//! materialized, with their local styles and media converted to data URLs.
use super::{
    MAX_HTML, Options, POINTS_PER_MM, Result, check, decode, document, paper, print, static_html,
};
use anyhow::{Context, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use regex::{Captures, Regex};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use url::Url;
use zip::ZipArchive;

type Book = ZipArchive<File>;
const BAD: &str = "This e-book is damaged.";
const MISSING: &str = "This e-book is missing a chapter.";
const LARGE: &str = "This e-book is too large.";
const UNREADABLE: &str = "This e-book is damaged or protected.";
const NO_CHAPTERS: &str = "No readable chapters were found in this e-book.";
const RIGHTS: &str = "This e-book is copy-protected (DRM) and can't be converted.";
const MAX_PAGE: usize = MAX_HTML;
const MAX_ENTRY: usize = 32 * 1024 * 1024;
const MAX_BOOK: usize = 512 * 1024 * 1024;
const MAX_METADATA: usize = 4 * 1024 * 1024;
const MAX_CHAPTERS: usize = 1000;

// Every reference consumes budget, including repeated resources and chapters
// read concurrently in separate browser lanes. Reserve before decompression.
fn reserve(budget: &AtomicUsize, bytes: usize) -> Result<()> {
    budget
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            n.checked_sub(bytes)
        })
        .map_err(|_| anyhow::anyhow!(LARGE))?;
    Ok(())
}

fn read(book: &mut Book, name: &str, budget: &AtomicUsize, limit: usize) -> Result<Vec<u8>> {
    let mut entry = book.by_name(name).context(UNREADABLE)?;
    let declared = entry.size();
    ensure!(declared <= limit as u64, "{LARGE}");
    reserve(budget, declared as usize)?;
    let mut contents = Vec::with_capacity(entry.size().min(256 * 1024) as usize);
    (&mut entry)
        .take(declared + 1)
        .read_to_end(&mut contents)
        .context(UNREADABLE)?;
    ensure!(contents.len() == declared as usize, "{BAD}");
    Ok(contents)
}

// URL normalization is scoped to the ZIP index. Never open an archive-supplied
// path on the host, including when an item uses a Windows drive or UNC prefix.
fn resolve(base: &str, href: &str) -> Option<String> {
    if base.len() > 4096
        || href.len() > 4096
        || href.is_empty()
        || href.starts_with(['#', '/', '\\'])
        || href.contains(':')
    {
        return None;
    }
    let mut path = Url::parse("https://book.invalid/").ok()?;
    path.set_path(base);
    let resolved = path.join(href).ok()?;
    if resolved.host_str() != Some("book.invalid") {
        return None;
    }
    let name = percent_decode_str(resolved.path().strip_prefix('/')?)
        .decode_utf8()
        .ok()?;
    (!name.contains([':', '\\', '\0']) && !name.split('/').any(|s| s == ".."))
        .then(|| name.into_owned())
}

fn chapters(book: &mut Book, budget: &AtomicUsize) -> Result<Vec<String>> {
    ensure!(book.len() <= 20_000, "{LARGE}");
    if book.index_for_name("META-INF/rights.xml").is_some() {
        bail!(RIGHTS);
    }
    let mut total = 0u64;
    for i in 0..book.len() {
        let file = book.by_index_raw(i).context(UNREADABLE)?;
        total = total.saturating_add(file.size());
        ensure!(total <= MAX_BOOK as u64, "{LARGE}");
    }
    let container = read(book, "META-INF/container.xml", budget, MAX_METADATA)?;
    let xml = decode(&container);
    let doc = roxmltree::Document::parse_with_options(
        &xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )
    .context(BAD)?;
    let opf = doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .context(BAD)?;
    let package = read(book, opf, budget, MAX_METADATA)?;
    let xml = decode(&package);
    let doc = roxmltree::Document::parse_with_options(
        &xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )
    .context(BAD)?;
    let items: HashMap<_, _> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "item")
        .filter_map(|n| Some((n.attribute("id")?, n.attribute("href")?)))
        .collect();
    let spine = doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
        .context(NO_CHAPTERS)?;
    let mut pages = Vec::new();
    for item in spine
        .children()
        .filter(|n| n.tag_name().name() == "itemref")
    {
        let id = item.attribute("idref").context(MISSING)?;
        let page = resolve(opf, items.get(id).context(MISSING)?).context(MISSING)?;
        ensure!(book.index_for_name(&page).is_some(), "{MISSING}");
        ensure!(pages.len() < MAX_CHAPTERS, "{LARGE}");
        pages.push(page);
    }
    ensure!(!pages.is_empty(), "{NO_CHAPTERS}");
    Ok(pages)
}

fn mime(path: &str) -> Option<&'static str> {
    Some(
        match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jfif" => "image/jpeg",
            "png" => "image/png",
            "bmp" => "image/bmp",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "svg" => "image/svg+xml",
            "avif" => "image/avif",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            "ttf" => "font/ttf",
            "otf" => "font/otf",
            _ => return None,
        },
    )
}

struct Resources<'a> {
    book: &'a mut Book,
    remaining: usize,
    budget: &'a AtomicUsize,
}
impl Resources<'_> {
    fn embed(&mut self, base: &str, href: &str) -> Option<String> {
        if self.remaining == 0 {
            return None;
        }
        let path = resolve(base, &href.replace("&amp;", "&"))?;
        let mime = mime(&path)?;
        let size = self.book.by_name(&path).ok()?.size() as usize;
        let upper = size.saturating_mul(2).saturating_add(100);
        if upper > self.remaining {
            self.remaining = 0;
            return None;
        }
        let bytes = read(self.book, &path, self.budget, MAX_ENTRY)
            .inspect_err(|_| self.remaining = 0)
            .ok()?;
        let data = format!("data:{mime};base64,{}", STANDARD.encode(bytes));
        self.remaining = self.remaining.saturating_sub(data.len());
        Some(data)
    }

    fn css(&mut self, base: &str, source: &str) -> String {
        static URL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"(?i)url\(\s*['"]?([^'")]+)['"]?\s*\)"#).unwrap());
        URL.replace_all(source, |caps: &Captures| {
            self.embed(base, caps[1].trim())
                .map(|data| format!("url('{data}')"))
                .unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned()
    }

    fn page(&mut self, name: &str, opts: &Options) -> Result<String> {
        static LINK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)<link\b[^>]*\bhref\s*=\s*['"]([^'"]+)['"][^>]*>"#).unwrap()
        });
        static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"(?i)(<(?:img|image)\b[^>]*?\s(?:xlink:href|src|href)\s*=\s*)['"]([^'"]+)['"]"#,
            )
            .unwrap()
        });
        let (w, h) = paper(&opts.page_size);
        let mut style = format!(
            r#"@page {{size:{:.2}mm {:.2}mm; margin:18mm}}
           img,svg {{max-width:100% !important;max-height:{:.2}mm;}}
           body {{overflow-wrap:anywhere}}"#,
            w / POINTS_PER_MM,
            h / POINTS_PER_MM,
            h / POINTS_PER_MM - 36.
        );
        let body = if mime(name).is_some_and(|mime| mime.starts_with("image/")) {
            let url = self.embed("root", name).context(BAD)?;
            format!("<img src=\"{url}\">")
        } else {
            let bytes = read(self.book, name, self.budget, MAX_ENTRY)?;
            let source = decode(&bytes);
            for (i, caps) in LINK.captures_iter(&source).enumerate() {
                ensure!(i < 256 && self.remaining > 0, "{LARGE}");
                if let Some(css) = resolve(name, &caps[1])
                    && css.to_ascii_lowercase().ends_with(".css")
                    && self.book.index_for_name(&css).is_some()
                {
                    let raw = read(self.book, &css, self.budget, MAX_METADATA)?;
                    ensure!(self.remaining > raw.len(), "{LARGE}");
                    self.remaining -= raw.len();
                    style.push('\n');
                    style.push_str(&self.css(&css, &decode(&raw)).replace('<', r"\3c "));
                    ensure!(style.len() <= MAX_PAGE, "{LARGE}");
                }
            }
            let html = self.css(name, &source);
            IMAGE
                .replace_all(&html, |caps: &Captures| {
                    self.embed(name, &caps[2])
                        .map(|data| format!("{}\"{data}\"", &caps[1]))
                        .unwrap_or_else(|| caps[0].to_string())
                })
                .into_owned()
        };
        ensure!(
            self.remaining > 0 && body.len() + style.len() <= MAX_PAGE,
            "{LARGE}"
        );
        // Preserve the chapter's own headings for the PDF navigation tree.
        let filtered = static_html::fragment(&body, &static_html::Images::new())?;
        Ok(document(name, &filtered, &style))
    }
}

pub(super) fn convert(
    src: &Path,
    out: &Path,
    work: &Path,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<()> {
    let input = File::open(src)?;
    ensure!(input.metadata()?.len() <= MAX_BOOK as u64, "{LARGE}");
    let budget = AtomicUsize::new(MAX_BOOK);
    let mut index = Book::new(input).context(UNREADABLE)?;
    let chapters = chapters(&mut index, &budget)?;
    drop(index);
    let parts: Vec<(PathBuf, String)> = (0..chapters.len())
        .map(|i| (work.join(format!("chapter-{i}.pdf")), String::new()))
        .collect();
    let failed = AtomicBool::new(false);
    let lane = |k: usize| -> Result<()> {
        let dir = work.join(format!("reader-{k}"));
        fs::create_dir(&dir)?;
        let page = dir.join("chapter.html");
        let mut book = Book::new(File::open(src)?).context(UNREADABLE)?;
        for i in (k..parts.len()).step_by(2) {
            check(cancel)?;
            if failed.load(Ordering::Relaxed) {
                break;
            }
            let mut resources = Resources {
                book: &mut book,
                remaining: MAX_PAGE,
                budget: &budget,
            };
            fs::write(&page, resources.page(&chapters[i], opts)?)?;
            print(&page, &parts[i].0, &dir, cancel)?;
        }
        Ok(())
    };
    std::thread::scope(|scope| -> Result<()> {
        let other = (parts.len() > 1).then(|| {
            scope.spawn(|| lane(1).inspect_err(|_| failed.store(true, Ordering::Relaxed)))
        });
        let first = lane(0).inspect_err(|_| failed.store(true, Ordering::Relaxed));
        if let Some(task) = other {
            task.join().map_err(|_| anyhow::anyhow!(BAD))??;
        }
        first
    })?;
    check(cancel)?;
    crate::isolate::merge(&parts, out, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_resources_share_a_single_budget() {
        let budget = AtomicUsize::new(12);
        reserve(&budget, 7).unwrap();
        assert!(reserve(&budget, 6).is_err());
        reserve(&budget, 5).unwrap();
        assert!(reserve(&budget, 1).is_err());
    }

    #[test]
    fn resource_names() {
        assert_eq!(
            resolve("O/chapter/a.xhtml", "../pic%201.png").as_deref(),
            Some("O/pic 1.png")
        );
        assert!(resolve("a.xhtml", "file:///outside.png").is_none());
        assert!(resolve("a.xhtml", "//outside/file.jpg").is_none());
        assert!(resolve("a.xhtml", "https://example.org/pixel.png").is_none());
    }
}
