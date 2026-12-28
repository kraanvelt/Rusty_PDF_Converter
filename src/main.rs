#![windows_subsystem = "windows"]
mod association;
mod engine;
mod export;
mod guard;
mod i18n;
mod isolate;
mod render;
mod settings;
use i18n::tr;
const APP_NAME: &str = "Rusty PDF Converter";
mod images;
mod office;
mod pdf;
mod ui;
mod web;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::{JobObjects::*, Threading::CREATE_NO_WINDOW},
};

const PAPERS: [&str; 5] = ["A4", "Letter", "Legal", "A3", "A5"];
const QUALITY: [&str; 3] = ["high", "max", "small"];
const ENGINES: [&str; 3] = ["auto", "office", "libreoffice"];
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Options {
    pub page_size: String,
    pub picture_page: String,
    pub picture_margin_mm: f64,
    pub quality: String,
    pub engine: String,
    pub fit_sheets: bool,
    pub language: String,
    pub combine: bool,
    pub folder: String,
    pub open_after: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            page_size: "A4".into(),
            picture_page: "page".into(),
            picture_margin_mm: 0.,
            quality: "high".into(),
            engine: "auto".into(),
            fit_sheets: true,
            language: "en".into(),
            combine: false,
            folder: String::new(),
            open_after: false,
        }
    }
}
impl Options {
    fn validate(&self) -> Result<()> {
        ensure!(
            PAPERS.contains(&self.page_size.as_str()),
            "Invalid paper size"
        );
        ensure!(QUALITY.contains(&self.quality.as_str()), "Invalid quality");
        ensure!(ENGINES.contains(&self.engine.as_str()), "Invalid engine");
        ensure!(i18n::find(&self.language).is_some(), "Invalid language");
        ensure!(
            matches!(self.picture_page.as_str(), "page" | "image")
                && (0.0..=50.0).contains(&self.picture_margin_mm),
            "Invalid picture settings"
        );
        Ok(())
    }
}
pub fn paper(size: &str) -> (f64, f64) {
    let mm = 72. / 25.4;
    match size {
        "Letter" => (612., 792.),
        "Legal" => (612., 1008.),
        "A3" => (297. * mm, 420. * mm),
        "A5" => (148. * mm, 210. * mm),
        _ => (210. * mm, 297. * mm),
    }
}
static TYPES: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(include_str!("types.json")).unwrap());
fn ext(p: &Path) -> String {
    p.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
fn kind(p: &Path) -> &'static str {
    TYPES
        .get(&ext(p))
        .map(String::as_str)
        .unwrap_or("Unsupported")
}
fn stem(p: &Path) -> String {
    p.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
pub fn app_dir() -> PathBuf {
    env::current_exe()
        .expect("exe")
        .parent()
        .unwrap()
        .to_owned()
}
pub fn resource(name: &str) -> PathBuf {
    let path = app_dir().join("resources").join(name);
    if cfg!(debug_assertions) && !path.exists() {
        return Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join(name);
    }
    path
}
pub fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    Ok(())
}

// The job contains only this headless renderer and its descendants. Never touch an existing desktop app.
struct ChildJob(*mut std::ffi::c_void);
impl Drop for ChildJob {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
pub fn run(
    cmd: &mut Command,
    log: &Path,
    cancel: &AtomicBool,
    timeout: u64,
    name: &str,
) -> Result<String> {
    check(cancel)?;
    let program = Path::new(cmd.get_program());
    ensure!(
        program.is_absolute() && guard::local_path(program)?.is_file(),
        "Invalid renderer path"
    );
    let job = ChildJob::new(false)?;
    let file = File::create_new(log)?;
    let mut child = cmd
        .current_dir(log.parent().context("Missing work directory")?)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()
        .with_context(|| format!("Could not start {name}"))?;
    job.attach(&mut child)?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "{name} could not process this file.");
            break;
        }
        if log.metadata().is_ok_and(|m| m.len() > 4 * guard::MIB) {
            bail!("The renderer produced too much diagnostic output.");
        }
        if check(cancel).is_err() || start.elapsed() >= Duration::from_secs(timeout) {
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            check(cancel)?;
            bail!("{name} took too long and was stopped.")
        }
        thread::sleep(Duration::from_millis(30));
    }
    check(cancel)?;
    use std::io::Read;
    let mut bytes = Vec::new();
    File::open(log)?.take(guard::MIB).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Default)]
struct Scan {
    files: Vec<PathBuf>,
    issues: Vec<String>,
}
fn scan(paths: Vec<PathBuf>, include_pdfs: bool, cancel: &AtomicBool) -> Scan {
    use std::os::windows::fs::MetadataExt;
    let mut result = Scan::default();
    let mut seen = HashSet::new();
    const LIMIT: usize = 25_000;
    if paths.len() > LIMIT {
        result.issues.push("Too many files in one batch.".into());
        return result;
    }
    let mut budget = LIMIT - paths.len();
    let mut queue: Vec<_> = paths.into_iter().rev().map(|p| (p, 0usize)).collect();
    while let Some((p, depth)) = queue.pop() {
        if check(cancel).is_err() {
            break;
        }
        if result.issues.len() >= 128 {
            result.issues.push("Too many skipped files.".into());
            break;
        }
        let path = match guard::local_path(&p) {
            Ok(path) => path,
            Err(e) => {
                result.issues.push(format!("{} ({e})", p.display()));
                continue;
            }
        };
        if !seen.insert(path.to_string_lossy().to_lowercase()) {
            continue;
        }
        let m = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                result.issues.push(format!("{} ({e})", path.display()));
                continue;
            }
        };
        if m.is_dir() {
            if depth != 0 && m.file_attributes() & 0x400 != 0 && m.file_type().is_symlink() {
                continue;
            }
            if depth > 64 {
                result
                    .issues
                    .push("Folder nesting exceeds the processing limits.".into());
                continue;
            }
            let mut children = vec![];
            match fs::read_dir(&path) {
                Ok(dir) => {
                    for item in dir {
                        if budget == 0 {
                            result.issues.push("Too many files in one batch.".into());
                            return result;
                        }
                        budget -= 1;
                        if check(cancel).is_err() {
                            return result;
                        }
                        match item {
                            Ok(f) => {
                                let n = f.file_name().to_string_lossy().to_lowercase();
                                if n.starts_with("~$") || n.starts_with('.') {
                                    continue;
                                }
                                let isdir = f.file_type().is_ok_and(|t| t.is_dir());
                                if isdir
                                    || (kind(&f.path()) != "Unsupported"
                                        && (include_pdfs || ext(&f.path()) != "pdf"))
                                {
                                    children.push((isdir, n, f.path()))
                                }
                            }
                            Err(e) => result.issues.push(format!("{} ({e})", path.display())),
                        }
                    }
                }
                Err(e) => result.issues.push(format!("{} ({e})", path.display())),
            }
            children.sort_unstable();
            queue.extend(children.into_iter().rev().map(|(_, _, p)| (p, depth + 1)));
        } else if kind(&path) == "Unsupported" {
            result
                .issues
                .push(format!("{} (unsupported)", path.display()))
        } else {
            result.files.push(path)
        }
    }
    result
}
fn clean_name(s: &str) -> String {
    let safe: String = s
        .chars()
        .map(|ch| {
            if guard::deceptive(ch) || r#"<>:"/\|?*"#.contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let mut name = safe.trim_matches([' ', '.']);
    if name.to_ascii_lowercase().ends_with(".pdf") {
        name = name[..name.len() - 4].trim_matches([' ', '.'])
    }
    if guard::reserved(name) {
        format!("_{name}")
    } else {
        name.into()
    }
}
fn cli(args: &[String]) -> Result<i32> {
    let mut opts = Options::default();
    let (mut paths, mut log, mut stop) = (Vec::new(), None, None);
    let (mut combined, mut partial, mut include, mut positional) =
        (String::new(), false, false, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if positional {
            paths.push(PathBuf::from(arg));
            continue;
        }
        let (key, v) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        let mut val = || {
            v.map(str::to_owned)
                .or_else(|| it.next().cloned())
                .with_context(|| format!("Missing value for {key}"))
        };
        match key {
            "--" => positional = true,
            "-o" | "--output" => opts.folder = val()?,
            "--combine" => {
                opts.combine = true;
                combined = clean_name(&val()?);
            }
            "--allow-partial" => partial = true,
            "--include-pdfs" => include = true,
            "--picture-page" => opts.picture_page = val()?,
            "--margin-mm" => opts.picture_margin_mm = val()?.parse()?,
            "--page-size" => opts.page_size = val()?,
            "--quality" => opts.quality = val()?,
            "--language" => opts.language = val()?,
            "--no-fit-sheets" => opts.fit_sheets = false,
            "--engine" => opts.engine = val()?,
            "--log" => log = Some(guard::local_path(Path::new(&val()?))?),
            "--cancel-file" => stop = Some(guard::local_path(Path::new(&val()?))?),
            "-h" | "--help" => {
                let _ = writeln!(io::stdout(), "{}", include_str!("../usage.txt"));
                return Ok(0);
            }
            _ if arg.starts_with('-') => bail!("Unknown option {key}"),
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    opts.validate()?;
    if !opts.folder.is_empty() {
        guard::local_path(Path::new(&opts.folder))?;
    }
    if combined.is_empty() {
        combined = tr(&opts.language, "Combined")
    }
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(file) = stop {
        cancel.store(file.exists(), Ordering::Release);
        let flag = cancel.clone();
        thread::spawn(move || {
            loop {
                if file.exists() {
                    flag.store(true, Ordering::Release);
                    break;
                }
                thread::sleep(Duration::from_millis(40))
            }
        });
    }
    let mut scanned = scan(paths.clone(), opts.combine || include, &cancel);
    let mut logger = None;
    if let Some(log) = log {
        ensure!(
            !paths
                .iter()
                .any(|p| std::path::absolute(p).ok().as_ref() == Some(&log))
                && matches!(ext(&log).as_str(), "log" | "txt" | "tsv"),
            "Choose a new .log, .txt or .tsv filename distinct from all inputs."
        );
        if let Some(p) = log.parent() {
            fs::create_dir_all(p)?
        }
        logger = Some(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&log)
                .with_context(|| {
                    format!("Choose a new log file. Cannot create {}", log.display())
                })?,
        );
    }
    let mut lines: Vec<_> = scanned
        .issues
        .drain(..)
        .map(|err| format!("FAILED\t{err}"))
        .collect();
    let mut failed = !lines.is_empty();
    if cancel.load(Ordering::Acquire) {
        lines.push(tr(&opts.language, "Cancelled"));
        failed = true
    } else if scanned.files.is_empty() {
        lines.push(tr(&opts.language, "No supported files found."));
        failed = true
    } else {
        let files = &scanned.files;
        let batch = engine::batch(
            files,
            &opts,
            &combined,
            &cancel,
            |_, _| {},
            |_, _| partial,
            failed,
        );
        for (f, state) in files.iter().zip(&batch.items) {
            let detail = |msg: &str| tr(&opts.language, msg).replace(['\n', '\r'], " ");
            match state {
                engine::State::Saved(p) => {
                    lines.push(format!("OK\t{}\t{}", f.display(), p.display()))
                }
                engine::State::Failed(msg) => {
                    failed = true;
                    lines.push(format!("FAILED\t{}\t{}", f.display(), detail(msg)))
                }
                _ => {
                    failed = true;
                    lines.push(format!(
                        "NOT_SAVED\t{}\t{}",
                        f.display(),
                        detail(state.label())
                    ))
                }
            }
        }
        if let Some(p) = batch.combined {
            lines.push(format!("COMBINED\t{}", p.display()))
        }
        if let Some(m) = batch.error {
            failed = true;
            lines.push(format!("FAILED\t{}", tr(&opts.language, &m)))
        }
    }
    let report = lines.join("\n");
    if let Some(mut f) = logger.take() {
        writeln!(f, "{report}")?;
        f.flush()?
    }
    let _ = writeln!(io::stdout(), "{report}");
    Ok(i32::from(failed || cancel.load(Ordering::Acquire)))
}
// The two PowerPoint choices both produce standard .pptx files.
fn export_extension(format: &str) -> &str {
    match format {
        "pptx-image" => "pptx",
        other => other,
    }
}

fn export_cli(args: &[String]) -> Result<i32> {
    let [format, input, rest @ ..] = args else {
        bail!("Expected --export FORMAT INPUT.pdf [-o DIRECTORY]");
    };
    let input = guard::local_path(Path::new(input))?;
    let folder = match rest {
        [] => input.parent().context("Missing input folder")?.to_owned(),
        [key, path] if key == "-o" || key == "--output" => guard::local_path(Path::new(path))?,
        _ => bail!("Expected -o DIRECTORY"),
    };
    let format = format.to_ascii_lowercase();
    let format = if format == "jpeg" { "jpg" } else { &format };
    ensure!(
        matches!(
            format,
            "png" | "jpg" | "docx" | "pptx" | "pptx-image" | "txt" | "html"
        ),
        "Unknown export format"
    );
    match isolate::convert(&input, &folder, format, &AtomicBool::new(false)) {
        Ok(output) => {
            let _ = writeln!(io::stdout(), "{}", output.display());
            Ok(0)
        }
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e:#}");
            Ok(1)
        }
    }
}
fn main() {
    // Avoid loading late-bound DLLs from the document directory or PATH.
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        std::process::exit(2);
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            let _ = writeln!(io::stdout(), "{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        // Keep licence texts available even when only the portable EXE is copied.
        Some("--licenses" | "--licences") if args.len() == 1 => {
            let mut out = io::stdout().lock();
            let result = out
                .write_all(include_bytes!("../LICENSE"))
                .and_then(|_| out.write_all(b"\n"))
                .and_then(|_| out.write_all(include_bytes!("../resources/THIRD-PARTY-NOTICES.txt")))
                .and_then(|_| out.flush());
            result.map(|_| 0).context("Cannot write licence notices")
        }
        Some("--parser-worker") if args.len() == 1 => isolate::child(),
        Some("--export") => export_cli(&args[1..]),
        Some("--register-reader") if args.len() == 1 => association::register().map(|_| 0),
        Some("--unregister-reader") if args.len() == 1 => association::unregister().map(|_| 0),
        Some("--read" | "--export-dialog") => {
            ui::reader::start(args.get(1).map(PathBuf::from), args[0] == "--export-dialog")
                .map(|_| 0)
        }
        Some(path) if args.len() == 1 && ext(Path::new(path)) == "pdf" => {
            ui::reader::start(Some(path.into()), false).map(|_| 0)
        }
        Some("--office-worker") => office::worker(&args[1..]).map(|_| 0),
        Some("--convert") => cli(&args[1..]),
        _ => ui::start(args).map(|_| 0),
    };
    let code = match result {
        Ok(x) => x,
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e:#}");
            2
        }
    };
    std::process::exit(code)
}
