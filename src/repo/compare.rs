use std::borrow::Cow;

use super::names::find_commit;
use super::selection::Selection;
use super::transaction::save_news;
use super::{
    Change, ChangeKind, LogEntry, MEGABYTE, Repo, head_commit, history, theirs_tree, tree_of,
};
use crate::store::{Commit, Id, Ref, Store, compute_ref, parallel_map};
use crate::text::decode::{Encoding, decode, detect};
use crate::text::diff::{self, LineKind};
use crate::work::{Folder, Survey, Unreadable, diff_trees, find_matching};
use crate::wpath::WPath;
use crate::{Error, Result};

pub const LARGEST_TEXT: u64 = 16 * MEGABYTE;

const FILES_AT_ONCE: usize = 64;

#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    pub from: Option<String>,
    pub to: Option<String>,
    pub paths: Vec<WPath>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Side {
    pub size: u64,
    pub encoding: Option<Encoding>,
    pub is_ascii: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparedFile {
    pub path: WPath,
    pub kind: ChangeKind,
    pub before: Option<Side>,
    pub after: Option<Side>,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Text(Vec<DiffHunk>),
    Binary,
    TooLarge,
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_number: Option<usize>,
    pub new_number: Option<usize>,
    pub text: String,
    pub has_newline: bool,
    pub has_crlf: bool,
}

pub type ShowFile<'a> = &'a mut dyn FnMut(ComparedFile) -> Result<bool>;

enum Source {
    Nothing,
    Stored(Ref),
    Folder(u64),
}

struct Pair {
    path: WPath,
    before: Source,
    after: Source,
}

impl Repo {
    pub fn diff(&self, options: &DiffOptions, show: ShowFile) -> Result<()> {
        let reading = self.read()?;
        let store = &reading.store;
        let selection = if options.paths.is_empty() {
            Selection::everything()
        } else {
            Selection::new(&options.paths)
        };
        let find = |name: &str| tree_of(store, find_commit(store, &reading.state, name)?);
        let from = match &options.from {
            Some(name) => find(name)?,
            None => tree_of(store, head_commit(&reading.state)?)?,
        };
        let folder = self.folder()?;
        if let Some(name) = &options.to {
            let to = find(name)?;
            let pairs = stored_pairs(store, from, to, &selection)?;
            refuse_unknown_paths(&folder, &selection, |path| {
                let sides = [from, to].map(|tree| find_matching(store, tree, path));
                let [before, after] = sides;
                Ok(!before?.is_empty() || !after?.is_empty())
            })?;
            return show_pairs(&folder, store, pairs, show);
        }

        let theirs = theirs_tree(store, &reading.state)?;
        let mut tracked = vec![theirs];
        if options.from.is_some() {
            tracked.push(tree_of(store, head_commit(&reading.state)?)?);
        }

        let mut survey = Survey::take(&folder, store, from, &tracked)?;
        survey.compare_with_head(&folder)?;
        if options.from.is_none() {
            save_news(&folder, store, &survey);
        }

        for entry in &survey.listing.entries {
            selection.contains(&entry.path);
        }

        refuse_unknown_paths(&folder, &selection, |_| Ok(false))?;
        let pairs = survey
            .listing
            .entries
            .iter()
            .filter(|entry| !entry.is_same_as_head() && !entry.needs_comparison())
            .filter(|entry| selection.contains(&entry.path))
            .map(|entry| Pair {
                path: entry.path.clone(),
                before: entry.head.map_or(Source::Nothing, Source::Stored),
                after: entry
                    .file
                    .map_or(Source::Nothing, |file| Source::Folder(file.stat.size)),
            })
            .collect();
        let unreadable: Vec<Unreadable> = survey
            .unreadable
            .iter()
            .filter(|unreadable| selection.contains(&unreadable.path))
            .cloned()
            .collect();
        show_pairs(&folder, store, pairs, show)?;
        for Unreadable { path, reason } in unreadable {
            let is_continued = show(ComparedFile {
                path,
                kind: ChangeKind::Modified,
                before: None,
                after: None,
                body: Body::Unreadable(reason),
            })?;
            if !is_continued {
                break;
            }
        }

        Ok(())
    }

    pub fn find(&self, name: Option<&str>) -> Result<LogEntry> {
        let reading = self.read()?;
        let name = name.unwrap_or("HEAD");
        let id = find_commit(&reading.store, &reading.state, name)?;
        Ok(LogEntry {
            id,
            commit: reading.store.read(&id)?,
            branches: history::branch_names(&reading.state)
                .remove(&id)
                .unwrap_or_default(),
            is_head: id == head_commit(&reading.state)?,
        })
    }

    pub fn show(&self, commit: &Commit, show: ShowFile) -> Result<()> {
        let store = self.read()?.store;
        let parent = commit.parents.first().copied().unwrap_or(Id::NONE);
        let before = tree_of(&store, parent)?;
        let pairs = stored_pairs(&store, before, commit.tree, &Selection::everything())?;
        show_pairs(&self.folder()?, &store, pairs, show)
    }
}

fn refuse_unknown_paths(
    folder: &Folder,
    selection: &Selection,
    is_known: impl Fn(&WPath) -> Result<bool>,
) -> Result<()> {
    let mut unknown = Vec::new();
    for path in selection.unmatched() {
        if !is_known(&path)? {
            unknown.push(path);
        }
    }

    if unknown.is_empty() {
        return Ok(());
    }

    Err(Error::stopped(format!(
        "비교할 파일을 찾지 못했습니다.{}\n이름이 맞는지, 제외된 파일이 아닌지 확인하세요.",
        folder.list(&unknown)
    )))
}

fn stored_pairs(store: &Store, from: Id, to: Id, selection: &Selection) -> Result<Vec<Pair>> {
    let stored = |side: Option<Ref>| side.map_or(Source::Nothing, Source::Stored);
    Ok(diff_trees(store, from, to)?
        .into_iter()
        .filter(|change| selection.contains(&change.path))
        .map(|change| Pair {
            before: stored(change.before),
            after: stored(change.after),
            path: change.path,
        })
        .collect())
}

fn show_pairs(folder: &Folder, store: &Store, pairs: Vec<Pair>, show: ShowFile) -> Result<()> {
    for some in pairs.chunks(FILES_AT_ONCE) {
        for compared in parallel_map(some, |pair| compare(folder, store, pair)) {
            if let Some(file) = compared?
                && !show(file)?
            {
                return Ok(());
            }
        }
    }

    Ok(())
}

impl Source {
    fn size(&self) -> Option<u64> {
        match self {
            Source::Nothing => None,
            Source::Stored(content) => Some(content.size),
            Source::Folder(size) => Some(*size),
        }
    }

    fn read(&self, folder: &Folder, store: &Store, path: &WPath) -> Result<Option<Vec<u8>>> {
        match self {
            Source::Nothing => Ok(None),
            Source::Stored(content) => store.read_file_to_vec(content).map(Some),
            Source::Folder(_) => {
                let bytes = std::fs::read(folder.path(path))?;
                Ok(Some(bytes))
            }
        }
    }
}

fn compare(folder: &Folder, store: &Store, pair: &Pair) -> Result<Option<ComparedFile>> {
    let path = &pair.path;
    let sizes = [pair.before.size(), pair.after.size()];
    let kind = Change::of_presence(path, sizes[0].is_some(), sizes[1].is_some()).kind;
    let file = |[before, after]: [Option<Side>; 2], body| ComparedFile {
        path: path.clone(),
        kind,
        before,
        after,
        body,
    };
    if sizes.iter().flatten().any(|size| *size > LARGEST_TEXT) {
        let sides = sizes.map(|size| {
            size.map(|size| Side {
                size,
                encoding: None,
                is_ascii: false,
            })
        });
        return Ok(Some(file(sides, Body::TooLarge)));
    }

    let before = pair.before.read(folder, store, path)?;
    let after = match pair.after.read(folder, store, path) {
        Ok(after) => after,
        Err(error) if matches!(pair.after, Source::Folder(_)) => {
            return Ok(Some(file([None, None], Body::Unreadable(error.message))));
        }
        Err(error) => return Err(error),
    };
    if let (Source::Stored(before), Some(after)) = (&pair.before, &after)
        && compute_ref(&mut after.as_slice())? == *before
    {
        return Ok(None);
    }

    let contents = [before, after];
    let encodings = [0, 1].map(|side: usize| contents[side].as_deref().map(detect));
    let sides = [0, 1].map(|side: usize| {
        contents[side].as_ref().map(|content| Side {
            size: content.len() as u64,
            encoding: encodings[side],
            is_ascii: content.is_ascii(),
        })
    });
    if encodings.contains(&Some(Encoding::Binary)) {
        return Ok(Some(file(sides, Body::Binary)));
    }

    let hunks = diff_texts(&contents, encodings);
    Ok(Some(file(sides, Body::Text(hunks))))
}

fn diff_texts(contents: &[Option<Vec<u8>>; 2], encodings: [Option<Encoding>; 2]) -> Vec<DiffHunk> {
    let is_wide = |encoding| matches!(encoding, Some(Encoding::Utf16Le | Encoding::Utf16Be));
    let is_mixed = matches!(encodings, [Some(before), Some(after)] if before != after);
    let is_decoded_first = is_mixed || encodings.into_iter().any(is_wide);
    let texts: [Cow<[u8]>; 2] = [0, 1].map(|side: usize| {
        let content = contents[side].as_deref().unwrap_or_default();
        match encodings[side] {
            Some(encoding) if is_decoded_first => {
                Cow::Owned(decode(content, encoding).into_bytes())
            }
            _ => Cow::Borrowed(content),
        }
    });
    let line_encoding = match encodings {
        _ if is_decoded_first => Encoding::Utf8,
        [before, after] => before.or(after).unwrap_or(Encoding::Utf8),
    };
    diff::diff_lines(&texts[0], &texts[1])
        .iter()
        .map(|hunk| DiffHunk {
            old_start: hunk.old_start,
            old_count: hunk.old_count,
            new_start: hunk.new_start,
            new_count: hunk.new_count,
            lines: hunk
                .lines
                .iter()
                .map(|line| DiffLine {
                    kind: line.kind,
                    old_number: line.old_number,
                    new_number: line.new_number,
                    text: decode(line.text(), line_encoding),
                    has_newline: line.has_newline(),
                    has_crlf: line.has_crlf(),
                })
                .collect(),
        })
        .collect()
}
