//! Desktop document engines. Only temporary copies enter an Office process.
mod com;
mod fit;
mod lifecycle;
mod safety;

use crate::{Options, check};
use anyhow::{Context, Result, bail, ensure};
pub use com::worker;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, TryLockError, atomic::AtomicBool},
    time::Duration,
};
use windows::{
    Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    },
    core::HSTRING,
};

const PROTECTED: &str = "This document is password-protected. Remove the password first.";
const NEEDS_OFFICE: &str =
    "This file needs Microsoft Office or the free LibreOffice (libreoffice.org) on this PC.";
const SAFE_LIBRE: &str = "This format needs LibreOffice for safe conversion.";
const NEEDS_LIBRE: &str = "This file needs the free LibreOffice (libreoffice.org) on this PC.";
const MISSING_MS: &str = "Microsoft Office isn't installed. Choose Automatic or LibreOffice.";
static OFFICE: Mutex<()> = Mutex::new(());
static LIBRE: Mutex<()> = Mutex::new(());

fn lock<'a>(engine: &'a Mutex<()>, cancel: &AtomicBool) -> Result<MutexGuard<'a, ()>> {
    loop {
        check(cancel)?;
        match engine.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(45)),
        }
    }
}

fn registry_value(hive: HKEY, key: &str, value: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    unsafe {
        RegGetValueW(
            hive,
            &HSTRING::from(key),
            &HSTRING::from(value),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    String::from_utf16(&buf[..buf.iter().position(|v| *v == 0)?]).ok()
}

fn registry(hive: HKEY, key: &str) -> Option<String> {
    registry_value(hive, key, "")
}

pub fn find_libreoffice() -> Option<PathBuf> {
    // Prefer the machine installation. Do not search PATH, the current
    // directory, relative registry values or per-user installation overrides.
    let mut roots = Vec::<PathBuf>::new();
    if let Some(dir) = registry(HKEY_LOCAL_MACHINE, r"SOFTWARE\LibreOffice\UNO\InstallPath") {
        roots.push(dir.into());
    }
    for key in [
        "ProgramW6432Dir",
        "ProgramFilesDir",
        "ProgramFilesDir (x86)",
    ] {
        if let Some(dir) = registry_value(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion",
            key,
        ) {
            roots.push(PathBuf::from(dir).join("LibreOffice").join("program"));
        }
    }
    roots.push(crate::app_dir().join("LibreOffice").join("program"));
    roots
        .into_iter()
        .filter(|d| d.is_absolute())
        .filter_map(|d| crate::guard::local_path(&d.join("soffice.com")).ok())
        .find(|p| p.is_file())
}

// Do not resolve a user-overridden ProgID when opening a document.
fn office_class(kind: &str) -> Option<windows::core::GUID> {
    let class = match kind {
        "word" => "{000209FF-0000-0000-C000-000000000046}",
        "excel" => "{00024500-0000-0000-C000-000000000046}",
        "powerpoint" => "{91493441-5A91-11CF-8700-00AA0060263B}",
        _ => return None,
    };
    let key = format!(r"CLSID\{class}\LocalServer32");
    let machine = registry(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\Classes\{key}"))?;
    let effective = registry(HKEY_CLASSES_ROOT, &key)?;
    if machine.trim().is_empty() || machine != effective {
        return None;
    }
    windows::core::GUID::try_from(&class[1..class.len() - 1]).ok()
}

fn kind(ext: &str) -> Option<&'static str> {
    match ext {
        "doc" | "docx" | "docm" | "dot" | "dotx" | "dotm" | "rtf" | "odt" | "ott" => Some("word"),
        "xls" | "xlsx" | "xlsm" | "xlsb" | "xlt" | "xltx" | "xltm" => Some("excel"),
        "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "ppsm" | "pot" | "potx" | "potm" | "odp"
        | "otp" => Some("powerpoint"),
        _ => None,
    }
}

fn encrypted(src: &Path, cancel: &AtomicBool) -> Result<bool> {
    let mut file = File::open(src)?;
    let mut header = [0u8; 8];
    if file.read_exact(&mut header).is_err() {
        return Ok(false);
    }
    if header == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1] {
        // OLE's UTF-16 stream names may straddle the read boundary. Keep a
        // short overlap so preflight memory stays independent of file size.
        let names = ["EncryptedPackage", "EncryptedSummary"].map(|s| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        });
        let mut buf = vec![0u8; 65536];
        let mut retained = 0;
        loop {
            check(cancel)?;
            let n = file.read(&mut buf[retained..])?;
            if n == 0 {
                break;
            }
            let end = retained + n;
            if buf[..end]
                .windows(2)
                .enumerate()
                .filter(|(_, s)| *s == b"E\0")
                .any(|(at, _)| names.iter().any(|name| buf[at..end].starts_with(name)))
            {
                return Ok(true);
            }
            retained = end.min(32);
            buf.copy_within(end - retained..end, 0);
        }
    }
    Ok(false)
}

// Some Windows installations of LibreOffice omit all glyphs of an
// installed Liberation font. Probe a known document once per session,
// including a control, so that healthy installations keep their typography.
static SUBSTITUTIONS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
const FONT_SAMPLE: &str = r"{\rtf1\ansi\deff0{\fonttbl{\f0 Liberation Serif;}{\f1 Liberation Sans;}{\f2 Liberation Mono;}{\f3 Arial;}}\f0\fs24 SerifSample\par\f1 SansSample\par\f2 MonoSample\par\f3 ArialControl\par}";

fn font_policy(text: &str) -> String {
    let mut pairs = String::new();
    let text = text.split_whitespace().collect::<String>();
    if !text.contains("ArialControl") {
        return pairs;
    }
    for (i, (family, substitute)) in [
        ("Serif", "Times New Roman"),
        ("Sans", "Arial"),
        ("Mono", "Courier New"),
    ]
    .iter()
    .enumerate()
    {
        if !text.contains(&format!("{family}Sample")) {
            pairs.push_str(&format!(
                r#"
  <node oor:name="_{i}" oor:op="replace">
   <prop oor:name="ReplaceFont"><value>Liberation {family}</value></prop>
   <prop oor:name="SubstituteFont"><value>{substitute}</value></prop>
   <prop oor:name="Always"><value>true</value></prop>
   <prop oor:name="OnScreenOnly"><value>false</value></prop>
  </node>"#
            ));
        }
    }
    if pairs.is_empty() {
        return pairs;
    }
    format!(
        r#"
 <item oor:path="/org.openoffice.Office.Common/Font/Substitution">
  <prop oor:name="Replacement" oor:op="fuse"><value>true</value></prop>
 </item>
 <item oor:path="/org.openoffice.Office.Common/Font/Substitution/FontPairs">{pairs}</item>"#
    )
}

struct Libre<'a> {
    exe: &'a Path,
    profile: &'a Path,
    work: &'a Path,
    cancel: &'a AtomicBool,
}
impl Libre<'_> {
    fn export(&self, src: &Path, target: &str, dir: &str) -> Result<PathBuf> {
        check(self.cancel)?;
        let dest = self.work.join(dir);
        fs::create_dir_all(&dest)?;
        let uri = url::Url::from_directory_path(self.profile)
            .map_err(|_| anyhow::anyhow!("Invalid LibreOffice profile path."))?;
        let mut cmd = Command::new(self.exe);
        cmd.current_dir(self.work)
            .arg(format!("-env:UserInstallation={uri}"))
            .args([
                "--headless",
                "--norestore",
                "--nologo",
                "--nodefault",
                "--convert-to",
                target,
                "--outdir",
            ])
            .arg(&dest)
            .arg(src);
        crate::run(
            &mut cmd,
            &self.work.join(format!("soffice-{dir}.log")),
            self.cancel,
            300,
            "LibreOffice",
        )?;
        let result = dest
            .join(src.file_stem().context("Missing filename")?)
            .with_extension(target.split(':').next().unwrap_or("pdf"));
        ensure!(
            result.metadata().is_ok_and(|m| m.len() > 0),
            "LibreOffice could not open this document. It may be damaged."
        );
        Ok(result)
    }

    fn probe_fonts(&self) -> Result<String> {
        let input = self.work.join("font-sample.rtf");
        fs::write(&input, FONT_SAMPLE)?;
        let rendered = self.export(&input, "pdf:writer_pdf_Export", "font-sample")?;
        let txt = crate::isolate::convert(&rendered, self.work, "txt", self.cancel)?;
        ensure!(
            txt.metadata()?.len() <= 4096,
            "Unexpected font sample size."
        );
        Ok(font_policy(&fs::read_to_string(txt)?))
    }

    fn fit_book(&self, src: &Path, ext: &str) -> Result<Option<PathBuf>> {
        let input = if matches!(ext, "xlsx" | "xlsm") {
            src.to_owned()
        } else {
            self.export(src, "xlsx:Calc MS Excel 2007 XML", "intermediate")?
        };
        let fitted = self.work.join("fitted.xlsx");
        if input != src {
            safety::inspect(&input, "xlsx", self.cancel)?;
        }
        Ok(fit::fit_xlsx(&input, &fitted, self.cancel)?.then_some(fitted))
    }

    fn convert(&self, src: &Path, out: &Path, ext: &str, opts: &Options) -> Result<()> {
        let _guard = lock(&LIBRE, self.cancel)?;
        let module = match (kind(ext), ext) {
            (Some("excel"), _) | (_, "ods" | "ots" | "fods") => "calc",
            (Some("powerpoint"), _) | (_, "fodp") => "impress",
            (_, "odg" | "otg" | "fodg" | "vsd" | "vsdx" | "pub" | "emf" | "wmf") => "draw",
            _ => "writer",
        };
        // Very High macro security in our private profile. Never touch the
        // user's Office preferences or register a trusted location.
        let user = self.profile.join("user");
        fs::create_dir_all(&user)?;
        let prefs = user.join("registrymodifications.xcu");
        // The batch profile may have been updated by the last import.
        // Reinstate safety settings before each new document.
        let policy = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry">
 <item oor:path="/org.openoffice.Office.Common/Security/Scripting">
  <prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop>
  <prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="BlockUntrustedRefererLinks" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="DisableActiveContent" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="DisableOLEAutomation" oor:op="fuse"><value>true</value></prop>
  <prop oor:name="DisablePythonRuntime" oor:op="fuse"><value>true</value></prop>
 </item>
 <item oor:path="/org.openoffice.Office.Calc/Content/Update">
  <prop oor:name="Link" oor:op="fuse"><value>1</value></prop>
 </item>
 <item oor:path="/org.openoffice.Office.Writer/Content/Update">
  <prop oor:name="Link" oor:op="fuse"><value>2</value></prop>
  <prop oor:name="Field" oor:op="fuse"><value>false</value></prop>
  <prop oor:name="Chart" oor:op="fuse"><value>false</value></prop>
 </item>
</oor:items>"#;
        if SUBSTITUTIONS.get().is_none() {
            fs::write(&prefs, policy)?;
            let substitutions = self.probe_fonts().unwrap_or_default();
            check(self.cancel)?;
            let _ = SUBSTITUTIONS.set(substitutions);
        }
        let fonts = SUBSTITUTIONS.get().map_or("", String::as_str);
        fs::write(
            &prefs,
            policy.replace("</oor:items>", &format!("{fonts}</oor:items>")),
        )?;
        let flag = |v: bool| serde_json::json!({"type":"boolean","value":v.to_string()});
        let num = |v: i32| serde_json::json!({"type":"long","value":v.to_string()});
        let small = opts.quality == "small";
        let filters = serde_json::json!({
            "ExportBookmarks":flag(true),"UseTaggedPDF":flag(true),
            "UseLosslessCompression":flag(opts.quality=="max"),
            "Quality":num(if small{75}else{93}),"ReduceImageResolution":flag(small),"MaxImageResolution":num(150)
        });
        let target = format!("pdf:{module}_pdf_Export:{filters}");
        let fitted = if module == "calc" && opts.fit_sheets {
            // A nonstandard spreadsheet can still print using native settings.
            self.fit_book(src, ext).ok().flatten()
        } else {
            None
        };
        check(self.cancel)?;
        if let Some(path) = &fitted {
            safety::inspect(path, "xlsx", self.cancel)?;
        }
        let rendered = self.export(fitted.as_deref().unwrap_or(src), &target, "rendered")?;
        fs::rename(rendered, out)?;
        Ok(())
    }
}

/// Decide before starting a worker. Only Automatic may substitute engines.
fn use_microsoft(ext: &str, engine: &str, ms: bool, libre: bool) -> Result<bool> {
    // Excel AutomationSecurity does not cover Excel 4 macros. Opaque
    // legacy inputs use the private LibreOffice profile exclusively.
    if !safety::microsoft_allowed(ext) {
        ensure!(engine != "office" && libre, SAFE_LIBRE);
        return Ok(false);
    }
    match engine {
        "office" => {
            ensure!(kind(ext).is_some(), NEEDS_LIBRE);
            ensure!(ms, MISSING_MS);
            Ok(true)
        }
        "libreoffice" => {
            ensure!(libre, NEEDS_LIBRE);
            Ok(false)
        }
        _ if !ms && !libre => {
            if kind(ext).is_some() {
                bail!(NEEDS_OFFICE)
            }
            bail!(NEEDS_LIBRE)
        }
        _ => Ok(ms && !(matches!(ext, "odt" | "ott" | "odp" | "otp") && libre)),
    }
}

pub fn convert(
    src: &Path,
    out: &Path,
    work: &Path,
    profile: &Path,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let ext = src
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ext = ext.as_str();
    let _input_lock = crate::guard::input(src)?;
    if encrypted(src, cancel)? {
        bail!(PROTECTED)
    }
    let detached = safety::without_template(src, ext, work, cancel)?;
    let _detached_lock = detached.as_deref().map(crate::guard::input).transpose()?;
    let src = detached.as_deref().unwrap_or(src);
    safety::inspect(src, ext, cancel)?;
    let libre = find_libreoffice();
    let available = kind(ext).filter(|k| office_class(k).is_some());
    let use_ms = use_microsoft(ext, &opts.engine, available.is_some(), libre.is_some())?;
    if let Some(k) = available.filter(|_| use_ms) {
        let result = {
            let _guard = lock(&OFFICE, cancel)?;
            lifecycle::microsoft(k, src, out, work, opts, cancel)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) if opts.engine == "office" || libre.is_none() || e.to_string() == PROTECTED => {
                return Err(e);
            }
            Err(_) => {
                check(cancel)?;
                if out.exists() {
                    fs::remove_file(out)?;
                }
            }
        }
    }
    let exe = libre.context(NEEDS_LIBRE)?;
    Libre {
        exe: &exe,
        work,
        profile,
        cancel,
    }
    .convert(src, out, ext, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_only_fonts_missing_from_a_valid_sample() {
        assert!(font_policy("").is_empty());
        assert!(font_policy("SerifSample MonoSample").is_empty());
        assert!(font_policy("SerifSample MonoSample SansSample ArialControl").is_empty());
        let policy = font_policy("SerifSample MonoSample ArialControl");
        assert!(policy.contains("Liberation Sans"));
        assert!(!policy.contains("Liberation Serif") && !policy.contains("Liberation Mono"));
        assert!(font_policy("ArialControl").contains("Courier New"));
    }

    #[test]
    fn detects_split_ole_marker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("input.docx");
        let mut data = vec![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
        data.resize(65536, 0);
        data.extend("EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&input, data)?;
        assert!(encrypted(&input, &AtomicBool::new(false))?);
        Ok(())
    }

    #[test]
    fn explicit_engine_never_silently_substituted() -> Result<()> {
        assert_eq!(
            use_microsoft("docx", "auto", false, false)
                .unwrap_err()
                .to_string(),
            NEEDS_OFFICE
        );
        assert_eq!(
            use_microsoft("odt", "office", false, true)
                .unwrap_err()
                .to_string(),
            MISSING_MS
        );
        assert_eq!(
            use_microsoft("docx", "libreoffice", true, false)
                .unwrap_err()
                .to_string(),
            NEEDS_LIBRE
        );
        assert!(!use_microsoft("xls", "auto", true, true)?);
        assert!(use_microsoft("xls", "office", true, true).is_err());
        assert!(use_microsoft("xls", "auto", true, false).is_err());
        assert!(!use_microsoft("odp", "auto", true, true)?);
        assert!(use_microsoft("odp", "auto", true, false)?);
        assert!(use_microsoft("pptx", "auto", true, true)?);
        Ok(())
    }

    #[test]
    fn engine_map_matches_formats() {
        assert_eq!(kind("ott"), Some("word"));
        assert_eq!(kind("xlsb"), Some("excel"));
        assert_eq!(kind("otp"), Some("powerpoint"));
        assert!(kind("ods").is_none());
        assert!(kind("pub").is_none());
    }
}
