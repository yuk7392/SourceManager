use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use super::branch::say_where_shelved;
use super::selection::Selection;
use super::transaction::{Plan, Transaction};
use super::{Change, LARGE_FILE, Repo, branch_mut, theirs_tree, timestamp};
use crate::store::{Commit, Id, Ref};
use crate::work::{Entry, Listing, Opened, read_stable, write_tree};
use crate::wpath::{WPath, quote_for_shell};
use crate::{Error, ErrorKind, Result};

#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub message: String,
    pub paths: Vec<WPath>,
    pub include_large: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOutcome {
    pub id: Id,
    pub branch: String,
    pub parents: Vec<Id>,
    pub changes: Vec<Change>,
    pub links: Vec<WPath>,
}

impl Repo {
    pub fn commit(&self, options: &CommitOptions) -> Result<CommitOutcome> {
        if options.message.trim().is_empty() {
            return Err(Error::new(ErrorKind::Usage, "commit 설명이 비어 있습니다."));
        }

        let transaction = self.begin_and_survey()?;
        let mut state = transaction.state().clone();
        let merge = state.merge.take();
        if let Some(merge) = &merge {
            if !options.paths.is_empty() {
                return Err(Error::stopped(
                    "병합을 끝내는 commit에는 파일을 지정할 수 없습니다. \
                     `sm commit -m \"설명\"`으로 모두 저장하세요.",
                ));
            }

            let unresolved = merge.conflicts.iter().filter(|found| !found.is_resolved);
            let list = transaction
                .folder()
                .list(unresolved.map(|conflict| &conflict.path));
            if !list.is_empty() {
                return Err(Error::stopped(format!(
                    "해결하지 않은 충돌이 있어 멈췄습니다. 저장된 것은 없습니다.{list}\n\
                     파일을 고친 뒤 `sm resolve <파일>`을 실행하세요."
                )));
            }
        }

        let selection = if options.paths.is_empty() {
            Selection::everything()
        } else {
            Selection::new(&options.paths)
        };
        let theirs = theirs_tree(transaction.writer(), transaction.state())?;
        let mut survey = transaction.survey(&[theirs])?;
        if !options.include_large {
            let folder = transaction.folder();
            let typed: String = options
                .paths
                .iter()
                .map(|path| format!(" {}", folder.show(path)))
                .collect();
            refuse_large_files(
                &transaction,
                &survey.listing,
                |path| selection.contains(path),
                "저장된 것은 없습니다",
                &format!("sm commit -m \"설명\" --include-large{typed}"),
            )?;
        }

        for entry in &survey.listing.entries {
            selection.contains(&entry.path);
        }

        let unmatched = selection.unmatched();
        if !unmatched.is_empty() {
            return Err(Error::stopped(format!(
                "저장할 파일을 찾지 못해 멈췄습니다. 저장된 것은 없습니다.{}\n\
                 이름이 맞는지, 제외된 파일이 아닌지 확인하세요. \
                 설명에 빈칸이 있으면 -m \"첫 저장\"처럼 큰따옴표로 묶으세요.{}",
                transaction.folder().list(&unmatched),
                say_where_shelved(&transaction, &unmatched)?
            )));
        }

        transaction.store_changed(&mut survey, |path| {
            selection.contains(path) || selection.roots().any(|root| root.is_inside(path))
        })?;
        let is_saved = |entry: &&Entry| !entry.is_same_as_head() && selection.contains(&entry.path);
        let mut new_dirs = HashSet::new();
        for entry in survey.listing.entries.iter().filter(is_saved) {
            let mut dir = entry.path.parent().filter(|_| entry.file.is_some());
            while let Some(inside) = dir {
                dir = inside.parent();
                new_dirs.insert(inside);
            }
        }

        let saved: Vec<(WPath, Option<Ref>)> = survey
            .listing
            .entries
            .iter()
            .filter(|entry| is_saved(entry) || new_dirs.contains(&entry.path))
            .map(|entry| (entry.path.clone(), entry.content()))
            .collect();
        if saved.is_empty() && merge.is_none() {
            return Err(Error::stopped(
                "마지막 commit 뒤로 바뀐 것이 없어 저장하지 않았습니다.",
            ));
        }

        let changes = saved
            .iter()
            .map(|(path, content)| {
                let was_present = survey
                    .listing
                    .find(path)
                    .is_some_and(|entry| entry.head.is_some());
                Change::of_presence(path, was_present, content.is_some())
            })
            .collect();
        let writer = transaction.writer();
        let tree = write_tree(writer, transaction.head_tree()?, &saved)?;
        let head = transaction.head_commit()?;
        let parents: Vec<Id> = Some(head)
            .filter(|head| !head.is_none())
            .into_iter()
            .chain(merge.map(|merge| merge.commit))
            .collect();
        let id = writer.put(&Commit {
            tree,
            parents: parents.clone(),
            time: timestamp()?,
            message: options.message.clone(),
        })?;
        let branch = state.current.clone();
        branch_mut(&mut state, &branch)?.commit = id;
        transaction.commit(Plan {
            command: "commit".to_owned(),
            message: first_line(&options.message).to_owned(),
            state,
            steps: Vec::new(),
            listing: Some(survey.listing),
        })?;
        Ok(CommitOutcome {
            id,
            branch,
            parents,
            changes,
            links: survey.links,
        })
    }
}

fn first_line(message: &str) -> &str {
    message
        .trim_start()
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end()
}

pub fn refuse_large_files(
    transaction: &Transaction,
    listing: &Listing,
    is_wanted: impl Fn(&WPath) -> bool,
    what_happened: &str,
    retry: &str,
) -> Result<()> {
    let mut large: Vec<(&WPath, u64)> = Vec::new();
    for entry in listing.entries.iter().filter(|entry| entry.head.is_none()) {
        let size = entry.file.map_or(0, |file| file.stat.size);
        if size >= LARGE_FILE && is_wanted(&entry.path) && !is_recorded(transaction, entry)? {
            large.push((&entry.path, size));
        }
    }

    if large.is_empty() {
        return Ok(());
    }

    let list: String = large
        .iter()
        .map(|(path, size)| {
            let megabytes = with_commas(size / (1024 * 1024));
            let path = transaction.folder().show(path);
            format!("\n  {path}   {megabytes}MB")
        })
        .collect();
    let patterns: String = large
        .iter()
        .map(|(path, _)| format!(" {}", as_pattern(path)))
        .collect();
    Err(Error::stopped(format!(
        "100MB 이상인 새 파일이 있어 멈췄습니다. {what_happened}.{list}\n\
         제외하려면:        sm ignore{patterns}\n\
         그대로 저장하려면: {retry}\n\
         한 번 저장하면 취소해도 .sm 폴더의 용량은 줄지 않습니다."
    )))
}

fn is_recorded(transaction: &Transaction, entry: &Entry) -> Result<bool> {
    let is_new = AtomicBool::new(false);
    let seen = read_stable(transaction.folder(), &entry.path, &|reader| {
        transaction.writer().find_file(reader)?.ok_or_else(|| {
            is_new.store(true, Ordering::Relaxed);
            Error::stopped("처음 저장하는 내용입니다.")
        })
    });
    if is_new.load(Ordering::Relaxed) {
        return Ok(false);
    }

    Ok(matches!(seen?, Ok(Opened::File(_))))
}

fn with_commas(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }

        text.push(digit);
    }

    text
}

fn as_pattern(path: &WPath) -> String {
    let mut pattern = String::new();
    for letter in path.to_string().chars() {
        if matches!(letter, '*' | '?' | '[' | ']') {
            pattern.push('\\');
        }

        pattern.push(letter);
    }

    if pattern.starts_with(['#', '!']) || !pattern.contains('/') {
        pattern.insert(0, '/');
    }

    quote_for_shell(pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_file_hints_can_be_pasted() {
        let pattern = |path: &str| as_pattern(&WPath::from_bytes(path.into()).unwrap());
        assert_eq!(pattern("models/a.bin"), "models/a.bin");
        assert_eq!(pattern("a.bin"), "/a.bin");
        assert_eq!(pattern("$'a.bin"), "'/$''a.bin'");
        assert_eq!(pattern("#1 [x].bin"), "\"/#1 \\[x\\].bin\"");
        assert_eq!(with_commas(4766), "4,766");
        assert_eq!(with_commas(100), "100");
        assert_eq!(with_commas(1_234_567), "1,234,567");
    }
}
