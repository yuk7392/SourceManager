use std::fmt;
use std::ops::RangeInclusive;

use super::message;
use crate::codec::chunker::MAX_CHUNK;
use crate::codec::sha256::sha256;
use crate::wpath::{self, WPath};
use crate::{Error, Result, win};

const CHUNK_LIMIT: u32 = MAX_CHUNK as u32;
pub const KEPT_ATTRIBUTES: u32 =
    win::ATTRIBUTE_READONLY | win::ATTRIBUTE_HIDDEN | win::ATTRIBUTE_SYSTEM;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub [u8; 32]);

impl Id {
    pub fn range_of_prefix(hex_prefix: &str) -> Option<RangeInclusive<Self>> {
        let (mut low, mut high) = ([0; 32], [0xFF; 32]);
        for (index, digit) in hex_prefix.chars().enumerate() {
            let value = digit.to_digit(16)? as u8;
            let byte = index / 2;
            let (shift, rest) = if index % 2 == 0 { (4, 0x0F) } else { (0, 0xF0) };
            *low.get_mut(byte)? |= value << shift;
            high[byte] = high[byte] & rest | value << shift;
        }

        Some(Self(low)..=Self(high))
    }

    pub const NONE: Id = Id([0; 32]);

    pub fn of(kind: Kind, payload: &[u8]) -> Self {
        Self(sha256(&[&[kind as u8], payload]))
    }

    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    pub fn short(&self) -> String {
        self.to_string()[..8].to_owned()
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    Blob = 1,
    Chunks = 2,
    Tree = 3,
    Commit = 4,
    State = 5,
    Op = 6,
}

impl Kind {
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Blob),
            2 => Some(Self::Chunks),
            3 => Some(Self::Tree),
            4 => Some(Self::Commit),
            5 => Some(Self::State),
            6 => Some(Self::Op),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RefKind {
    Blob = 1,
    Chunks = 2,
    Tree = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ref {
    pub kind: RefKind,
    pub size: u64,
    pub id: Id,
}

impl RefKind {
    fn of_object(self) -> Kind {
        match self {
            Self::Blob => Kind::Blob,
            Self::Chunks => Kind::Chunks,
            Self::Tree => Kind::Tree,
        }
    }
}

impl Ref {
    fn target(&self) -> (Id, Kind) {
        (self.id, self.kind.of_object())
    }

    pub fn tree(id: Id) -> Self {
        Self {
            kind: RefKind::Tree,
            size: 0,
            id,
        }
    }

    pub fn is_tree(&self) -> bool {
        self.kind == RefKind::Tree
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    pub unix_ms: i64,
    pub offset_minutes: i16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkList {
    pub size: u64,
    pub chunks: Vec<(Id, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub target: Ref,
    pub name: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    pub entries: Vec<TreeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub tree: Id,
    pub parents: Vec<Id>,
    pub time: Timestamp,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub commit: Id,
    pub shelf: Id,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: WPath,
    pub base: Option<Ref>,
    pub ours: Option<Ref>,
    pub theirs: Option<Ref>,
    pub is_resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub branch: String,
    pub commit: Id,
    pub conflicts: Vec<Conflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub current: String,
    pub branches: Vec<Branch>,
    pub merge: Option<Merge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpKind {
    Normal = 0,
    Undo = 1,
    Redo = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileValue {
    pub content: Ref,
    pub attributes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: WPath,
    pub before: Option<FileValue>,
    pub after: Option<FileValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub previous: Id,
    pub kind: OpKind,
    pub time: Timestamp,
    pub command: String,
    pub message: String,
    pub state_before: Id,
    pub state_after: Id,
    pub target: Id,
    pub below: Id,
    pub redo_below: Id,
    pub changes: Vec<FileChange>,
}

impl FileChange {
    pub fn of_folder_name(path: WPath) -> Self {
        Self {
            path,
            before: None,
            after: None,
        }
    }

    pub fn is_folder_name(&self) -> bool {
        self.before.is_none() && self.after.is_none()
    }

    pub fn place_in_op(&self) -> (&WPath, bool) {
        (&self.path, !self.is_folder_name())
    }
}

impl Op {
    pub fn file_changes(&self) -> impl Iterator<Item = &FileChange> + Clone {
        self.changes
            .iter()
            .filter(|change| !change.is_folder_name())
    }

    pub fn folder_names(&self) -> impl Iterator<Item = &WPath> {
        let names = self.changes.iter().filter(|change| change.is_folder_name());
        names.map(|change| &change.path)
    }
}

pub trait Object: Sized {
    const KIND: Kind;
    const NAME: &'static str;

    fn write(&self, encoder: &mut Encoder) -> Result<()>;
    fn parse(reader: &mut Reader) -> Option<Self>;
    fn references(&self) -> Vec<(Id, Kind)>;

    fn encode(&self) -> Result<Vec<u8>> {
        let mut encoder = Encoder::default();
        self.write(&mut encoder)?;
        let is_readable = Self::decode(&encoder.bytes).is_ok();
        is_readable
            .then_some(encoder.bytes)
            .ok_or_else(|| message::internal(&format!("꼴이 어긋난 {}", Self::NAME)))
    }

    fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = Reader { rest: payload };
        Self::parse(&mut reader)
            .filter(|_| reader.rest.is_empty())
            .ok_or_else(message::damaged_record)
    }
}

pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.bytes(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_le_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn id(&mut self) -> Option<Id> {
        self.array().map(Id)
    }

    fn time(&mut self) -> Option<Timestamp> {
        Some(Timestamp {
            unix_ms: self.array().map(i64::from_le_bytes)?,
            offset_minutes: self.array().map(i16::from_le_bytes)?,
        })
    }

    fn short_bytes(&mut self) -> Option<&'a [u8]> {
        let length = self.u16()?;
        self.bytes(length as usize)
    }

    fn short_text(&mut self) -> Option<String> {
        String::from_utf8(self.short_bytes()?.to_vec()).ok()
    }

    fn long_text(&mut self) -> Option<String> {
        let length = self.u32()?;
        String::from_utf8(self.bytes(length as usize)?.to_vec()).ok()
    }

    fn path(&mut self) -> Option<WPath> {
        WPath::from_bytes(self.short_bytes()?.to_vec()).filter(|path| !path.is_root())
    }

    fn reference(&mut self) -> Option<Ref> {
        let kind = match self.u8()? {
            1 => RefKind::Blob,
            2 => RefKind::Chunks,
            3 => RefKind::Tree,
            _ => return None,
        };
        let size = self.u64()?;
        let id = self.id()?;
        let is_consistent = kind != RefKind::Tree || size == 0;
        is_consistent.then_some(Ref { kind, size, id })
    }

    fn optional<T>(&mut self, parse: impl FnOnce(&mut Self) -> Option<T>) -> Option<Option<T>> {
        if self.flag()? {
            parse(self).map(Some)
        } else {
            Some(None)
        }
    }

    fn list<T>(
        &mut self,
        smallest_item: usize,
        mut parse: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<Vec<T>> {
        let count = self.u32()? as usize;
        if count > self.rest.len() / smallest_item {
            return None;
        }

        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(parse(self)?);
        }

        Some(items)
    }
}

#[derive(Default)]
pub struct Encoder {
    bytes: Vec<u8>,
}

impl Encoder {
    fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(bytes);
        self
    }

    fn u8(&mut self, value: u8) -> &mut Self {
        self.raw(&[value])
    }

    fn id(&mut self, id: &Id) -> &mut Self {
        self.raw(&id.0)
    }

    fn time(&mut self, time: &Timestamp) -> &mut Self {
        self.raw(&time.unix_ms.to_le_bytes())
            .raw(&time.offset_minutes.to_le_bytes())
    }

    fn count(&mut self, count: usize) -> Result<&mut Self> {
        let count = u32::try_from(count).map_err(|_| message::too_many_files())?;
        Ok(self.raw(&count.to_le_bytes()))
    }

    fn short(&mut self, bytes: &[u8]) -> Result<&mut Self> {
        let length = u16::try_from(bytes.len()).map_err(|_| message::name_too_long(bytes))?;
        Ok(self.raw(&length.to_le_bytes()).raw(bytes))
    }

    fn long(&mut self, text: &str) -> Result<&mut Self> {
        Ok(self.count(text.len())?.raw(text.as_bytes()))
    }

    fn reference(&mut self, reference: &Ref) -> &mut Self {
        self.u8(reference.kind as u8)
            .raw(&reference.size.to_le_bytes())
            .id(&reference.id)
    }

    fn optional_reference(&mut self, reference: Option<&Ref>) -> &mut Self {
        self.u8(reference.is_some() as u8);
        if let Some(reference) = reference {
            self.reference(reference);
        }

        self
    }

    fn file_value(&mut self, value: Option<&FileValue>) -> &mut Self {
        self.optional_reference(value.map(|value| &value.content));
        if let Some(value) = value {
            self.raw(&value.attributes.to_le_bytes());
        }

        self
    }
}

fn unless_none(id: Id, kind: Kind) -> Option<(Id, Kind)> {
    (!id.is_none()).then_some((id, kind))
}

fn is_ascending<'a>(names: impl Iterator<Item = &'a [u8]>) -> bool {
    names.is_sorted_by(|left, right| left < right)
}

impl Object for ChunkList {
    const KIND: Kind = Kind::Chunks;
    const NAME: &'static str = "조각 목록";

    fn write(&self, encoder: &mut Encoder) -> Result<()> {
        encoder
            .raw(&self.size.to_le_bytes())
            .count(self.chunks.len())?;
        for (id, length) in &self.chunks {
            encoder.id(id).raw(&length.to_le_bytes());
        }

        Ok(())
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        let size = reader.u64()?;
        let chunks = reader.list(36, |reader| Some((reader.id()?, reader.u32()?)))?;
        let total: u64 = chunks.iter().map(|&(_, length)| length as u64).sum();
        let has_valid_lengths = chunks
            .iter()
            .all(|&(_, length)| (1..=CHUNK_LIMIT).contains(&length));
        let is_valid = total == size && has_valid_lengths && chunks.len() >= 2;
        is_valid.then_some(Self { size, chunks })
    }

    fn references(&self) -> Vec<(Id, Kind)> {
        let blobs = self.chunks.iter();
        blobs.map(|&(id, _)| (id, Kind::Blob)).collect()
    }
}

impl Object for Tree {
    const KIND: Kind = Kind::Tree;
    const NAME: &'static str = "폴더 목록";

    fn write(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.count(self.entries.len())?;
        for entry in &self.entries {
            if !wpath::is_valid_name(&entry.name) {
                return Err(Error::stopped(format!(
                    "저장할 수 없는 이름입니다: {}",
                    wpath::to_display(&entry.name)
                )));
            }

            encoder.reference(&entry.target).short(&entry.name)?;
        }

        Ok(())
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        let entries = reader.list(43, |reader| {
            Some(TreeEntry {
                target: reader.reference()?,
                name: reader.short_bytes()?.to_vec(),
            })
        })?;
        let is_valid = is_ascending(entries.iter().map(|entry| entry.name.as_slice()))
            && entries
                .iter()
                .all(|entry| wpath::is_valid_name(&entry.name));
        is_valid.then_some(Self { entries })
    }

    fn references(&self) -> Vec<(Id, Kind)> {
        let entries = self.entries.iter();
        entries.map(|entry| entry.target.target()).collect()
    }
}

impl Object for Commit {
    const KIND: Kind = Kind::Commit;
    const NAME: &'static str = "commit";

    fn write(&self, encoder: &mut Encoder) -> Result<()> {
        let parent_count = u8::try_from(self.parents.len())
            .map_err(|_| message::internal("부모가 너무 많은 commit"))?;
        encoder.id(&self.tree).u8(parent_count);
        for parent in &self.parents {
            encoder.id(parent);
        }

        encoder.time(&self.time).long(&self.message)?;
        Ok(())
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        let tree = reader.id()?;
        let parent_count = reader.u8()?;
        let parents = (0..parent_count)
            .map(|_| reader.id())
            .collect::<Option<_>>()?;
        Some(Self {
            tree,
            parents,
            time: reader.time()?,
            message: reader.long_text()?,
        })
    }

    fn references(&self) -> Vec<(Id, Kind)> {
        let parents = self.parents.iter().map(|&parent| (parent, Kind::Commit));
        parents.chain([(self.tree, Kind::Tree)]).collect()
    }
}

impl Object for State {
    const KIND: Kind = Kind::State;
    const NAME: &'static str = "상태";

    fn write(&self, encoder: &mut Encoder) -> Result<()> {
        encoder
            .short(self.current.as_bytes())?
            .count(self.branches.len())?;
        for branch in &self.branches {
            encoder
                .short(branch.name.as_bytes())?
                .id(&branch.commit)
                .id(&branch.shelf);
        }

        encoder.u8(self.merge.is_some() as u8);
        if let Some(merge) = &self.merge {
            encoder
                .short(merge.branch.as_bytes())?
                .id(&merge.commit)
                .count(merge.conflicts.len())?;
            for conflict in &merge.conflicts {
                encoder
                    .short(conflict.path.as_bytes())?
                    .optional_reference(conflict.base.as_ref())
                    .optional_reference(conflict.ours.as_ref())
                    .optional_reference(conflict.theirs.as_ref())
                    .u8(conflict.is_resolved as u8);
            }
        }

        Ok(())
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        let current = reader.short_text()?;
        let branches = reader.list(66, |reader| {
            Some(Branch {
                name: reader.short_text()?,
                commit: reader.id()?,
                shelf: reader.id()?,
            })
        })?;
        let merge = reader.optional(|reader| {
            Some(Merge {
                branch: reader.short_text()?,
                commit: reader.id()?,
                conflicts: reader.list(6, |reader| {
                    Some(Conflict {
                        path: reader.path()?,
                        base: reader.optional(Reader::reference)?,
                        ours: reader.optional(Reader::reference)?,
                        theirs: reader.optional(Reader::reference)?,
                        is_resolved: reader.flag()?,
                    })
                })?,
            })
        })?;
        let is_valid = is_ascending(branches.iter().map(|branch| branch.name.as_bytes()));
        is_valid.then_some(Self {
            current,
            branches,
            merge,
        })
    }

    fn references(&self) -> Vec<(Id, Kind)> {
        let mut references = Vec::new();
        for branch in &self.branches {
            references.extend(unless_none(branch.commit, Kind::Commit));
            references.extend(unless_none(branch.shelf, Kind::Tree));
        }

        if let Some(merge) = &self.merge {
            references.push((merge.commit, Kind::Commit));
            for conflict in &merge.conflicts {
                let sides = [conflict.base, conflict.ours, conflict.theirs];
                references.extend(sides.iter().flatten().map(Ref::target));
            }
        }

        references
    }
}

impl Object for Op {
    const KIND: Kind = Kind::Op;
    const NAME: &'static str = "작업 기록";

    fn write(&self, encoder: &mut Encoder) -> Result<()> {
        encoder
            .id(&self.previous)
            .u8(self.kind as u8)
            .time(&self.time)
            .short(self.command.as_bytes())?
            .long(&self.message)?
            .id(&self.state_before)
            .id(&self.state_after)
            .id(&self.target)
            .id(&self.below)
            .id(&self.redo_below)
            .count(self.changes.len())?;
        for change in &self.changes {
            encoder
                .short(change.path.as_bytes())?
                .file_value(change.before.as_ref())
                .file_value(change.after.as_ref());
        }

        Ok(())
    }

    fn parse(reader: &mut Reader) -> Option<Self> {
        let file_value = |reader: &mut Reader| {
            let content = reader.reference()?;
            let attributes = reader.u32()?;
            let is_known = attributes & !KEPT_ATTRIBUTES == 0;
            is_known.then_some(FileValue {
                content,
                attributes,
            })
        };
        let op = Self {
            previous: reader.id()?,
            kind: match reader.u8()? {
                0 => OpKind::Normal,
                1 => OpKind::Undo,
                2 => OpKind::Redo,
                _ => return None,
            },
            time: reader.time()?,
            command: reader.short_text()?,
            message: reader.long_text()?,
            state_before: reader.id()?,
            state_after: reader.id()?,
            target: reader.id()?,
            below: reader.id()?,
            redo_below: reader.id()?,
            changes: reader.list(4, |reader| {
                Some(FileChange {
                    path: reader.path()?,
                    before: reader.optional(file_value)?,
                    after: reader.optional(file_value)?,
                })
            })?,
        };
        let is_valid = op
            .changes
            .is_sorted_by(|left, right| left.place_in_op() < right.place_in_op());
        is_valid.then_some(op)
    }

    fn references(&self) -> Vec<(Id, Kind)> {
        let mut references = vec![(self.state_after, Kind::State)];
        references.extend(unless_none(self.previous, Kind::Op));
        references.extend(unless_none(self.state_before, Kind::State));
        references.extend(unless_none(self.below, Kind::Op));
        references.extend(unless_none(self.redo_below, Kind::Op));
        if self.kind != OpKind::Normal || !self.target.is_none() {
            references.push((self.target, Kind::Op));
        }

        for change in &self.changes {
            let values = [&change.before, &change.after];
            let values = values.into_iter().flatten();
            references.extend(values.map(|value| value.content.target()));
        }

        references
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;

    fn blob(seed: u8) -> Ref {
        Ref {
            kind: RefKind::Blob,
            size: seed as u64,
            id: Id([seed; 32]),
        }
    }

    fn time() -> Timestamp {
        Timestamp {
            unix_ms: -5,
            offset_minutes: -540,
        }
    }

    fn path(text: &str) -> WPath {
        WPath::from_bytes(text.into()).unwrap()
    }

    fn survives<T: Object + PartialEq + Debug>(object: &T) {
        let payload = object.encode().unwrap();
        assert_eq!(&T::decode(&payload).unwrap(), object);
        for length in 0..payload.len() {
            assert!(T::decode(&payload[..length]).is_err(), "{length}");
        }

        let mut longer = payload.clone();
        longer.push(0);
        assert!(T::decode(&longer).is_err());

        for position in 0..payload.len() {
            for value in 0..=255 {
                let mut broken = payload.clone();
                broken[position] = value;
                let _ = T::decode(&broken);
            }
        }
    }

    #[test]
    fn every_object_round_trips_and_resists_damage() {
        survives(&ChunkList {
            size: 300,
            chunks: vec![(Id([1; 32]), 100), (Id([2; 32]), 200)],
        });
        survives(&Tree {
            entries: vec![
                TreeEntry {
                    target: blob(1),
                    name: b"a".to_vec(),
                },
                TreeEntry {
                    target: Ref::tree(Id([3; 32])),
                    name: wpath::from_wide(&[0xD800, 0xAC00]),
                },
            ],
        });
        survives(&Commit {
            tree: Id([4; 32]),
            parents: vec![Id([5; 32]), Id([6; 32])],
            time: time(),
            message: "설명".into(),
        });
        survives(&State {
            current: "main".into(),
            branches: vec![
                Branch {
                    name: "main".into(),
                    commit: Id([7; 32]),
                    shelf: Id::NONE,
                },
                Branch {
                    name: "가지".into(),
                    commit: Id::NONE,
                    shelf: Id([8; 32]),
                },
            ],
            merge: Some(Merge {
                branch: "가지".into(),
                commit: Id([9; 32]),
                conflicts: vec![Conflict {
                    path: path("a/b"),
                    base: None,
                    ours: Some(blob(2)),
                    theirs: Some(blob(3)),
                    is_resolved: true,
                }],
            }),
        });
        survives(&Op {
            previous: Id([1; 32]),
            kind: OpKind::Redo,
            time: time(),
            command: "switch".into(),
            message: "설명".into(),
            state_before: Id([2; 32]),
            state_after: Id([3; 32]),
            target: Id([4; 32]),
            below: Id([5; 32]),
            redo_below: Id([6; 32]),
            changes: vec![FileChange {
                path: path("가/나.txt"),
                before: Some(FileValue {
                    content: blob(4),
                    attributes: 3,
                }),
                after: None,
            }],
        });
    }

    #[test]
    fn layouts_match_the_format_document() {
        let tree = Tree {
            entries: vec![TreeEntry {
                target: blob(1),
                name: b"a".to_vec(),
            }],
        };
        let mut expected = vec![1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0];
        expected.extend([1; 32]);
        expected.extend([1, 0, b'a']);
        assert_eq!(tree.encode().unwrap(), expected);

        let commit = Commit {
            tree: Id([4; 32]),
            parents: vec![Id([5; 32])],
            time: Timestamp {
                unix_ms: 0x0102,
                offset_minutes: 540,
            },
            message: "m".into(),
        };
        let mut expected = vec![4; 32];
        expected.push(1);
        expected.extend([5; 32]);
        expected.extend([2, 1, 0, 0, 0, 0, 0, 0, 0x1C, 2, 1, 0, 0, 0, b'm']);
        assert_eq!(commit.encode().unwrap(), expected);

        let op = Op {
            previous: Id([1; 32]),
            kind: OpKind::Undo,
            time: Timestamp {
                unix_ms: 1,
                offset_minutes: 2,
            },
            command: "c".into(),
            message: "m".into(),
            state_before: Id([2; 32]),
            state_after: Id([3; 32]),
            target: Id([4; 32]),
            below: Id([5; 32]),
            redo_below: Id([6; 32]),
            changes: vec![FileChange {
                path: path("p"),
                before: None,
                after: Some(FileValue {
                    content: blob(7),
                    attributes: 2,
                }),
            }],
        };
        let mut expected = vec![1; 32];
        expected.extend([
            1, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, b'c', 1, 0, 0, 0, b'm',
        ]);
        expected.extend([2; 32]);
        expected.extend([3; 32]);
        expected.extend([4; 32]);
        expected.extend([5; 32]);
        expected.extend([6; 32]);
        expected.extend([1, 0, 0, 0, 1, 0, b'p', 0, 1, 1, 7, 0, 0, 0, 0, 0, 0, 0]);
        expected.extend([7; 32]);
        expected.extend([2, 0, 0, 0]);
        assert_eq!(op.encode().unwrap(), expected);
    }

    #[test]
    fn unsorted_or_unsafe_trees_are_refused() {
        let entry = |name: &str| TreeEntry {
            target: blob(1),
            name: name.into(),
        };
        for names in [["b", "a"], ["a", "a"], ["..", "a"], ["a", "b/c"]] {
            let tree = Tree {
                entries: names.into_iter().map(entry).collect(),
            };
            assert!(tree.encode().is_err(), "{names:?}");
        }
    }

    #[test]
    fn a_folder_may_share_its_name_with_a_file_after_it() {
        let folder = |name: &str| FileChange::of_folder_name(path(name));
        let file = |name: &str| FileChange {
            after: Some(FileValue {
                content: blob(1),
                attributes: 0,
            }),
            ..folder(name)
        };
        let is_accepted = |changes: Vec<FileChange>| {
            let op = Op {
                previous: Id([1; 32]),
                kind: OpKind::Normal,
                time: time(),
                command: "switch".into(),
                message: String::new(),
                state_before: Id([2; 32]),
                state_after: Id([3; 32]),
                target: Id::NONE,
                below: Id::NONE,
                redo_below: Id::NONE,
                changes,
            };
            op.encode().is_ok()
        };
        assert!(is_accepted(vec![folder("a"), file("a"), folder("b")]));
        for changes in [
            vec![file("a"), folder("a")],
            vec![file("a"), file("a")],
            vec![folder("a"), folder("a")],
            vec![folder("b"), file("a")],
        ] {
            assert!(!is_accepted(changes));
        }
    }
}
