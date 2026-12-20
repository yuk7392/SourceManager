pub const PREPARE: &str = "apply-prepare";
pub const REMOVED: &str = "apply-removed";
pub const DIR_REMOVED: &str = "apply-dir-removed";
pub const DIR_RENAMED: &str = "apply-dir-renamed";
pub const DIR_CREATED: &str = "apply-dir-created";
pub const REPLACING: &str = "apply-replacing";
pub const PLACED: &str = "apply-placed";
pub const APPLIED: &str = "apply-done";

pub const RESTORING: &str = "apply-restoring";

#[cfg(not(feature = "failpoints"))]
#[inline(always)]
pub fn place_fails() -> bool {
    false
}

#[cfg(feature = "failpoints")]
pub fn place_fails() -> bool {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static REACHED: AtomicUsize = AtomicUsize::new(0);

    let wanted = std::env::var("SM_PLACE_FAILS").ok();
    wanted.is_some_and(|counts| {
        let reached = REACHED.fetch_add(1, Ordering::SeqCst) + 1;
        counts.split(',').any(|count| count.parse() == Ok(reached))
    })
}

#[cfg(feature = "failpoints")]
pub fn names() -> &'static [&'static str] {
    &[
        PREPARE,
        REMOVED,
        DIR_REMOVED,
        DIR_RENAMED,
        DIR_CREATED,
        REPLACING,
        PLACED,
        APPLIED,
        RESTORING,
    ]
}
