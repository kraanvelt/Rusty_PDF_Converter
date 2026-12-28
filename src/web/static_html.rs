//! Rebuild a printable subset. Quick XML is only a tokenizer here. Unknown
//! markup never passes through, even when the original document is malformed.
//! The fixed policy in the containing document also constrains inline CSS.
use super::{MAX_HTML, TOO_LARGE, escape, local_images::LocalImages};
use anyhow::{Context, Result, ensure};
use quick_xml::{Reader, events::Event};
use std::{collections::HashMap, path::Path};

const BAD: &str = "The page could not be printed.";
pub(super) type Images = HashMap<String, String>;

fn printable(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "abbr"
            | "address"
            | "article"
            | "aside"
            | "b"
            | "bdi"
            | "bdo"
            | "big"
            | "blockquote"
            | "br"
            | "caption"
            | "center"
            | "cite"
            | "code"
            | "col"
            | "colgroup"
            | "dd"
            | "del"
            | "details"
            | "dfn"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "font"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "i"
            | "img"
            | "ins"
            | "kbd"
            | "label"
            | "li"
            | "main"
            | "mark"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "q"
            | "rp"
            | "rt"
            | "ruby"
            | "s"
            | "samp"
            | "section"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "summary"
            | "sup"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "time"
            | "tr"
            | "tt"
            | "u"
            | "ul"
            | "var"
            | "wbr"
            | "svg"
            | "g"
            | "path"
            | "line"
            | "circle"
            | "ellipse"
            | "rect"
            | "image"
            | "text"
            | "tspan"
            | "polygon"
            | "polyline"
            | "defs"
            | "lineargradient"
            | "radialgradient"
            | "stop"
            | "clippath"
    )
}

fn presentation(key: &str) -> bool {
    matches!(
        key,
        "alt"
            | "align"
            | "bgcolor"
            | "border"
            | "cellpadding"
            | "cellspacing"
            | "class"
            | "color"
            | "colspan"
            | "dir"
            | "face"
            | "height"
            | "id"
            | "lang"
            | "open"
            | "rowspan"
            | "scope"
            | "size"
            | "span"
            | "start"
            | "style"
            | "title"
            | "valign"
            | "width"
            | "viewbox"
            | "preserveaspectratio"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "d"
            | "fill"
            | "fill-rule"
            | "fill-opacity"
            | "stroke"
            | "stroke-width"
            | "stroke-opacity"
            | "stroke-linejoin"
            | "stroke-linecap"
            | "points"
            | "transform"
            | "opacity"
            | "offset"
            | "stop-color"
            | "stop-opacity"
            | "font-family"
            | "font-size"
            | "text-anchor"
            | "clip-path"
    )
}

pub(super) fn image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/bmp"
            | "image/webp"
            | "image/avif"
            | "image/svg+xml"
    )
}

fn image_url<'a>(value: &'a str, images: &'a Images) -> Option<&'a str> {
    // Even an archived Content-Location is a key, never a URL to retrieve.
    let value = images.get(value).map_or(value, String::as_str);
    let (mime, payload) = value.strip_prefix("data:")?.split_once(";base64,")?;
    (image_mime(mime)
        && payload.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') || b.is_ascii_whitespace()
        }))
    .then_some(value)
}

fn link(value: &str) -> bool {
    if value.starts_with('#') {
        return true;
    }
    value.len() <= 8192
        && !value.contains('\\')
        && !value.chars().any(crate::guard::deceptive)
        && url::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

pub(super) fn local(source: &str, path: &Path) -> Result<String> {
    filter(source, &Images::new(), Some(LocalImages::new(path)?))
}

pub(super) fn fragment(source: &str, images: &Images) -> Result<String> {
    filter(source, images, None)
}
fn filter(source: &str, images: &Images, mut assets: Option<LocalImages>) -> Result<String> {
    ensure!(source.len() <= MAX_HTML, "{TOO_LARGE}");
    let mut reader = Reader::from_str(source);
    let cfg = reader.config_mut();
    cfg.allow_dangling_amp = true;
    cfg.allow_unmatched_ends = true;
    cfg.check_end_names = false;
    let mut out = String::new();
    let mut count = 0;
    loop {
        ensure!(out.len() <= MAX_HTML && count <= 500_000, "{TOO_LARGE}");
        let event = reader.read_event().context(BAD)?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                count += 1;
                let name = std::str::from_utf8(tag.name().as_ref())?.to_ascii_lowercase();
                if matches!(name.as_str(), "script" | "title" | "style") && !empty {
                    let raw = reader.read_text(tag.name()).context(BAD)?;
                    if name == "style" {
                        // Keep styles as raw CSS without allowing an HTML closing tag.
                        out.push_str("<style>");
                        out.push_str(&raw.decode()?.replace('<', r"\3c "));
                        out.push_str("</style>");
                    }
                    continue;
                }
                if !printable(&name) {
                    continue;
                }
                out.push('<');
                out.push_str(&name);
                for (index, attribute) in tag.html_attributes().with_checks(false).enumerate() {
                    ensure!(index < 128, "{TOO_LARGE}");
                    let Ok(attr) = attribute else { continue };
                    let key = std::str::from_utf8(attr.key.as_ref())?.to_ascii_lowercase();
                    let Ok(value) = attr.decoded_and_normalized_value(
                        quick_xml::XmlVersion::Implicit1_0,
                        reader.decoder(),
                    ) else {
                        continue;
                    };
                    let value = value.as_ref();
                    let image = matches!(
                        (name.as_str(), key.as_str()),
                        ("img", "src") | ("image", "href" | "src" | "xlink:href")
                    );
                    let local;
                    let value = if image {
                        if let Some(data) = image_url(value, images) {
                            data
                        } else if let Some(data) = assets.as_mut().and_then(|set| set.load(value)) {
                            local = data;
                            &local
                        } else {
                            continue;
                        }
                    } else if presentation(&key) || (name == "a" && key == "href" && link(value)) {
                        value
                    } else {
                        continue;
                    };
                    ensure!(
                        value.len() <= MAX_HTML - out.len().min(MAX_HTML),
                        "{TOO_LARGE}"
                    );
                    out.push(' ');
                    out.push_str(&key);
                    out.push_str("=\"");
                    if image {
                        out.push_str(value);
                    } else {
                        out.push_str(&escape(value));
                    }
                    out.push('"');
                }
                if empty {
                    out.push_str(" /");
                }
                out.push('>');
            }
            Event::End(tag) => {
                let name = std::str::from_utf8(tag.name().as_ref())?.to_ascii_lowercase();
                if printable(&name) {
                    out.push_str("</");
                    out.push_str(&name);
                    out.push('>');
                }
            }
            Event::Text(text) => out.push_str(&text.decode()?.replace('<', "&lt;")),
            Event::CData(text) => out.push_str(&escape(&text.decode()?)),
            Event::GeneralRef(entity) => {
                // Keep ordinary HTML entities intact, including named ones such as nbsp.
                out.push('&');
                out.push_str(&escape(&entity.decode()?));
                out.push(';');
            }
            Event::Eof => break,
            _ => (),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_printable_content_and_safe_anchors() {
        let html = r##"<!doctype html><html><head><title>Book</title>
            <link href="https://example.invalid/style">
            <style>h1 {color:green}</style></head><body>
            <h1 id="chapter">A &amp; B</h1><a href="#chapter">Index</a>
            <a href="https://example.invalid">website</a><a href="file:///missing">local</a><img src="local.png" alt="Photo">
            <p style="font-weight:bold">Notes</p></body></html>"##;
        let result = fragment(html, &Images::new()).unwrap();
        assert!(result.contains(r##"<a href="#chapter">Index</a>"##));
        assert!(result.contains(r#"<h1 id="chapter">A &amp; B</h1>"#));
        assert!(result.contains("<style>h1 {color:green}</style>"));
        assert!(result.contains(r#"<img alt="Photo">"#));
        assert!(result.contains(r#"<a href="https://example.invalid">website</a>"#));
        assert!(
            !result.contains("example.invalid/style")
                && !result.contains("local.png")
                && !result.contains("file:///missing")
        );
    }

    #[test]
    fn images_must_be_embedded() {
        let mut map = Images::new();
        map.insert("cid:image".into(), "data:image/png;base64,AAAA".into());
        let html = fragment(r#"<img src="cid:image"><img src="file:///missing.png"><img src="data:text/plain;base64,AAAA">"#,&map).unwrap();
        assert_eq!(html, r#"<img src="data:image/png;base64,AAAA"><img><img>"#);
    }
}
