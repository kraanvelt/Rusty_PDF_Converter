use super::{
    MAX_HTML, MAX_INPUT, OFFLINE_POLICY, Options, POINTS_PER_MM, Result, TOO_LARGE, check, css,
    decode, document, escape, paper, read_input, static_html,
};
use anyhow::{Context, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use csv::{ReaderBuilder, StringRecord};
use pulldown_cmark::{CodeBlockKind, Event, Options as Markdown, Parser, Tag, TagEnd, html};
use regex::Regex;
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::{LazyLock, atomic::AtomicBool},
};
use syntect::{
    highlighting::ThemeSet,
    html::highlighted_html_for_string,
    parsing::{SyntaxReference, SyntaxSet},
};

fn start_page(file: &Path, title: &str, style: &str) -> Result<BufWriter<File>> {
    let mut writer = BufWriter::new(File::create(file)?);
    write!(
        writer,
        "<!doctype html><meta charset=utf-8>{OFFLINE_POLICY}<title>{}</title><style>{style}</style><body>",
        escape(title)
    )?;
    Ok(writer)
}

pub(super) fn text(src: &Path, page: &Path, opts: &Options, cancel: &AtomicBool) -> Result<()> {
    let bytes = read_input(src, MAX_INPUT, TOO_LARGE)?;
    let content = decode(&bytes);
    let mut style = css(opts, false);
    style.push_str("pre {background:none; padding:0; margin:0; border-radius:0; tab-size:4} pre+pre {break-before:page}");
    let mut html = start_page(
        page,
        &src.file_name().unwrap_or_default().to_string_lossy(),
        &style,
    )?;
    ensure!(content.len() <= MAX_HTML, "{TOO_LARGE}");
    let mut pages = content.split('\u{c}').peekable();
    let mut first = true;
    let mut remaining = MAX_HTML;
    while let Some(part) = pages.next() {
        check(cancel)?;
        if !first && pages.peek().is_none() && part.trim().is_empty() {
            break;
        }
        first = false;
        remaining = remaining.checked_sub(12).context(TOO_LARGE)?;
        writeln!(html, "<pre>")?;
        for line in part.split_inclusive('\n') {
            let escaped = escape(line);
            remaining = remaining.checked_sub(escaped.len()).context(TOO_LARGE)?;
            html.write_all(escaped.as_bytes())?;
        }
        html.write_all(b"</pre>")?;
    }
    html.flush()?;
    Ok(())
}

static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

fn code_syntax(token: &str) -> Option<&'static SyntaxReference> {
    // The new Sublime grammar set renamed some languages and dropped a few
    // file extensions used as Markdown fence labels. Prefer exact matches.
    SYNTAX.find_syntax_by_token(token).or_else(|| {
        if token.len() > 32 {
            return None;
        }
        let fallback = match token.to_ascii_lowercase().as_str() {
            "actionscript" => "as",
            "build" | "xsd" | "xslt" => "xml",
            "cgi" | "fcgi" | "config.ru" => "rb",
            "css.liquid" => "css",
            "fish" | "shell-unix-generic" | "commands-builtin-shell-bash" => "bash",
            "inc" | "tpl" => "html",
            "rprofile" | "s" => "r",
            "sass" => "haml",
            _ => return None,
        };
        SYNTAX.find_syntax_by_token(fallback)
    })
}

fn highlighted(lang: &str, code: &str) -> String {
    static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
    let token = lang
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('.');
    if !token.is_empty()
        && code.len() < 512 * 1024
        && !code.lines().any(|line| line.len() > 16_384)
        && let Some(syntax) = code_syntax(token)
        && let Some(theme) = THEMES.themes.get("InspiredGitHub")
        && let Ok(html) = highlighted_html_for_string(code, &SYNTAX, syntax, theme)
    {
        return html;
    }
    format!("<pre><code>{}</code></pre>", escape(code))
}

// Collect concise heading labels separately so [TOC] can precede its headings.
// Avoid retaining a second copy of the entire event stream for long documents.
fn contents(source: &str, flags: Markdown, cancel: &AtomicBool) -> Result<(Vec<String>, String)> {
    use std::collections::{HashMap, HashSet};
    let mut next = HashMap::new();
    let mut anchors = Vec::new();
    let mut used = HashSet::new();
    let mut toc = String::from("<nav class=\"toc\">");
    let mut heading = None;
    let mut label = String::new();
    for event in Parser::new_ext(source, flags) {
        check(cancel)?;
        match event {
            Event::Start(Tag::Heading { level, id, .. }) => {
                label.clear();
                heading = Some((level, id));
            }
            Event::Text(s) | Event::Code(s) if heading.is_some() => label.push_str(&s),
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, id)) = heading.take() {
                    let mut slug = id.map(|v| v.to_string()).unwrap_or_else(|| {
                        label
                            .to_lowercase()
                            .split_whitespace()
                            .map(|word| {
                                word.chars()
                                    .filter(|ch| ch.is_alphanumeric() || "_-".contains(*ch))
                                    .collect::<String>()
                            })
                            .filter(|w| !w.is_empty())
                            .collect::<Vec<_>>()
                            .join("-")
                    });
                    if slug.is_empty() {
                        slug = "heading".into();
                    }
                    let mut anchor = slug.clone();
                    ensure!(anchors.len() < 50_000 && slug.len() <= 8192, "{TOO_LARGE}");
                    let n = next.entry(slug.clone()).or_insert(1);
                    while !used.insert(anchor.clone()) {
                        anchor = format!("{slug}_{n}");
                        *n += 1;
                    }
                    let indent = (level as u8 - 1) * 14;
                    toc.push_str(&format!(
                        "<div style=\"margin-left:{indent}pt\"><a href=\"#{}\">{}</a></div>",
                        escape(&anchor),
                        escape(&label)
                    ));
                    anchors.push(anchor);
                }
            }
            _ => (),
        }
    }
    toc.push_str("</nav>");
    Ok((anchors, toc))
}

// Bound expansion caused by syntax highlighting, repeated contents and references.
struct Limited<'a> {
    body: &'a mut String,
    limit: usize,
}
impl std::fmt::Write for Limited<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.body.len().saturating_add(s.len()) > self.limit {
            return Err(std::fmt::Error);
        }
        self.body.push_str(s);
        Ok(())
    }
}

pub(super) fn markdown(
    src: &Path,
    opts: &Options,
    title: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    let bytes = read_input(src, 8 * 1024 * 1024, TOO_LARGE)?;
    let content = decode(&bytes);
    let flags = Markdown::ENABLE_STRIKETHROUGH
        | Markdown::ENABLE_TABLES
        | Markdown::ENABLE_TASKLISTS
        | Markdown::ENABLE_HEADING_ATTRIBUTES
        | Markdown::ENABLE_FOOTNOTES
        | Markdown::ENABLE_DEFINITION_LIST
        | Markdown::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let (anchors, toc) = if content.contains("[TOC]") || content.contains("](#") {
        contents(&content, flags, cancel)?
    } else {
        Default::default()
    };
    let mut anchors = anchors.into_iter();
    let mut fenced = None;
    let mut code = String::new();
    let events = Parser::new_ext(&content, flags)
        .take_while(|_| check(cancel).is_ok())
        .filter_map(|e| match e {
            Event::Start(mut tag @ Tag::Heading { .. }) => {
                if let Tag::Heading { id, .. } = &mut tag
                    && let Some(anchor) = anchors.next()
                {
                    *id = Some(anchor.into());
                }
                Some(Event::Start(tag))
            }
            Event::TaskListMarker(checked) => Some(Event::Text(if checked {
                "☑ ".into()
            } else {
                "☐ ".into()
            })),
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                fenced = Some(info);
                code.clear();
                None
            }
            Event::Text(text) if fenced.is_some() => {
                code.push_str(&text);
                None
            }
            Event::End(TagEnd::CodeBlock) if fenced.is_some() => {
                let lang = fenced.take().unwrap_or_else(|| "".into());
                Some(Event::Html(highlighted(&lang, &code).into()))
            }
            x => Some(x),
        });
    let mut body = String::new();
    let mut writer = Limited {
        body: &mut body,
        limit: MAX_HTML,
    };
    html::write_html_fmt(&mut writer, events).map_err(|_| anyhow::anyhow!(TOO_LARGE))?;
    check(cancel)?;
    if !toc.is_empty() {
        let copies = body.matches("<p>[TOC]</p>").count();
        ensure!(
            body.len().saturating_add(toc.len().saturating_mul(copies)) <= MAX_HTML,
            "{TOO_LARGE}"
        );
        body = body.replace("<p>[TOC]</p>", &toc);
    }
    let body = static_html::local(&body, src)?;
    Ok(document(title, &body, &css(opts, false)))
}

// Inspect actual CSV records rather than counting punctuation in quoted fields.
// Prefer consistent widths; a semicolon table often contains decimal commas.
fn delimiter(text: &str) -> u8 {
    let mut best = (0, 0);
    let mut chosen = b',';
    for d in *b",;\t|" {
        let mut sample = ReaderBuilder::new()
            .delimiter(d)
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let mut counts = std::collections::HashMap::new();
        let mut first = None;
        for row in sample.byte_records().take(32).flatten() {
            let n = row.len();
            first.get_or_insert(n);
            if n > 1 {
                *counts.entry(n).or_insert(0) += 1;
            }
        }
        let score = counts
            .into_iter()
            .map(|(cols, n)| (n + if Some(cols) == first { 2 } else { 0 }, cols))
            .max()
            .unwrap_or_default();
        if score > best {
            chosen = d;
            best = score;
        }
    }
    chosen
}

fn dialect(text: &str, csv: bool) -> (&str, u8) {
    if !csv {
        return (text, b'\t');
    }
    if let Some((line, rest)) = text.split_once('\n') {
        let sep = line.trim().as_bytes();
        if sep.len() == 5 && sep[..4].eq_ignore_ascii_case(b"sep=") && sep[4].is_ascii() {
            return (rest, sep[4]);
        }
    }
    (text, delimiter(text))
}

pub(super) fn table(
    src: &Path,
    page: &Path,
    opts: &Options,
    title: &str,
    csv: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[-+(]?[$€£¥]?\s?-?\d[\d.,' ]*\s?%?\)?$").unwrap());
    let bytes = read_input(src, MAX_INPUT, TOO_LARGE)?;
    let content = decode(&bytes);
    let (text, d) = dialect(&content, csv);
    let reader = || {
        ReaderBuilder::new()
            .delimiter(d)
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes())
    };
    let skip = |cells: &StringRecord| cells.iter().all(|c| c.trim().is_empty());

    // Two passes bound table memory to a single row plus per-column statistics.
    let mut widths = Vec::new();
    let mut numeric = Vec::new();
    let mut seen = Vec::new();
    let mut count = 0;
    let mut row = StringRecord::new();
    let mut rows = reader();
    while rows.read_record(&mut row)? {
        check(cancel)?;
        if skip(&row) {
            continue;
        }
        ensure!(row.len() <= 4096, "{TOO_LARGE}");
        if row.len() > widths.len() {
            widths.resize(row.len(), 0usize);
            numeric.resize(row.len(), true);
            seen.resize(row.len(), false);
        }
        if count < 500 {
            for (i, c) in row.iter().enumerate() {
                widths[i] = widths[i].max(c.chars().take(40).count());
                if count > 0 && !c.trim().is_empty() {
                    seen[i] = true;
                    numeric[i] &= NUMBER.is_match(c.trim());
                }
            }
        }
        count += 1;
        ensure!(count * widths.len() <= 1_000_000, "{TOO_LARGE}");
    }
    ensure!(count > 0, "This table is empty.");
    let estimated = widths.iter().sum::<usize>() + 3 * widths.len();
    let landscape = estimated > 95;
    let size = (9.5 * if landscape { 165. } else { 110. } / estimated.max(1) as f64).clamp(5., 9.5);
    let style = css(opts, landscape)
        + &format!(
            r#"
      body {{font-size:{size:.2}pt; line-height:1.35}} table {{width:100%}}
      td,th {{padding:2px 5px; white-space:pre-wrap}}
      .n {{text-align:right}} tbody tr:nth-child(even) {{background:#f8f9fa}}"#
        );
    let mut html = start_page(page, title, &style)?;
    html.write_all(b"<table><thead>")?;
    let mut rows = reader();
    let mut header = true;
    let mut remaining = MAX_HTML;
    while rows.read_record(&mut row)? {
        check(cancel)?;
        if skip(&row) {
            continue;
        }
        ensure!(row.len() <= widths.len(), "{TOO_LARGE}");
        let tag = if header { "th" } else { "td" };
        html.write_all(b"<tr>")?;
        for i in 0..widths.len() {
            let class = if seen[i] && numeric[i] {
                " class=n"
            } else {
                ""
            };
            let escaped = escape(row.get(i).unwrap_or(""));
            remaining = remaining
                .checked_sub(escaped.len() + 28)
                .context(TOO_LARGE)?;
            write!(html, "<{tag}{class}>{escaped}</{tag}>")?;
        }
        html.write_all(b"</tr>")?;
        if header {
            html.write_all(b"</thead><tbody>")?;
            header = false;
        }
    }
    html.write_all(b"</tbody></table>")?;
    html.flush()?;
    Ok(())
}

fn px(value: Option<&str>) -> Option<f64> {
    let value = value?.trim();
    let unit = value.trim_start_matches(|c: char| c.is_ascii_digit() || ".+-eE".contains(c));
    let factor = match unit {
        "" | "px" => 1.,
        "pt" => 4. / 3.,
        "pc" => 16.,
        "mm" => 96. / 25.4,
        "cm" => 96. / 2.54,
        "in" => 96.,
        _ => return None,
    };
    let n = value[..value.len() - unit.len()].parse::<f64>().ok()? * factor;
    (n.is_finite() && n > 0.).then_some(n)
}

pub(super) fn svg(src: &Path, opts: &Options, title: &str) -> Result<String> {
    const BAD: &str = "This SVG file is damaged.";
    let bytes = read_input(src, MAX_INPUT, TOO_LARGE)?;
    let source = decode(&bytes);
    let tree = roxmltree::Document::parse_with_options(
        &source,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 500_000,
            ..Default::default()
        },
    )
    .context(BAD)?;
    let root = tree.root_element();
    ensure!(root.tag_name().name() == "svg", "{BAD}");
    let mut width = px(root.attribute("width"));
    let mut height = px(root.attribute("height"));
    let view: Vec<f64> = root
        .attribute("viewBox")
        .unwrap_or_default()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|v| v.parse().ok())
        .take(5)
        .collect();
    if let [_, _, vw, vh] = view.as_slice()
        && *vw > 0.
        && *vh > 0.
        && vw.is_finite()
        && vh.is_finite()
    {
        let w = *width.get_or_insert_with(|| height.map_or(*vw, |h| h * vw / vh));
        height.get_or_insert(w * vh / vw);
    }
    let (mut w, mut h) = (width.unwrap_or(300.), height.unwrap_or(150.));
    ensure!(w.is_finite() && h.is_finite() && w > 0. && h > 0., "{BAD}");
    let m = opts.picture_margin_mm * POINTS_PER_MM * 96. / 72.;
    let (pw, ph) = if opts.picture_page == "image" {
        let k = (19000. / w.max(h)).min(1.);
        w *= k;
        h *= k;
        (w + 2. * m, h + 2. * m)
    } else {
        let (pw, ph) = paper(&opts.page_size);
        let (mut pw, mut ph) = (pw * 96. / 72., ph * 96. / 72.);
        if w > h {
            std::mem::swap(&mut pw, &mut ph);
        }
        let k = ((pw - 2. * m) / w).min((ph - 2. * m) / h);
        w *= k;
        h *= k;
        (pw, ph)
    };
    ensure!(w.is_finite() && h.is_finite() && w > 0. && h > 0., "{BAD}");
    let style = format!(
        r#"@page {{size:{pw:.3}px {ph:.3}px; margin:0}}
      html {{-webkit-print-color-adjust:exact}}
      body {{margin:0; height:{:.3}px; overflow:hidden; display:flex; align-items:center; justify-content:center}}
      img {{width:{w:.3}px; height:{h:.3}px}}"#,
        ph - 0.5
    );
    // SVG image mode keeps the page self-contained and does not expose local files.
    let data = STANDARD.encode(&bytes);
    Ok(document(
        title,
        &format!(r#"<img src="data:image/svg+xml;base64,{data}">"#),
        &style,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn markdown_fence_grammars_and_escaped_literals() {
        for token in [
            "actionscript",
            "build",
            "xsd",
            "xslt",
            "cgi",
            "fcgi",
            "config.ru",
            "css.liquid",
            "fish",
            "shell-unix-generic",
            "commands-builtin-shell-bash",
            "inc",
            "tpl",
            "Rprofile",
            "S",
            "sass",
            "rust",
            "python",
            "json",
            "cs",
            "cpp",
            "tsx",
            "toml",
            "jsx",
        ] {
            assert!(code_syntax(token).is_some(), "{token}");
        }
        let block = highlighted("typescript", "const count: number = a < b ? 1 : 2;\n");
        assert!(block.contains("<span style=") && block.contains("&lt;"));
        assert_eq!(
            highlighted("unknown123", "<x>"),
            "<pre><code>&lt;x&gt;</code></pre>"
        );
    }

    #[test]
    fn markdown_links_and_colours() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("notes.md");
        fs::write(
            &src,
            "[TOC]\n\n# Heading\n\n## Heading\n\n~~~python\nif a: pass\n~~~\n",
        )
        .unwrap();
        let html = markdown(&src, &Options::default(), "Title", &AtomicBool::new(false)).unwrap();
        assert!(html.contains("id=\"heading\"") && html.contains("id=\"heading_1\""));
        assert!(html.contains("href=\"#heading_1") && !html.contains("[TOC]"));
        assert!(html.contains("<span style=\"color:"));
    }
    #[test]
    fn markdown_keeps_safe_links_and_local_pictures_without_a_base_url() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notes.md");
        image::RgbImage::new(3, 2)
            .save(folder.path().join("tile.png"))
            .unwrap();
        fs::write(&path,"![Tile](tile.png)\n\n[Website](https://example.invalid/)\n\n![Remote](https://example.invalid/picture.png)\n\n[Notes](file:///notes.txt)").unwrap();
        let page = markdown(
            &path,
            &Options::default(),
            "Report",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(page.contains(OFFLINE_POLICY));
        assert!(page.contains("data:image/png;base64,"));
        assert!(page.contains(r#"href="https://example.invalid/""#));
        assert!(
            !page.contains("<base") && !page.contains("file:///") && !page.contains("picture.png")
        );
    }

    #[test]
    fn svg_uses_self_contained_image_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drawing.svg");
        fs::write(&path,r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#).unwrap();
        let page = svg(&path, &Options::default(), "Test").unwrap();
        assert!(page.contains(OFFLINE_POLICY) && page.contains("data:image/svg+xml;base64,"));
        assert!(!page.contains("file:"));
    }

    #[test]
    fn csv_dialects() {
        assert_eq!(dialect("sep=;\r\nx;y\n", true), ("x;y\n", b';'));
        assert_eq!(delimiter("a;b;c\nx;y;1,23\nx;\"a,b\";1,67"), b';');
        assert_eq!(delimiter("a,b,c\n1,\"2;3;4\",5"), b',');
        assert_eq!(delimiter("a\tb\n1\t2"), b'\t');
        assert_eq!(delimiter("a|b\n1|2"), b'|');
    }
}
