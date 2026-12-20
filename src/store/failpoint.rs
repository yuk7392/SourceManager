pub const DATA_PARTIAL: &str = "data-partial";
pub const DATA_BEFORE_FLUSH: &str = "data-before-flush";
pub const DATA_AFTER_FLUSH: &str = "data-after-flush";
pub const JOURNAL_TEMPORARY: &str = "journal-temporary";
pub const JOURNAL_PLACED: &str = "journal-placed";
pub const HEAD_FIRST_HALF: &str = "head-first-half";
pub const HEAD_FIRST: &str = "head-first";
pub const HEAD_SECOND: &str = "head-second";
pub const JOURNAL_BEFORE_DELETE: &str = "journal-before-delete";
pub const JOURNAL_AFTER_DELETE: &str = "journal-after-delete";
pub const INDEX_PARTIAL: &str = "index-partial";

pub const EXIT_CODE: u32 = 86;

pub fn names() -> &'static [&'static str] {
    &[
        DATA_PARTIAL,
        DATA_BEFORE_FLUSH,
        DATA_AFTER_FLUSH,
        JOURNAL_TEMPORARY,
        JOURNAL_PLACED,
        HEAD_FIRST_HALF,
        HEAD_FIRST,
        HEAD_SECOND,
        JOURNAL_BEFORE_DELETE,
        JOURNAL_AFTER_DELETE,
        INDEX_PARTIAL,
    ]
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
