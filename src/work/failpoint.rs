pub const PREPARE: &str = "apply-prepare";
pub const REMOVED: &str = "apply-removed";
pub const DIR_REMOVED: &str = "apply-dir-removed";
pub const REPLACING: &str = "apply-replacing";
pub const PLACED: &str = "apply-placed";
pub const APPLIED: &str = "apply-done";
pub const PLACE_FAILS: &str = "apply-place-fails";
pub const RESTORING: &str = "apply-restoring";

pub fn names() -> &'static [&'static str] {
    &[
        PREPARE,
        REMOVED,
        DIR_REMOVED,
        REPLACING,
        PLACED,
        APPLIED,
        RESTORING,
    ]
}
