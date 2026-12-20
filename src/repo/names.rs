use super::{find_branch, head_commit};
use crate::store::{Commit, Id, Kind, State, Store};
use crate::{Error, ErrorKind, Result, wpath};

const SHORTEST_PREFIX: usize = 4;

pub fn is_same(left: &str, right: &str) -> bool {
    wpath::fold(left.as_bytes()) == wpath::fold(right.as_bytes())
}

pub fn check_branch_name(state: &State, name: &str) -> Result<()> {
    let refuse = |reason: &str| {
        Err(Error::new(
            ErrorKind::Usage,
            format!("브랜치 이름으로 쓸 수 없습니다: \"{name}\" ({reason})"),
        ))
    };
    if name.is_empty() {
        return refuse("비어 있습니다");
    }

    if name.starts_with('-') {
        return refuse("-로 시작합니다");
    }

    if name
        .chars()
        .any(|letter| letter.is_whitespace() || letter.is_control())
    {
        return refuse("빈칸이나 제어 문자가 있습니다");
    }

    if is_same(name, "HEAD") {
        return refuse("마지막 commit을 가리키는 이름입니다");
    }

    if split_steps(name).is_some() {
        return refuse("~와 숫자로 끝나면 앞선 commit을 가리키는 말이 됩니다");
    }

    if name.len() > u16::MAX as usize {
        return refuse("너무 깁니다");
    }

    match find_branch(state, name) {
        Some(branch) => Err(Error::stopped(format!(
            "이미 있는 브랜치입니다: {}",
            branch.name
        ))),
        None => Ok(()),
    }
}

fn split_steps(name: &str) -> Option<(&str, &str)> {
    let (base, steps) = name.rsplit_once('~')?;
    steps
        .bytes()
        .all(|digit| digit.is_ascii_digit())
        .then_some((base, steps))
}

pub fn find_commit(store: &Store, state: &State, name: &str) -> Result<Id> {
    let usage = |message: String| Error::new(ErrorKind::Usage, message);
    let mut base = name;
    let mut steps = 0usize;
    while let Some((shorter, digits)) = split_steps(base) {
        let count = if digits.is_empty() {
            1
        } else {
            digits
                .parse()
                .map_err(|_| usage(format!("너무 큰 수입니다: {name}")))?
        };
        steps = steps.saturating_add(count);
        base = shorter;
    }

    let mut commit = find_base(store, state, base)?;
    for _ in 0..steps {
        let parents = store.read::<Commit>(&commit)?.parents;
        commit = *parents
            .first()
            .ok_or_else(|| Error::stopped(format!("그만큼 앞선 commit이 없습니다: {name}")))?;
    }

    Ok(commit)
}

fn find_base(store: &Store, state: &State, name: &str) -> Result<Id> {
    let found = if is_same(name, "HEAD") {
        Some(head_commit(state)?)
    } else {
        find_branch(state, name).map(|branch| branch.commit)
    };
    if let Some(commit) = found {
        return if commit.is_none() {
            Err(Error::stopped(
                "아직 commit이 없습니다.\n첫 저장을 하려면: sm commit -m \"첫 저장\"",
            ))
        } else {
            Ok(commit)
        };
    }

    let is_number = !name.is_empty() && name.bytes().all(|digit| digit.is_ascii_hexdigit());
    if is_number && name.len() < SHORTEST_PREFIX {
        return Err(Error::stopped(format!(
            "commit 번호는 앞에서 {SHORTEST_PREFIX}자 이상 적어야 합니다: {name}"
        )));
    }

    let mut matches = if is_number && name.len() <= 64 {
        store.ids_with_prefix(Kind::Commit, &name.to_ascii_lowercase())?
    } else {
        Vec::new()
    };
    match matches.len() {
        0 => Err(Error::stopped(format!(
            "그런 브랜치나 commit이 없습니다: {name}\n\
             브랜치는 `sm branch`, commit 번호는 `sm log`로 확인하세요."
        ))),
        1 => Ok(matches.remove(0)),
        _ => {
            let list: String = matches.iter().map(|id| format!("\n  {id}")).collect();
            Err(Error::stopped(format!(
                "{name}(으)로 시작하는 commit이 여럿입니다. 더 길게 적으세요.{list}"
            )))
        }
    }
}
