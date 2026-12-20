use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

const MARK: &str = "in-use";

pub struct Temporary {
    dir: PathBuf,
    mark: PathBuf,
    in_use: Option<File>,
}

impl Temporary {
    pub fn new(name: &str) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        static SWEEP: Once = Once::new();
        let all = Path::new(env!("CARGO_TARGET_TMPDIR"));
        SWEEP.call_once(|| sweep(all));
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{name}-{}-{count}", std::process::id());
        let mark = all.join(format!("{name}.{MARK}"));
        let in_use = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&mark)
            .unwrap();
        let dir = all.join(name);
        remove(&dir);
        fs::create_dir(&dir).unwrap();
        Self {
            dir,
            mark,
            in_use: Some(in_use),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let is_removed = remove(&self.dir);
        self.in_use.take();
        if is_removed {
            let _ = fs::remove_file(&self.mark);
        }
    }
}

fn sweep(all: &Path) {
    for item in fs::read_dir(all).into_iter().flatten().flatten() {
        let mark = item.path();
        if mark.extension().is_none_or(|extension| extension != MARK) {
            continue;
        }

        let Ok(abandoned) = OpenOptions::new().write(true).share_mode(0).open(&mark) else {
            continue;
        };
        let is_removed = remove(&mark.with_extension(""));
        drop(abandoned);
        if is_removed {
            let _ = fs::remove_file(&mark);
        }
    }
}

fn remove(dir: &Path) -> bool {
    if !dir.exists() {
        return true;
    }

    clear_readonly(dir);
    fs::remove_dir_all(dir).is_ok()
}

fn clear_readonly(dir: &Path) {
    const READONLY: u32 = 1;
    const NORMAL: u32 = 0x80;
    for item in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(kind) = item.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }

        if kind.is_dir() {
            clear_readonly(&item.path());
        } else if item
            .metadata()
            .is_ok_and(|data| data.file_attributes() & READONLY != 0)
        {
            let _ = sourcemanager::win::set_attributes(&item.path(), NORMAL);
        }
    }
}
