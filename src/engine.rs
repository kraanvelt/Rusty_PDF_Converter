use super::*;
use std::sync::{Mutex, atomic::AtomicUsize};
use tempfile::{Builder, TempDir};

#[derive(Clone, Debug)]
pub enum State {
    Ready,
    Waiting,
    Running,
    Prepared,
    Saved(PathBuf),
    Failed(String),
    Cancelled,
}
impl State {
    pub fn label(&self) -> &str {
        match self {
            Self::Ready => "Ready",
            Self::Waiting => "Waiting",
            Self::Running => "Converting…",
            Self::Prepared => "Prepared",
            Self::Saved(_) => "Converted",
            Self::Failed(e) => e,
            Self::Cancelled => "Cancelled",
        }
    }
}
pub struct Batch {
    pub items: Vec<State>,
    pub combined: Option<PathBuf>,
    pub error: Option<String>,
}
fn render(
    src: &Path,
    work: &Path,
    profile: &Path,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    check(cancel)?;
    // Keep the inspected file read-only through conversion.
    let _input = guard::input(src)?;
    let out = work.join("result.pdf");
    let suffix = ext(src);
    match kind(src) {
        "PDF" => {
            fs::copy(src, &out)?;
        }
        "Picture" if suffix != "svg" => {
            isolate::picture(src, &out, opts, cancel)?;
            return Ok(out);
        }
        "Drawing"
            if matches!(suffix.as_str(), "emf" | "wmf") && office::find_libreoffice().is_none() =>
        {
            isolate::picture(src, &out, opts, cancel)?;
            return Ok(out);
        }
        "Unsupported" => bail!("Unsupported"),
        other => {
            let is_office = matches!(
                other,
                "Drawing" | "Word document" | "Spreadsheet" | "Presentation"
            );
            if is_office {
                let input = work.join(format!("input.{suffix}"));
                fs::copy(src, &input)?;
                office::convert(&input, &out, work, profile, opts, cancel)?;
            } else {
                web::convert(src, &out, work, opts, cancel)?;
            }
        }
    }
    check(cancel)?;
    isolate::validate(&out, cancel)?;
    Ok(out)
}

// Stage on the destination volume, then publish in one no-clobber operation.
fn deliver(pdf: &Path, folder: &Path, stem: &str, cancel: &AtomicBool) -> Result<PathBuf> {
    check(cancel)?;
    guard::local_path(folder)?;
    fs::create_dir_all(folder)?;
    let mut part = Builder::new()
        .prefix(".~")
        .suffix(".part")
        .tempfile_in(folder)?;
    let mut source = File::open(pdf)?;
    io::copy(&mut source, part.as_file_mut())?;
    part.as_file_mut().flush()?;
    let mut path = part.into_temp_path();
    for n in 0..100_000 {
        check(cancel)?;
        let name = if n == 0 {
            format!("{stem}.pdf")
        } else {
            format!("{stem} ({n}).pdf")
        };
        let dest = folder.join(&name);
        match path.persist_noclobber(&dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => path = e.path,
            Err(e) => return Err(e.error.into()),
        }
    }
    bail!("Too many files with the same name.")
}
fn folder(opts: &Options, src: &Path) -> PathBuf {
    if opts.folder.is_empty() {
        src.parent().unwrap_or(Path::new(".")).into()
    } else {
        opts.folder.clone().into()
    }
}
pub fn batch(
    files: &[PathBuf],
    opts: &Options,
    combined: &str,
    cancel: &AtomicBool,
    progress: impl Fn(usize, State) + Sync,
    allow_partial: impl Fn(usize, usize) -> bool,
    missing: bool,
) -> Batch {
    let n = files.len();
    let mut result = Batch {
        items: vec![State::Waiting; n],
        combined: None,
        error: None,
    };
    let root = match Builder::new().prefix("rusty-pdf-").tempdir() {
        Ok(t) => t,
        Err(e) => {
            result.error = Some(e.to_string());
            return result;
        }
    };
    let profile = root.path().join("lo-profile");
    let counter = AtomicUsize::new(0);
    let parts = Mutex::new(vec![None; n]);
    let states = Mutex::new(vec![State::Waiting; n]);
    let one = |i: usize| -> Result<State> {
        let src = &files[i];
        check(cancel)?;
        progress(i, State::Running);
        let work = TempDir::new_in(root.path())?;
        let pdf = render(src, work.path(), &profile, opts, cancel)?;
        if opts.combine {
            let staged = root.path().join(format!("part-{i}.pdf"));
            fs::rename(pdf, &staged)?;
            parts.lock().unwrap()[i] = Some((staged, stem(src)));
            Ok(State::Prepared)
        } else {
            let dest = deliver(&pdf, &folder(opts, src), &stem(src), cancel)?;
            Ok(State::Saved(dest))
        }
    };
    let worker = || loop {
        let i = counter.fetch_add(1, Ordering::Relaxed);
        if i >= n {
            break;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| one(i)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Conversion failed.")));
        let state = match outcome {
            Ok(s) => s,
            Err(_) if check(cancel).is_err() => State::Cancelled,
            Err(e) => State::Failed(format!("{e:#}")),
        };
        states.lock().unwrap()[i] = state.clone();
        progress(i, state)
    };
    // Two renderers bound the number of simultaneous large decodes and browser jobs.
    thread::scope(|scope| {
        if n > 1 {
            scope.spawn(worker);
        }
        worker();
    });
    result.items = states.into_inner().unwrap();
    if !opts.combine || n == 0 {
        return result;
    }
    let parts: Vec<_> = parts.into_inner().unwrap().into_iter().flatten().collect();
    let save = || -> Result<PathBuf> {
        check(cancel)?;
        ensure!(!parts.is_empty(), "No files could be combined.");
        if parts.len() != n || missing {
            ensure!(
                allow_partial(parts.len(), n),
                "Incomplete batch. Combined PDF was not saved."
            );
        }
        check(cancel)?;
        progress(n, State::Running);
        let out = root.path().join("combined.pdf");
        isolate::merge(&parts, &out, cancel)?;
        check(cancel)?;
        deliver(&out, &folder(opts, &files[0]), combined, cancel)
    };
    match save() {
        Ok(path) => {
            for state in &mut result.items {
                if matches!(state, State::Prepared) {
                    *state = State::Saved(path.clone());
                }
            }
            result.combined = Some(path);
        }
        Err(e) => {
            for state in &mut result.items {
                if matches!(state, State::Prepared) {
                    *state = if check(cancel).is_err() {
                        State::Cancelled
                    } else {
                        State::Ready
                    };
                }
            }
            result.error = Some(format!("{e:#}"))
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelling_during_final_merge_does_not_publish() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.png");
        image::RgbImage::new(50, 50).save(&source).unwrap();
        let opts = Options {
            combine: true,
            ..Default::default()
        };
        let cancelled = AtomicBool::new(false);
        let result = batch(
            &[source],
            &opts,
            "merged",
            &cancelled,
            |n, _| {
                if n == 1 {
                    cancelled.store(true, Ordering::Release)
                }
            },
            |_, _| false,
            false,
        );
        assert!(result.combined.is_none());
        assert!(!dir.path().join("merged.pdf").exists());
        assert!(matches!(result.items[0], State::Cancelled));
    }

    #[test]
    fn cancelled_delivery_cleans_parts() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test");
        fs::write(&p, b"test").unwrap();
        assert!(deliver(&p, dir.path(), "sample", &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn existing_pdf_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("test");
        fs::write(&p, b"test").unwrap();
        let out = dir.path().join("first.pdf");
        fs::write(&out, b"precious").unwrap();
        let delivered = deliver(&p, dir.path(), "first", &AtomicBool::new(false)).unwrap();
        assert_eq!(delivered.file_name().unwrap(), "first (1).pdf");
        assert_eq!(fs::read(out).unwrap(), b"precious");
    }
}
