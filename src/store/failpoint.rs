use std::io;

macro_rules! named_points {
    ($list:ident: $($constant:ident = $name:literal,)*) => {
        $(pub const $constant: &str = $name;)*
        #[cfg(feature = "failpoints")]
        const $list: &[&str] = &[$($name),*];
    };
}

named_points! { DEATHS:
    DATA_PARTIAL = "data-partial",
    DATA_BEFORE_FLUSH = "data-before-flush",
    DATA_AFTER_FLUSH = "data-after-flush",
    JOURNAL_TEMPORARY = "journal-temporary",
    JOURNAL_PLACED = "journal-placed",
    HEAD_FIRST_HALF = "head-first-half",
    HEAD_FIRST = "head-first",
    HEAD_SECOND = "head-second",
    JOURNAL_BEFORE_DELETE = "journal-before-delete",
    JOURNAL_AFTER_DELETE = "journal-after-delete",
    INDEX_PARTIAL = "index-partial",
}

named_points! { ERRORS:
    DATA_WRITE = "data-write",
    DATA_CONFIRM = "data-confirm",
    DATA_DIR_CONFIRM = "data-dir-confirm",
    JOURNAL_WRITE = "journal-write",
    JOURNAL_PLACE = "journal-place",
    JOURNAL_CONFIRM = "journal-confirm",
    JOURNAL_DELETE = "journal-delete",
    HEAD_SETTLE = "head-settle",
    HEAD_OPEN = "head-open",
    HEAD_CONFIRM = "head-confirm",
    HEAD_REVERT = "head-revert",
    HEAD_THREAD = "head-thread",
}

pub const EXIT_CODE: u32 = 86;

#[cfg(feature = "failpoints")]
pub fn names() -> &'static [&'static str] {
    DEATHS
}

#[cfg(feature = "failpoints")]
pub fn error_names() -> &'static [&'static str] {
    ERRORS
}

pub fn hit(name: &str) {
    if is_due(name) {
        die();
    }
}

pub fn die() -> ! {
    crate::win::terminate_self(EXIT_CODE)
}

#[cfg(not(feature = "failpoints"))]
#[inline(always)]
pub fn is_due(_name: &str) -> bool {
    false
}

#[cfg(feature = "failpoints")]
pub fn is_due(name: &str) -> bool {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TARGET: OnceLock<Option<(String, usize)>> = OnceLock::new();
    static REACHED: AtomicUsize = AtomicUsize::new(0);

    let target = TARGET.get_or_init(|| {
        let setting = std::env::var("SM_FAILPOINT").ok()?;
        match setting.rsplit_once(':') {
            Some((name, count)) => Some((name.to_owned(), count.parse().ok()?)),
            None => Some((setting, 1)),
        }
    });
    match target {
        Some((wanted, count)) if wanted == name => {
            REACHED.fetch_add(1, Ordering::SeqCst) + 1 == *count
        }
        _ => false,
    }
}

#[cfg(not(feature = "failpoints"))]
#[inline(always)]
pub fn error_at(_name: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(feature = "failpoints")]
pub fn error_at(name: &str) -> io::Result<()> {
    use std::sync::OnceLock;

    static FAILING: OnceLock<Vec<String>> = OnceLock::new();

    let failing = FAILING.get_or_init(|| {
        let setting = std::env::var("SM_IO_ERROR").unwrap_or_default();
        setting.split(',').map(str::to_owned).collect()
    });
    if failing.iter().any(|failing| failing == name) {
        Err(io::Error::from_raw_os_error(
            crate::win::ERROR_DEVICE_NOT_CONNECTED,
        ))
    } else {
        Ok(())
    }
}
