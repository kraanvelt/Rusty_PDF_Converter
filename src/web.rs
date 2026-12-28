//! Render documents locally using an isolated installed Chromium browser.
//! Only our own UTF-8 print pages reach the browser. Original documents are data.
use crate::{Options, check, paper, run};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{Condvar, Mutex, atomic::AtomicBool},
    time::Duration,
};
use url::Url;

mod book;
mod doc;
mod local_images;
mod mail;
mod static_html;

const POINTS_PER_MM: f64 = 72.0 / 25.4;
const OFFLINE_POLICY: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'; script-src 'none'; connect-src 'none'; frame-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'"><meta name="referrer" content="no-referrer"><meta http-equiv="x-dns-prefetch-control" content="off">"#;
const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_HTML: usize = 64 * 1024 * 1024;
const TOO_LARGE: &str = "This file exceeds the processing limits.";

fn read_input(src: &Path, max: usize, error: &'static str) -> Result<Vec<u8>> {
    let file = fs::File::open(src)?;
    let size = file.metadata()?.len();
    ensure!(size <= max as u64, "{error}");
    let mut bytes = Vec::with_capacity(size.min(256 * 1024) as usize);
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "{error}");
    Ok(bytes)
}

pub fn find_browser() -> Option<PathBuf> {
    [
        r"Microsoft\Edge\Application\msedge.exe",
        r"Google\Chrome\Application\chrome.exe",
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
    ]
    .iter()
    .flat_map(|relative| {
        ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(move |root| PathBuf::from(root).join(relative))
    })
    .filter(|path| path.is_absolute())
    .filter_map(|path| crate::guard::local_path(&path).ok())
    .find(|path| path.is_file())
}

// Bounded across the whole process, including simultaneous e-book jobs. Waiters
// periodically check cancellation. Dropping a permit covers every error path.
static BROWSERS: (Mutex<u8>, Condvar) = (Mutex::new(2), Condvar::new());
struct Permit;
impl Permit {
    fn acquire(cancel: &AtomicBool) -> Result<Self> {
        let (slots, ready) = &BROWSERS;
        let mut n = slots.lock().unwrap_or_else(|e| e.into_inner());
        while *n == 0 {
            check(cancel)?;
            n = ready
                .wait_timeout(n, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        check(cancel)?;
        *n -= 1;
        Ok(Self)
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        *BROWSERS.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        BROWSERS.1.notify_one();
    }
}

fn file_url(path: &Path) -> Result<Url> {
    Url::from_file_path(std::path::absolute(path)?)
        .map_err(|_| anyhow::anyhow!("Invalid local file path."))
}

fn print(page: &Path, out: &Path, work: &Path, cancel: &AtomicBool) -> Result<()> {
    ensure!(
        page.parent() == Some(work) && page.extension().is_some_and(|e| e == "html"),
        "Invalid local file path."
    );
    ensure!(page.metadata()?.len() <= MAX_HTML as u64, "{TOO_LARGE}");
    let _permit = Permit::acquire(cancel)?;
    let browser = find_browser()
        .context("Microsoft Edge or Google Chrome is needed for this type of file.")?;
    let mut cmd = Command::new(browser);
    cmd.args([
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        "--host-resolver-rules=MAP * ~NOTFOUND",
        "--proxy-server=http://offline.invalid:9",
        "--proxy-bypass-list=<-loopback>",
        "--mute-audio",
        "--no-pdf-header-footer",
        "--generate-pdf-document-outline",
        "--disable-crash-reporter",
        "--disable-component-update",
        "--disable-breakpad",
    ])
    .arg(format!(
        "--user-data-dir={}",
        std::path::absolute(work.join("browser"))?.display()
    ))
    .arg(format!(
        "--print-to-pdf={}",
        std::path::absolute(out)?.display()
    ));
    cmd.arg(file_url(page)?.as_str());
    run(&mut cmd, &work.join("browser.log"), cancel, 300, "The page")?;
    check(cancel)?;
    ensure!(
        out.metadata().is_ok_and(|m| m.is_file() && m.len() > 0),
        "The page could not be printed."
    );
    Ok(())
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn decode(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, WINDOWS_1252};
    use std::borrow::Cow;
    if bytes.starts_with(b"\xff\xfe\0\0") || bytes.starts_with(b"\0\0\xfe\xff") {
        let le = bytes[0] == 0xff;
        return Cow::Owned(
            bytes[4..]
                .chunks_exact(4)
                .map(|q| {
                    let a = [q[0], q[1], q[2], q[3]];
                    char::from_u32(if le {
                        u32::from_le_bytes(a)
                    } else {
                        u32::from_be_bytes(a)
                    })
                    .unwrap_or(char::REPLACEMENT_CHARACTER)
                })
                .collect(),
        );
    }
    if let Some((enc, bom)) = Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[bom..]).0;
    }
    if let Ok(s) = std::str::from_utf8(bytes)
        && !s.as_bytes().contains(&0)
    {
        return Cow::Borrowed(s);
    }
    let sample = &bytes[..bytes.len().min(4000)];
    let zeros = sample.iter().filter(|b| **b == 0).count();
    if sample.len() > 3 && zeros > sample.len() / 5 {
        let even = sample.iter().step_by(2).filter(|b| **b == 0).count();
        let enc = if even * 2 > zeros { UTF_16BE } else { UTF_16LE };
        return enc.decode_without_bom_handling(bytes).0;
    }
    let sample = &bytes[..bytes.len().min(20_000)];
    let high = sample.iter().filter(|b| **b > 127).count();
    let enc = if high >= 20 && high > sample.len() / 5 {
        let mut detector = chardetng::EncodingDetector::new();
        detector.feed(&bytes[..bytes.len().min(200_000)], true);
        detector.guess(None, false)
    } else {
        WINDOWS_1252
    };
    enc.decode_without_bom_handling(bytes).0
}

fn css(opts: &Options, landscape: bool) -> String {
    let (mut w, mut h) = paper(&opts.page_size);
    if landscape {
        std::mem::swap(&mut w, &mut h);
    }
    format!(
        "@page {{ size: {:.2}mm {:.2}mm; margin: 16mm 15mm; }}\n{}",
        w / POINTS_PER_MM,
        h / POINTS_PER_MM,
        include_str!("web/document.css")
    )
}

fn document(title: &str, body: &str, style: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8">{OFFLINE_POLICY}<title>{}</title><style>{style}</style></head><body>{body}</body></html>"#,
        escape(title)
    )
}

pub fn convert(
    src: &Path,
    out: &Path,
    work: &Path,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let ext = src
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let title = src.file_stem().unwrap_or_default().to_string_lossy();
    if ext == "epub" {
        return book::convert(src, out, work, opts, cancel);
    }
    let metadata = src.metadata()?;
    if metadata.len() == 0 {
        bail!("This file is empty.");
    }
    let page = work.join("page.html");
    match ext.as_str() {
        "csv" | "tsv" | "tab" => doc::table(src, &page, opts, &title, ext == "csv", cancel)?,
        "md" | "mkd" | "markdown" | "mdown" => {
            fs::write(&page, doc::markdown(src, opts, &title, cancel)?)?;
        }
        "svg" => fs::write(&page, doc::svg(src, opts, &title)?)?,
        "html" | "htm" | "xhtml" => {
            let bytes = read_input(src, MAX_INPUT, TOO_LARGE)?;
            let body = static_html::local(&decode(&bytes), src)?;
            fs::write(&page, document(&title, &body, &css(opts, false)))?;
        }
        "mht" | "mhtml" => fs::write(&page, mail::render(src, opts, true)?)?,
        "eml" => fs::write(&page, mail::render(src, opts, false)?)?,
        _ => doc::text(src, &page, opts, cancel)?,
    }
    check(cancel)?;
    print(&page, out, work, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_oversize_before_reading_and_rendering() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, b"hello").unwrap();
        assert!(read_input(&path, 4, TOO_LARGE).is_err());
        assert_eq!(read_input(&path, 5, TOO_LARGE).unwrap(), b"hello");
    }
    #[test]
    fn text_encodings() {
        use encoding_rs::*;
        for (encoding, s) in [
            (WINDOWS_1252, "café £5 – “quote”".to_string()),
            (UTF_8, "日本語".to_string()),
            (
                WINDOWS_1251,
                "Привет, это обычный русский текст для проверки кодировки. ".repeat(5),
            ),
            (
                SHIFT_JIS,
                "これは日本語のテキストです。文字コードを確認します。".repeat(5),
            ),
        ] {
            let (encoded, _, errors) = encoding.encode(&s);
            assert!(!errors);
            assert_eq!(decode(&encoded), s);
        }
        let s = "héllo wörld";
        let encoded: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&encoded), s);
        assert_eq!(decode(&[b"\xff\xfe".as_slice(), &encoded].concat()), s);
        assert_eq!(
            decode(&[b"\xff\xfe\0\0".as_slice(), b"A\0\0\0"].concat()),
            "A"
        );
    }
}
