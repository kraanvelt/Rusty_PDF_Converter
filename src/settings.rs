//! Prefer a portable copy. If the executable directory is read-only, keep
//! this installation's settings separate from other copies on the same PC.

use crate::Options;
use std::{
    env,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

const NAME: &str = "settings.json";

pub fn load() -> Option<Options> {
    Locations::current().load()
}

pub fn save(o: &Options) -> bool {
    Locations::current().save(o)
}

struct Locations {
    portable: PathBuf,
    local: Option<PathBuf>,
}

impl Locations {
    fn current() -> Self {
        Self::new(
            crate::app_dir(),
            env::var_os("LOCALAPPDATA").map(PathBuf::from),
        )
    }

    fn new(portable: PathBuf, local_app_data: Option<PathBuf>) -> Self {
        let local = local_app_data.filter(|p| p.is_absolute()).map(|dir| {
            // FNV-1a has a fixed definition across Rust releases. Use a short
            // directory ID instead of embedding a possibly long Windows path.
            let mut id = 0xcbf29ce484222325_u64;
            for byte in portable.to_string_lossy().to_lowercase().bytes() {
                id = (id ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
            dir.join(crate::APP_NAME).join(format!("{id:016x}"))
        });
        Self { portable, local }
    }

    fn load(&self) -> Option<Options> {
        // The folder may have become writable again, or vice versa.
        // max_by_key prefers the last entry (portable) on timestamp ties.
        let (_, mut opts) = self
            .local
            .iter()
            .chain(std::iter::once(&self.portable))
            .filter_map(|dir| read(dir))
            .max_by_key(|(modified, _)| *modified)?;
        if !opts.folder.is_empty()
            && !crate::guard::local_path(Path::new(&opts.folder)).is_ok_and(|p| p.is_dir())
        {
            opts.folder.clear();
        }
        Some(opts)
    }

    fn save(&self, opts: &Options) -> bool {
        if opts.validate().is_err() {
            return false;
        }
        let Ok(bytes) = serde_json::to_vec_pretty(opts) else {
            return false;
        };
        write_atomic(&self.portable, &bytes).is_ok()
            || self.local.as_ref().is_some_and(|dir| {
                fs::create_dir_all(dir).is_ok() && write_atomic(dir, &bytes).is_ok()
            })
    }
}

fn read(dir: &Path) -> Option<(SystemTime, Options)> {
    let path = crate::guard::local_path(&dir.join(NAME)).ok()?;
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > 128 * 1024 {
        return None;
    }
    let modified = file.metadata().ok()?.modified().ok()?;
    let opts: Options = serde_json::from_reader(BufReader::new(file)).ok()?;
    opts.validate().ok()?;
    Some((modified, opts))
}

fn write_atomic(dir: &Path, bytes: &[u8]) -> io::Result<()> {
    // Keep the temporary file on the destination volume so that persist
    // replaces the old JSON only after the complete write has succeeded.
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(NAME))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn portable_round_trip_preserves_language_and_existing_folder() {
        let root = tempfile::tempdir().unwrap();
        let app = Locations::new(root.path().to_owned(), Some(root.path().join("profile")));
        assert!(app.load().is_none());
        let mut opts = Options {
            language: "zh-TW".into(),
            folder: root.path().to_string_lossy().into_owned(),
            ..Options::default()
        };
        assert!(app.save(&opts));
        let loaded = app.load().unwrap();
        assert_eq!(loaded.language, opts.language);
        assert_eq!(loaded.folder, opts.folder);
        opts.quality = "small".into();
        assert!(app.save(&opts));
        opts.quality = "bad".into();
        assert!(!app.save(&opts));
        assert_eq!(app.load().unwrap().quality, "small");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn blocked_portable_target_uses_per_folder_fallback() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("portable");
        let profile = root.path().join("profile");
        // A directory blocks the final rename even with elevated permissions.
        fs::create_dir_all(dir.join(NAME)).unwrap();
        let app = Locations::new(dir.clone(), Some(profile.clone()));
        let opts = Options {
            folder: root.path().join("gone").to_string_lossy().into_owned(),
            language: "uk".into(),
            ..Options::default()
        };
        assert!(app.save(&opts));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let loaded = Locations::new(dir.clone(), Some(profile.clone()))
            .load()
            .unwrap();
        assert_eq!(loaded.language, "uk");
        assert!(loaded.folder.is_empty());
        assert!(
            Locations::new(root.path().join("other"), Some(profile))
                .load()
                .is_none()
        );
        assert!(!Locations::new(dir, None).save(&opts));
    }

    #[test]
    fn newest_valid_copy_wins_and_portable_breaks_ties() {
        let root = tempfile::tempdir().unwrap();
        let app = Locations::new(root.path().to_owned(), Some(root.path().join("profile")));
        let local = app.local.as_ref().unwrap();
        fs::create_dir_all(local).unwrap();
        let put = |dir: &Path, data: &[u8], age: u64| {
            let mut file = File::create(dir.join(NAME)).unwrap();
            file.write_all(data).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + age))
                .unwrap();
        };
        put(&app.portable, br#"{"language":"en"}"#, 0);
        put(local, br#"{"language":"pl"}"#, 10);
        assert_eq!(app.load().unwrap().language, "pl");
        put(&app.portable, br#"{"language":"vi"}"#, 10);
        assert_eq!(app.load().unwrap().language, "vi");
        put(&app.portable, br#"{"language":"en"}"#, 20);
        assert_eq!(app.load().unwrap().language, "en");
        put(&app.portable, br#"{"quality":"bad"}"#, 30);
        assert_eq!(app.load().unwrap().language, "pl");
        put(local, b"{", 40);
        assert!(app.load().is_none());
    }
}
