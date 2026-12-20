use std::collections::HashSet;

use crate::store::{CheckReport, Commit, Id, Kind, Op, Ref, RefKind, State, Store, Writer};
use crate::text::ignore::{IgnoreSet, Verdict};
use crate::wpath::WPath;
use crate::{Error, Result, win};

pub fn is_unsettled(_error: &Error) -> bool {
    false
}

pub fn has_loss(check: &CheckReport) -> bool {
    check.damages.iter().any(|damage| damage.is_lost)
}

pub fn has_kind_and_size(store: &Store, id: &Id, kind: Kind, size: u64) -> Result<bool> {
    assert!(kind == Kind::Blob);
    let content = Ref {
        kind: RefKind::Blob,
        size,
        id: *id,
    };
    Ok(store.read_file_to_vec(&content).is_ok())
}

pub fn save_cache(writer: &Writer, bytes: &[u8]) {
    let temporary = writer.new_tmp_path();
    if std::fs::write(&temporary, bytes).is_ok() {
        let _ = win::rename_path(&temporary, &writer.cache_path(), true);
    }
}

pub fn try_save_cache(store: &Store, bytes: &[u8]) -> bool {
    match Writer::open(store.root()) {
        Ok(writer) => {
            save_cache(&writer, bytes);
            true
        }
        Err(_) => false,
    }
}

pub fn ids_with_prefix(store: &Store, kind: Kind, prefix: &str) -> Result<Vec<Id>> {
    assert!(kind == Kind::Commit);
    let mut found = HashSet::new();
    let mut waiting = Vec::new();
    let mut next = store.head().op;
    while !next.is_none() {
        let op: Op = store.read(&next)?;
        let state: State = store.read(&op.state_after)?;
        waiting.extend(state.branches.iter().map(|branch| branch.commit));
        next = op.previous;
    }

    while let Some(id) = waiting.pop() {
        if !id.is_none() && found.insert(id) {
            waiting.extend(store.read::<Commit>(&id)?.parents);
        }
    }

    Ok(found
        .into_iter()
        .filter(|id| id.to_string().starts_with(prefix))
        .collect())
}

pub fn is_ignored(rules: &IgnoreSet, path: &WPath, is_dir: bool) -> bool {
    let mut dir = path.parent();
    while let Some(inside) = dir.filter(|dir| !dir.is_root()) {
        if rules.check(inside.as_bytes(), true) == Verdict::Ignored {
            return true;
        }

        dir = inside.parent();
    }

    rules.check(path.as_bytes(), is_dir) == Verdict::Ignored
}

pub fn conflict_marker_lines(content: &[u8]) -> Vec<usize> {
    let lines: Vec<&[u8]> = content.split(|&byte| byte == b'\n').collect();
    let is_edge = |line: &[u8]| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> ");
    if !lines.iter().any(|line| is_edge(line)) {
        return Vec::new();
    }

    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_edge(line) || line.trim_ascii_end() == b"=======")
        .map(|(index, _)| index + 1)
        .collect()
}
