use std::fs::File;

#[derive(Debug, Clone, Copy)]
pub enum Deed {
    Write,
    Flush,
    Rename,
    Delete,
}

#[cfg(not(feature = "failpoints"))]
#[inline(always)]
pub fn note(_deed: Deed, _file: &File) {}

#[cfg(feature = "failpoints")]
pub fn note(deed: Deed, file: &File) {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    static LOG: OnceLock<Option<Mutex<File>>> = OnceLock::new();

    let log = LOG.get_or_init(|| {
        let path = std::env::var_os("SM_TRACE")?;
        let log = OpenOptions::new().append(true).create(true).open(path);
        Some(Mutex::new(log.unwrap()))
    });
    if let Some(log) = log {
        let (id, path) = super::identity_and_path(file).unwrap();
        let line = format!("{deed:?} {id:x} {}\n", path.display());
        log.lock().unwrap().write_all(line.as_bytes()).unwrap();
    }
}
