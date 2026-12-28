use super::{MAX_HTML, MAX_INPUT, Options, Result, css, document, escape, read_input, static_html};
use anyhow::{Context, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use mail_parser::{Address, MessageParser, MimeHeaders};
use std::path::Path;

fn addresses(value: &Address<'_>) -> String {
    value
        .iter()
        .filter_map(
            |addr| match (addr.name.as_deref(), addr.address.as_deref()) {
                (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
                (Some(part), None) | (None, Some(part)) => Some(part.to_owned()),
                _ => None,
            },
        )
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn render(src: &Path, opts: &Options, archive: bool) -> Result<String> {
    const BAD: &str = "This doesn't look like a valid email file.";
    const LARGE: &str = "This email is too large.";
    let bytes = read_input(src, MAX_INPUT, LARGE)?;
    // Bound the number of short MIME delimiters before allocating the parts tree.
    ensure!(
        bytes
            .split(|b| *b == b'\n')
            .filter(|line| line.starts_with(b"--"))
            .take(8193)
            .count()
            <= 8192,
        "{LARGE}"
    );
    let msg = MessageParser::default().parse(&bytes).context(BAD)?;
    ensure!(!msg.headers().is_empty(), "{BAD}");
    ensure!(msg.parts.len() <= 4096, "{LARGE}");
    let mut remaining = MAX_HTML;
    let mut images = static_html::Images::new();
    let mut attached = Vec::new();
    let mut styles = String::new();
    let mut parts_size = 0usize;
    for p in &msg.parts {
        let bytes = p.contents();
        parts_size = parts_size.saturating_add(bytes.len());
        ensure!(parts_size <= MAX_HTML, "{LARGE}");
        if archive
            && p.is_content_type("text", "css")
            && let Some(css) = p.text_contents()
        {
            ensure!(
                css.len() <= 1024 * 1024 && styles.len() <= 4 * 1024 * 1024,
                "{LARGE}"
            );
            styles.push('\n');
            styles.push_str(&css.replace('<', r"\3c "));
        }
        if let Some(mime) = p.content_type()
            && mime.c_type.eq_ignore_ascii_case("image")
            && let Some(subtype) = mime.c_subtype.as_deref()
            && subtype.len() <= 16
        {
            let mime = format!("image/{}", subtype.to_ascii_lowercase());
            if static_html::image_mime(&mime) {
                let id = p
                    .content_id()
                    .map(|s| format!("cid:{}", s.trim().trim_matches(['<', '>'])));
                let location = if archive { p.content_location() } else { None };
                for key in [id.as_deref(), location].into_iter().flatten() {
                    if !key.is_empty() && key.len() <= 8192 {
                        let length = bytes.len().div_ceil(3) * 4 + mime.len() + 13;
                        remaining = remaining.checked_sub(length).context(LARGE)?;
                        images.insert(
                            key.into(),
                            format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
                        );
                    }
                }
            }
        }
    }
    let no_subject = crate::tr(&opts.language, "(no subject)");
    let title = msg
        .subject()
        .filter(|s| !s.is_empty())
        .unwrap_or(&no_subject);
    // Decode web archives as inert MIME parts. Never pass an archive to a
    // browser or use its Content-Location as a filesystem or network path.
    let html = msg
        .html_part(0)
        .filter(|p| p.is_content_type("text", "html"))
        .or_else(|| {
            if archive {
                msg.parts.iter().find(|p| {
                    p.is_content_type("text", "html")
                        || p.is_content_type("application", "xhtml+xml")
                })
            } else {
                None
            }
        });
    let content = if let Some(p) = html {
        static_html::fragment(p.text_contents().context(BAD)?, &images)?
    } else {
        ensure!(!archive, "The page could not be printed.");
        format!(
            "<div style=\"white-space:pre-wrap\">{}</div>",
            escape(&msg.body_text(0).unwrap_or_default())
        )
    };
    ensure!(content.len() + styles.len() <= MAX_HTML, "{LARGE}");
    if archive {
        return Ok(document(title, &content, &(css(opts, false) + &styles)));
    }
    for p in msg.attachments() {
        if p.content_id().is_none()
            && let Some(name) = p.attachment_name()
        {
            attached.push(name);
        }
    }
    let mut header = String::new();
    for (label, value) in [
        ("From", msg.from().map(addresses)),
        ("To", msg.to().map(addresses)),
        ("Cc", msg.cc().map(addresses)),
        ("Date", msg.header_raw("Date").map(|d| d.trim().to_owned())),
        ("Attached", Some(attached.join(", "))),
    ] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            header.push_str(&format!(
                "<tr><th>{}</th><td>{}</td></tr>",
                escape(&crate::tr(&opts.language, label)),
                escape(&value)
            ));
        }
    }
    let style = css(opts, false)
        + ".mailhead {margin:0 0 14pt; font-size:9.5pt} .mailhead th,.mailhead td {border:0;background:none;padding:1px 10px 1px 0}.mailhead th {color:#666;font-weight:600}";
    let body = format!(
        r#"<h1 style="font-size:16pt">{}</h1><table class="mailhead">{header}</table>{content}"#,
        escape(title)
    );
    Ok(document(title, &body, &style))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_active_navigation() {
        let stripped = static_html::fragment(
            r#"<head><base href="file:///"><META HTTP-EQUIV="refresh" content="0; url=test"></head><script>document.write(1)</script><p>Invoice</p>"#,
            &static_html::Images::new()
        ).unwrap();
        assert_eq!(stripped, "<p>Invoice</p>");
    }

    #[test]
    fn related_content_stays_inside_message() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let msg = concat!(
            "Subject: Local archive\r\nMIME-Version: 1.0\r\n",
            "Content-Type: multipart/related; boundary=part\r\n\r\n",
            "--part\r\nContent-Type: text/html; charset=UTF-8\r\n\r\n",
            "<p>Invoice</p><img src=\"cid:logo\"><img src=\"https://example.invalid/logo.png\">\r\n",
            "--part\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\n",
            "Content-Location: https://example.invalid/logo.png\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\nAAAA\r\n--part--\r\n"
        );
        std::fs::write(file.path(), msg).unwrap();
        for (archive, count) in [(false, 1), (true, 2)] {
            let html = render(file.path(), &Options::default(), archive).unwrap();
            assert!(html.contains("<p>Invoice</p>"));
            assert_eq!(html.matches("data:image/png;base64,").count(), count);
            assert!(!html.contains("example.invalid"));
            assert!(html.starts_with("<!DOCTYPE html>"));
        }
    }
}
