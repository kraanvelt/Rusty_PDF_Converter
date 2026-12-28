//! Shared local-file boundary for drag/drop, CLI, shell registration and workers.
use crate::{ext, kind};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub const MIB: u64 = 1 << 20;
pub const PDF_MAX: u64 = 512 * MIB;
pub const MAX_PAGES: u32 = 10_000;
const UNSAFE_PATH: &str = "Choose a regular file or folder on a local drive.";
const LARGE: &str = "This file exceeds the processing limits.";

pub fn reserved(s: &str) -> bool {
    let head = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        head.as_str(),
        "AUX" | "NUL" | "PRN" | "CON" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || ["COM", "LPT"].iter().any(|p| {
        head.strip_prefix(p).is_some_and(|n| {
            n.chars().count() == 1
                && n.starts_with([
                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                ])
        })
    })
}
pub fn deceptive(ch: char) -> bool {
    ch.is_control() || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

fn syntax(path: &Path) -> Result<()> {
    let name = path.to_str().context(UNSAFE_PATH)?;
    ensure!(
        !name.is_empty() && !name.chars().any(deceptive),
        UNSAFE_PATH
    );
    // Block network paths, NT device names, alternate streams and ambiguous
    // Win32 aliases before calling any API that could contact a remote host.
    let name = name.replace('/', "\\");
    ensure!(
        !name.starts_with("\\\\") && !name.starts_with("\\??\\"),
        UNSAFE_PATH
    );
    let tail = if name.as_bytes().get(1) == Some(&b':') {
        ensure!(
            name.as_bytes()[0].is_ascii_alphabetic() && name.as_bytes().get(2) == Some(&b'\\'),
            UNSAFE_PATH
        );
        &name[2..]
    } else {
        &name
    };
    ensure!(
        !tail.contains([':', '*', '?', '"', '<', '>', '|']),
        UNSAFE_PATH
    );
    for part in tail.split('\\').filter(|p| !matches!(*p, "" | "." | "..")) {
        ensure!(!part.ends_with(['.', ' ']) && !reserved(part), UNSAFE_PATH);
    }
    Ok(())
}

pub fn local_path(path: &Path) -> Result<PathBuf> {
    syntax(path)?;
    let abs = std::path::absolute(path)?;
    syntax(&abs)?;
    let root = abs.to_str().and_then(|s| s.get(..3)).context(UNSAFE_PATH)?;
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // Local removable, fixed, optical and RAM drives. Fail closed for an
    // unknown drive or a mapped share.
    ensure!(
        matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3 | 5 | 6),
        UNSAFE_PATH
    );
    for entry in abs
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip(1)
    {
        match fs::symlink_metadata(entry) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                // Cloud file placeholders are reparse points too. Reject
                // name surrogates (including junctions) without following them.
                let name: Vec<u16> = entry
                    .to_str()
                    .context(UNSAFE_PATH)?
                    .encode_utf16()
                    .chain([0])
                    .collect();
                let mut data = WIN32_FIND_DATAW::default();
                unsafe {
                    let h = FindFirstFileW(name.as_ptr(), &mut data);
                    ensure!(
                        h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                        UNSAFE_PATH
                    );
                    FindClose(h);
                }
                ensure!(
                    data.dwReserved0 & 0x2000_0000 == 0 && !m.file_type().is_symlink(),
                    UNSAFE_PATH
                );
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(abs)
}

pub fn input(path: &Path) -> Result<File> {
    let p = local_path(path)?;
    let f = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&p)
        .context("Cannot open this local file.")?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink(),
        UNSAFE_PATH
    );
    ensure!(meta.len() > 0, "This file is empty.");
    let max = match kind(&p) {
        "PDF" => PDF_MAX,
        "Picture" if ext(&p) != "svg" => 512 * MIB,
        "Text" | "Table" | "Web page" => 32 * MIB,
        "Markdown" => 8 * MIB,
        "Picture" => 32 * MIB,
        "Email" => 32 * MIB,
        "E-book" => 128 * MIB,
        "Unsupported" => bail!("Unsupported"),
        _ => 256 * MIB,
    };
    ensure!(meta.len() <= max, LARGE);
    Ok(f)
}
pub fn pdf_file(path: &Path) -> Result<File> {
    ensure!(ext(path) == "pdf", "Select a PDF");
    input(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_inputs_and_output_names() {
        for name in [
            r"\\server\share\test.pdf",
            r"//host/share/a.pdf",
            r"\\?\C:\tmp\a.pdf",
            r"X:report.pdf",
            r"C:\local.pdf:other.pdf",
            "aux.txt",
            "COM².pdf",
            "one.pdf.",
            "report\u{202e}.pdf",
            "Nul .txt",
            "conin$.png",
        ] {
            assert!(syntax(Path::new(name)).is_err(), "{name}");
        }
        for name in [
            "Holiday.pdf",
            "Tõnu 1.png",
            r".\files\..\2026.PDF",
            "자료 01.png",
        ] {
            syntax(Path::new(name)).unwrap();
        }
    }
    #[test]
    fn reject_large_inputs_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        File::create(&path).unwrap().set_len(32 * MIB + 1).unwrap();
        assert!(input(&path).is_err());
        fs::write(&path, b"hello").unwrap();
        assert!(input(&path).is_ok());
        assert!(pdf_file(&path).is_err());
    }
}
