//! Parse untrusted binary formats outside the interactive process. The
//! private pipe stays empty until Windows has imposed the worker's job limits.
//! A job constrains resources and children. It is not a security principal.
use super::*;
use std::io::Read;
use std::sync::mpsc;
use windows_sys::Win32::System::Threading::{ProcessDynamicCodePolicy, SetProcessMitigationPolicy};
const FAILED: &str = "The file could not be processed safely.";
const REQUEST_LIMIT: u64 = 16 * guard::MIB;
const OUTPUT_LIMIT: u64 = 2 * 1024 * guard::MIB;
const PREFIX: &str = "rusty-parser-";

impl ChildJob {
    pub(crate) fn new(single: bool) -> Result<Self> {
        // SAFETY: this non-inheritable job has one owning handle and an
        // initialized limits structure with a matching information class.
        unsafe {
            let job = Self(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
            ensure!(!job.0.is_null(), FAILED);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            limits.BasicLimitInformation.ActiveProcessLimit = if single { 1 } else { 48 };
            limits.JobMemoryLimit = if single { 2048 << 20 } else { 3072 << 20 };
            ensure!(
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32
                ) != 0,
                FAILED
            );
            Ok(job)
        }
    }
    pub(crate) fn attach(&self, c: &mut std::process::Child) -> Result<()> {
        if unsafe { AssignProcessToJobObject(self.0, c.as_raw_handle()) } == 0 {
            let _ = c.kill();
            let _ = c.wait();
            bail!(FAILED);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Task {
    Picture(PathBuf, Options),
    Validate(PathBuf),
    Merge(Vec<(PathBuf, String)>),
    Export(PathBuf, String),
    Find(PathBuf, String),
    Count(PathBuf),
    Page(PathBuf, ui::reader::Request),
}

impl Task {
    fn execute(self, work: &Path) -> Result<Vec<u8>> {
        let cancel = AtomicBool::new(false);
        let out = work.join("result.pdf");
        match self {
            Self::Picture(src, o) => {
                o.validate()?;
                let _input = guard::input(&src)?;
                ensure!(
                    matches!(kind(&src), "Picture" | "Drawing") && !out.exists(),
                    FAILED
                );
                images::convert(&src, &out, &o, &cancel)?;
                pdf::validate(&out)?;
            }
            Self::Validate(path) => {
                let _input = guard::pdf_file(&path)?;
                pdf::validate(&path)?;
            }
            Self::Merge(parts) => {
                ensure!(
                    !parts.is_empty() && parts.len() <= guard::MAX_PAGES as usize && !out.exists(),
                    FAILED
                );
                for (path, _) in &parts {
                    guard::pdf_file(path)?;
                }
                pdf::merge(&parts, &out, &cancel)?;
                pdf::validate(&out)?;
            }
            Self::Export(src, fmt) => {
                let _input = guard::pdf_file(&src)?;
                let result = export::convert(&src, work, &fmt, &cancel)?;
                return Ok(vec![u8::from(result.is_dir())]);
            }
            Self::Find(src, query) => {
                let _input = guard::pdf_file(&src)?;
                ensure!(query.len() <= 1024, FAILED);
                return Ok(serde_json::to_vec(&export::matching_pages(
                    &src, &query, &cancel,
                )?)?);
            }
            Self::Count(src) => {
                let _input = guard::pdf_file(&src)?;
                return Ok(render::Document::open(&src)?.len().to_le_bytes().to_vec());
            }
            Self::Page(src, q) => {
                let _input = guard::pdf_file(&src)?;
                return ui::reader::render_page(&src, q);
            }
        }
        Ok(Vec::new())
    }
    fn output_limit(&self) -> u64 {
        match self {
            Self::Page(..) => 128 * guard::MIB,
            _ => 128 * 1024,
        }
    }
    fn timeout(&self) -> u64 {
        match self {
            Self::Page(..) | Self::Count(_) => 45,
            Self::Export(..) | Self::Merge(_) => 300,
            _ => 120,
        }
    }
}

pub fn child() -> Result<i32> {
    // No executable code generation is needed by image or PDF decoders.
    let policy = 1u32;
    ensure!(
        unsafe {
            SetProcessMitigationPolicy(ProcessDynamicCodePolicy, (&policy as *const u32).cast(), 4)
        } != 0,
        FAILED
    );
    let work = guard::local_path(&env::current_dir()?)?;
    ensure!(
        work.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PREFIX)),
        FAILED
    );
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(REQUEST_LIMIT + 1)
        .read_to_end(&mut input)?;
    ensure!(input.len() as u64 <= REQUEST_LIMIT, FAILED);
    let task: Task = serde_json::from_slice(&input)?;
    match task.execute(&work) {
        Ok(bytes) => {
            io::stdout().lock().write_all(&bytes)?;
            Ok(0)
        }
        Err(e) => {
            let msg = format!("{e:#}").chars().take(2048).collect::<String>();
            io::stdout().lock().write_all(msg.as_bytes())?;
            Ok(1)
        }
    }
}

fn scratch(parent: Option<&Path>) -> Result<tempfile::TempDir> {
    let root = guard::local_path(parent.unwrap_or(&env::temp_dir()))?;
    fs::create_dir_all(&root)?;
    Ok(tempfile::Builder::new().prefix(PREFIX).tempdir_in(root)?)
}

fn process(task: Task, dir: &Path, stop: &AtomicBool) -> Result<Vec<u8>> {
    check(stop)?;
    // The unit-test executable is the Rust harness, not the application.
    // CLI and GUI integration tests exercise the production job boundary.
    if cfg!(test) {
        return task.execute(dir);
    }
    let cap = task.output_limit();
    let deadline = Instant::now() + Duration::from_secs(task.timeout());
    let request = serde_json::to_vec(&task)?;
    ensure!(request.len() as u64 <= REQUEST_LIMIT, FAILED);
    let job = ChildJob::new(true)?;
    let mut child = Command::new(env::current_exe()?)
        .arg("--parser-worker")
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    job.attach(&mut child)?;
    let mut stdin = child.stdin.take().context(FAILED)?;
    let stdout = child.stdout.take().context(FAILED)?;
    let (tx, rx) = mpsc::sync_channel(1);
    let io_thread = thread::Builder::new().spawn(move || {
        let transfer = || -> Result<Vec<u8>> {
            stdin.write_all(&request)?;
            drop(stdin);
            let mut result = Vec::new();
            stdout.take(cap + 1).read_to_end(&mut result)?;
            ensure!(result.len() as u64 <= cap, FAILED);
            let status = child.wait()?;
            if !status.success() {
                if status.code() == Some(1) && !result.is_empty() && result.len() <= 8192 {
                    bail!("{}", String::from_utf8_lossy(&result));
                }
                bail!(FAILED);
            }
            Ok(result)
        };
        let _ = tx.send(transfer());
    })?;
    let result = loop {
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(value) => break value,
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(anyhow::anyhow!(FAILED)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if stop.load(Ordering::Acquire) {
            break Err(anyhow::anyhow!("Cancelled"));
        }
        if Instant::now() >= deadline {
            break Err(anyhow::anyhow!(
                "File processing took too long and was stopped."
            ));
        }
        if let Err(error) = check_workspace(|| output_bytes(dir, 0)) {
            break Err(error);
        }
    };
    // Closing the last job handle releases blocked pipe I/O on cancellation.
    drop(job);
    io_thread.join().map_err(|_| anyhow::anyhow!(FAILED))?;
    check(stop)?;
    result
}

// The parser may rename its result and remove temporary directories while
// we enumerate them. On an I/O race, take one fresh measurement. Never
// accept a partial count, retry a policy violation, or relax the byte limit.
fn check_workspace(mut measure: impl FnMut() -> Result<u64>) -> Result<()> {
    let bytes = match measure() {
        Err(error) if error.is::<io::Error>() => {
            thread::sleep(Duration::from_millis(4));
            measure().context(FAILED)?
        }
        other => other?,
    };
    ensure!(
        bytes <= OUTPUT_LIMIT,
        "This file exceeds the processing limits."
    );
    Ok(())
}

fn output_bytes(dir: &Path, depth: u32) -> Result<u64> {
    ensure!(depth <= 2, FAILED);
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let m = match entry.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(!m.is_symlink(), FAILED);
        if m.is_dir() {
            match output_bytes(&entry.path(), depth + 1) {
                Ok(n) => total = total.saturating_add(n),
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
                Err(e) => return Err(e),
            }
        } else {
            total = total.saturating_add(m.len());
        }
    }
    Ok(total)
}
pub(crate) fn read(task: Task, stop: &AtomicBool) -> Result<Vec<u8>> {
    let dir = scratch(None)?;
    process(task, dir.path(), stop)
}
pub fn validate(path: &Path, stop: &AtomicBool) -> Result<()> {
    read(Task::Validate(path.into()), stop).map(|_| ())
}
fn create_pdf(task: Task, out: &Path, stop: &AtomicBool) -> Result<()> {
    let dir = scratch(out.parent())?;
    process(task, dir.path(), stop)?;
    let file = dir.path().join("result.pdf");
    guard::pdf_file(&file)?;
    ensure!(!out.exists(), FAILED);
    fs::rename(file, out)?;
    Ok(())
}
pub fn merge(parts: &[(PathBuf, String)], out: &Path, stop: &AtomicBool) -> Result<()> {
    create_pdf(Task::Merge(parts.to_vec()), out, stop)
}
pub fn picture(src: &Path, out: &Path, o: &Options, stop: &AtomicBool) -> Result<()> {
    create_pdf(Task::Picture(src.into(), o.clone()), out, stop)
}

pub fn convert(input: &Path, folder: &Path, fmt: &str, stop: &AtomicBool) -> Result<PathBuf> {
    check(stop)?;
    let src = guard::local_path(input)?;
    let _input = guard::pdf_file(&src)?;
    let folder = guard::local_path(folder)?;
    let dir = scratch(Some(&folder))?;
    ensure!(
        matches!(
            fmt,
            "png" | "jpg" | "docx" | "pptx" | "pptx-image" | "txt" | "html"
        ),
        FAILED
    );
    let flag = process(Task::Export(src.clone(), fmt.to_owned()), dir.path(), stop)?;
    let album = match flag.as_slice() {
        [0] => false,
        [1] if matches!(fmt, "png" | "jpg") => true,
        _ => bail!(FAILED),
    };
    let title = if album {
        format!("{} ({})", stem(&src), fmt.to_ascii_uppercase())
    } else {
        stem(&src)
    };
    let suffix = if album {
        String::new()
    } else {
        format!(".{}", crate::export_extension(fmt))
    };
    let path = guard::local_path(&dir.path().join(format!("{title}{suffix}")))?;
    ensure!(output_bytes(dir.path(), 0)? <= OUTPUT_LIMIT, FAILED);
    if album {
        let mut count = 0;
        for entry in fs::read_dir(&path)? {
            let file = guard::local_path(&entry?.path())?;
            ensure!(
                ext(&file) == fmt
                    && stem(&file).bytes().all(|b| b.is_ascii_digit())
                    && file.is_file(),
                FAILED
            );
            count += 1;
        }
        ensure!(count > 0 && count <= guard::MAX_PAGES, FAILED);
    } else {
        ensure!(path.is_file() && path.metadata()?.len() > 0, FAILED);
    }
    export::publish(&path, &folder, &title, &suffix, stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_poll_retries_one_io_failure_but_still_enforces_the_limit() {
        let transient = || anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied));
        for bytes in [OUTPUT_LIMIT, OUTPUT_LIMIT + 1] {
            let mut calls = 0;
            let result = check_workspace(|| {
                calls += 1;
                if calls == 1 {
                    Err(transient())
                } else {
                    Ok(bytes)
                }
            });
            assert_eq!(calls, 2);
            assert_eq!(result.is_ok(), bytes <= OUTPUT_LIMIT);
        }
        let mut calls = 0;
        let result = check_workspace(|| {
            calls += 1;
            Err(transient())
        });
        assert_eq!(calls, 2);
        assert!(result.unwrap_err().is::<io::Error>());
        for failure in [false, true] {
            let mut calls = 0;
            let result = check_workspace(|| {
                calls += 1;
                ensure!(!failure, FAILED);
                Ok(OUTPUT_LIMIT + 1)
            });
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }
}
