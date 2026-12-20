use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::history::merge_bases;
use super::tree_of;
use crate::store::{Conflict, Id, Ref, Store, Writer, parallel_map};
use crate::text::decode::{Encoding, detect};
use crate::text::merge::merge_lines;
use crate::work::{TreeChange, diff_trees, list_files, list_paths, write_tree};
use crate::wpath::WPath;
use crate::{Error, Result};

#[derive(Clone, Copy)]
pub struct Labels<'a> {
    pub ours: &'a str,
    pub theirs: &'a str,
}

pub struct MergedFile {
    pub path: WPath,
    pub content: Option<Ref>,
    pub conflict: Option<Conflict>,
}

pub fn merge_trees(
    writer: &Writer,
    base: Id,
    ours: Id,
    theirs: Id,
    labels: Labels,
) -> Result<Vec<MergedFile>> {
    let our_changes: HashMap<WPath, TreeChange> = diff_trees(writer, base, ours)?
        .into_iter()
        .map(|change| (change.path.clone(), change))
        .collect();
    let their_changes = diff_trees(writer, base, theirs)?;
    let merged = parallel_map(&their_changes, |theirs| {
        let Some(ours) = our_changes.get(&theirs.path) else {
            return Ok(Some(MergedFile {
                path: theirs.path.clone(),
                content: theirs.after,
                conflict: None,
            }));
        };
        if ours.after == theirs.after {
            return Ok(None);
        }

        merge_file(writer, ours, theirs, labels).map(Some)
    });
    let merged: Vec<MergedFile> = merged
        .into_iter()
        .filter_map(Result::transpose)
        .collect::<Result<_>>()?;
    refuse_name_clashes(writer, ours, &merged)?;
    Ok(merged)
}

fn merge_file(
    writer: &Writer,
    ours: &TreeChange,
    theirs: &TreeChange,
    labels: Labels,
) -> Result<MergedFile> {
    let path = ours.path.clone();
    let conflict = Conflict {
        path: path.clone(),
        base: ours.before,
        ours: ours.after,
        theirs: theirs.after,
        is_resolved: false,
    };
    let (Some(our_content), Some(their_content)) = (ours.after, theirs.after) else {
        return Ok(MergedFile {
            path,
            content: ours.after.or(theirs.after),
            conflict: Some(conflict),
        });
    };
    let texts = [
        ours.before
            .map_or(Ok(Vec::new()), |base| writer.read_file_to_vec(&base))?,
        writer.read_file_to_vec(&our_content)?,
        writer.read_file_to_vec(&their_content)?,
    ];
    let merged = merge_texts(&texts, labels);
    let (content, is_clean) = match merged {
        Some((text, conflicts)) => (writer.put_file(&mut text.as_slice())?, conflicts == 0),
        None => (our_content, false),
    };
    Ok(MergedFile {
        path,
        content: Some(content),
        conflict: (!is_clean).then_some(conflict),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Ascii,
    Utf8,
    Cp949,
    Unknown,
}

fn script_of(text: &[u8]) -> Option<Script> {
    match detect(text) {
        Encoding::Utf8 | Encoding::Utf8Bom if text.is_ascii() => Some(Script::Ascii),
        Encoding::Utf8 | Encoding::Utf8Bom => Some(Script::Utf8),
        Encoding::Cp949 => Some(Script::Cp949),
        Encoding::Binary if !text.contains(&0) => Some(Script::Unknown),
        Encoding::Utf16Le | Encoding::Utf16Be | Encoding::Binary => None,
    }
}

fn merge_texts([base, ours, theirs]: &[Vec<u8>; 3], labels: Labels) -> Option<(Vec<u8>, usize)> {
    script_of(base)?;
    let sides = [script_of(ours)?, script_of(theirs)?];
    let is_any_unknown = sides.contains(&Script::Unknown);
    let is_mixed = sides[0] != sides[1] && !sides.contains(&Script::Ascii);
    if is_mixed && !is_any_unknown {
        return None;
    }

    let is_utf8 = sides.contains(&Script::Utf8) || sides == [Script::Ascii; 2];
    let label = |name, plain| {
        if is_utf8 || str::is_ascii(name) {
            name
        } else {
            plain
        }
    };
    let merged = merge_lines(
        base,
        ours,
        theirs,
        label(labels.ours, "ours"),
        label(labels.theirs, "theirs"),
    );
    let is_garbled = !is_any_unknown && script_of(&merged.content) == Some(Script::Unknown);
    (!is_garbled).then_some((merged.content, merged.conflicts))
}

#[derive(PartialEq, Eq)]
struct Named {
    path: WPath,
    is_dir: bool,
}

fn refuse_name_clashes(store: &Store, ours: Id, merged: &[MergedFile]) -> Result<()> {
    let is_any_placed = merged.iter().any(|file| file.content.is_some());
    if !is_any_placed {
        return Ok(());
    }

    let mut files: BTreeMap<WPath, bool> = list_files(store, ours)?
        .into_iter()
        .map(|(path, _)| (path, false))
        .collect();
    for file in merged {
        match file.content {
            Some(_) => {
                files.entry(file.path.clone()).or_insert(true);
            }
            None => {
                files.remove(&file.path);
            }
        }
    }

    if !files.values().any(|is_added| *is_added) {
        return Ok(());
    }

    let mut names: HashMap<Vec<u16>, Named> = HashMap::new();
    let mut clashes = BTreeSet::new();
    for path in files.keys() {
        let mut named = Some(Named {
            path: path.clone(),
            is_dir: false,
        });
        while let Some(this) = named.filter(|this| !this.path.is_root()) {
            let upper = this.path.parent().map(|path| Named { path, is_dir: true });
            match names.get(&this.path.fold()) {
                Some(known) if *known == this => break,
                Some(known) => {
                    clashes.insert(known.path.clone());
                    clashes.insert(this.path);
                }
                None => {
                    names.insert(this.path.fold(), this);
                }
            }

            named = upper;
        }
    }

    if clashes.is_empty() {
        return Ok(());
    }

    Err(Error::stopped(format!(
        "합치면 같은 이름의 파일과 폴더가 생기거나 대소문자만 다른 이름이 생겨서 병합을 시작하지 \
         않았습니다.{}\n한쪽 브랜치에서 이름을 바꿔 commit한 뒤 다시 실행하세요.",
        list_paths(&clashes)
    )))
}

pub fn base_tree(writer: &Writer, ours: Id, theirs: Id) -> Result<Id> {
    let bases = merge_bases(writer, ours, theirs)?;
    let Some((&first, others)) = bases.split_first() else {
        return Ok(Id::NONE);
    };
    let first_tree = tree_of(writer, first)?;
    let mut tree = first_tree;
    for &other in others {
        let older = base_tree(writer, first, other)?;
        let labels = Labels {
            ours: "base 1",
            theirs: "base 2",
        };
        let Ok(merged) = merge_trees(writer, older, tree, tree_of(writer, other)?, labels) else {
            return Ok(first_tree);
        };
        let changes: Vec<(WPath, Option<Ref>)> = merged
            .into_iter()
            .map(|file| (file.path, file.content))
            .collect();
        tree = write_tree(writer, tree, &changes)?;
    }

    Ok(tree)
}
