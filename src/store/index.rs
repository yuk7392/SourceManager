use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::failpoint;
use super::files::DataFiles;
use super::layout::{Layout, ProjectId, is_missing, remove_if_present, retry, write_at};
use super::object::{Id, Kind};
use super::record::{
    FILE_HEADER_LENGTH, Found, HEADER_LENGTH, Position, ReadAt, RecordHeader, Scanner, Window,
    read_fully, record_length,
};
use crate::codec::crc32::crc32;
use crate::{Result, win};

const MAGIC: &[u8; 8] = b"SMINDX2\0";
const PAGE: usize = 4096;
const ENTRY: usize = 48;
const ENTRIES_PER_PAGE: usize = 85;
const PAGE_COUNT_AT: usize = ENTRIES_PER_PAGE * ENTRY;
const CHECKSUM_AT: usize = PAGE - 4;
const HEADER_FIELDS: usize = 104;
const SMALLEST_SEGMENT: usize = 128;
const GROWTH: usize = 4;
const SCAN_BLOCK: usize = 256 * 1024;
const SURPRISING_TAIL: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub id: Id,
    pub kind: Kind,
    pub position: Position,
    pub stored_length: u32,
}

impl Entry {
    pub fn of(header: &RecordHeader, position: Position) -> Self {
        Self {
            id: header.id,
            kind: header.kind,
            position,
            stored_length: header.stored_length,
        }
    }

    pub fn length(&self) -> u64 {
        record_length(self.stored_length)
    }

    fn to_bytes(self) -> [u8; ENTRY] {
        let mut bytes = [0; ENTRY];
        bytes[..32].copy_from_slice(&self.id.0);
        bytes[32..36].copy_from_slice(&self.position.file.to_le_bytes());
        bytes[36..40].copy_from_slice(&(self.position.offset as u32).to_le_bytes());
        bytes[40..44].copy_from_slice(&self.stored_length.to_le_bytes());
        bytes[44] = self.kind as u8;
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        Some(Self {
            id: Id(bytes[..32].try_into().ok()?),
            kind: Kind::from_byte(bytes[44])?,
            position: Position {
                file: u32_at(32),
                offset: u32_at(36) as u64,
            },
            stored_length: u32_at(40),
        })
    }
}

#[derive(Debug)]
pub struct IndexDamaged;

type Lookup<T> = std::result::Result<T, IndexDamaged>;

enum Source {
    File(File),
    Memory(Vec<u8>),
}

impl ReadAt for Source {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.read_at(offset, buffer),
            Self::Memory(bytes) => {
                let rest = bytes.get(offset as usize..).unwrap_or_default();
                let count = rest.len().min(buffer.len());
                buffer[..count].copy_from_slice(&rest[..count]);
                Ok(count)
            }
        }
    }
}

struct Page {
    number: Option<usize>,
    count: usize,
    bytes: [u8; PAGE],
}

impl Page {
    fn new() -> Self {
        Self {
            number: None,
            count: 0,
            bytes: [0; PAGE],
        }
    }

    fn entry(&self, slot: usize) -> &[u8] {
        &self.bytes[slot * ENTRY..(slot + 1) * ENTRY]
    }
}

struct Segment {
    path: Option<PathBuf>,
    source: Source,
    start: Position,
    end: Position,
    count: usize,
    last: Position,
    last_id: Id,
    page_starts: Vec<u64>,
}

fn prefix_of(id: &Id) -> u64 {
    let [a, b, c, d, e, f, g, h, ..] = id.0;
    u64::from_be_bytes([a, b, c, d, e, f, g, h])
}

impl Segment {
    fn image(project: &ProjectId, start: Position, end: Position, entries: &[Entry]) -> Vec<u8> {
        let page_count = entries.len().div_ceil(ENTRIES_PER_PAGE);
        let directory_at = PAGE * (1 + page_count);
        let mut image = vec![0; directory_at + page_count * 8];
        let (front, directory) = image.split_at_mut(directory_at);
        let (header, pages) = front.split_at_mut(PAGE);

        for ((page, slot), group) in pages
            .as_chunks_mut::<PAGE>()
            .0
            .iter_mut()
            .zip(directory.as_chunks_mut::<8>().0)
            .zip(entries.chunks(ENTRIES_PER_PAGE))
        {
            for (target, entry) in page.as_chunks_mut::<ENTRY>().0.iter_mut().zip(group) {
                target.copy_from_slice(&entry.to_bytes());
            }

            page[PAGE_COUNT_AT..PAGE_COUNT_AT + 4]
                .copy_from_slice(&(group.len() as u32).to_le_bytes());
            let checksum = crc32(&page[..CHECKSUM_AT]);
            page[CHECKSUM_AT..].copy_from_slice(&checksum.to_le_bytes());
            slot.copy_from_slice(&prefix_of(&group[0].id).to_le_bytes());
        }

        let last = entries.iter().max_by_key(|entry| entry.position);
        let last_position = last.map_or(start, |entry| entry.position);
        let last_id = last.map_or(Id::NONE, |entry| entry.id);
        let fields = [
            MAGIC.as_slice(),
            project,
            &start.to_bytes(),
            &end.to_bytes(),
            &(entries.len() as u64).to_le_bytes(),
            &last_position.to_bytes(),
            &last_id.0,
            &crc32(directory).to_le_bytes(),
        ]
        .concat();
        header[..fields.len()].copy_from_slice(&fields);
        let checksum = crc32(&header[..CHECKSUM_AT]);
        header[CHECKSUM_AT..].copy_from_slice(&checksum.to_le_bytes());
        image
    }

    fn parse(source: Source, path: Option<PathBuf>, project: &ProjectId) -> Option<Self> {
        let mut header = vec![0; PAGE];
        if read_fully(&source, 0, &mut header).ok()? != PAGE || !is_checksum_right(&header) {
            return None;
        }

        let fields = &header[..HEADER_FIELDS];
        if &fields[..8] != MAGIC || &fields[8..24] != project {
            return None;
        }

        let position_at = |at: usize| {
            let bytes = fields[at..at + 12].try_into().ok()?;
            Some(Position::from_bytes(bytes))
        };
        let count = u64::from_le_bytes(fields[48..56].try_into().ok()?) as usize;
        let page_count = count.div_ceil(ENTRIES_PER_PAGE);
        let mut directory = Vec::new();
        directory
            .try_reserve_exact(page_count.checked_mul(8)?)
            .ok()?;
        directory.resize(page_count * 8, 0);
        let directory_at = PAGE as u64 * (1 + page_count as u64);
        let filled = read_fully(&source, directory_at, &mut directory).ok()?;
        let directory_checksum = u32::from_le_bytes(fields[100..104].try_into().ok()?);
        if filled != directory.len() || crc32(&directory) != directory_checksum {
            return None;
        }

        Some(Self {
            path,
            source,
            start: position_at(24)?,
            end: position_at(36)?,
            count,
            last: position_at(56)?,
            last_id: Id(fields[68..100].try_into().ok()?),
            page_starts: directory
                .as_chunks::<8>()
                .0
                .iter()
                .map(|bytes| u64::from_le_bytes(*bytes))
                .collect(),
        })
    }

    fn load(&self, number: usize, page: &mut Page) -> Lookup<()> {
        if page.number == Some(number) {
            return Ok(());
        }

        page.number = None;
        let buffer = &mut page.bytes;
        let offset = PAGE as u64 * (1 + number as u64);
        let filled = read_fully(&self.source, offset, buffer).map_err(|_| IndexDamaged)?;
        let count_bytes = buffer[PAGE_COUNT_AT..PAGE_COUNT_AT + 4].try_into().unwrap();
        let count = u32::from_le_bytes(count_bytes) as usize;
        if filled != PAGE || !is_checksum_right(buffer.as_slice()) || count > ENTRIES_PER_PAGE {
            return Err(IndexDamaged);
        }

        page.count = count;
        page.number = Some(number);
        Ok(())
    }

    fn find(&self, id: &Id, page: &mut Page) -> Lookup<Option<Entry>> {
        let prefix = prefix_of(id);
        let first = self
            .page_starts
            .partition_point(|&start| start < prefix)
            .saturating_sub(1);
        let end = self.page_starts.partition_point(|&start| start <= prefix);
        for number in first..end {
            self.load(number, page)?;
            let (mut low, mut high) = (0, page.count);
            while low < high {
                let middle = (low + high) / 2;
                if page.entry(middle)[..32] < id.0[..] {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }

            if low < page.count && page.entry(low)[..32] == id.0 {
                return Entry::from_bytes(page.entry(low))
                    .map(Some)
                    .ok_or(IndexDamaged);
            }
        }

        Ok(None)
    }

    fn entries_in(&self, range: &RangeInclusive<Id>) -> Lookup<Vec<Entry>> {
        let (low, high) = (prefix_of(range.start()), prefix_of(range.end()));
        let first = self
            .page_starts
            .partition_point(|&start| start < low)
            .saturating_sub(1);
        let end = self.page_starts.partition_point(|&start| start <= high);
        let mut entries = Vec::new();
        let mut page = Page::new();
        for number in first..end {
            self.load(number, &mut page)?;
            for slot in 0..page.count {
                let entry = Entry::from_bytes(page.entry(slot)).ok_or(IndexDamaged)?;
                if range.contains(&entry.id) {
                    entries.push(entry);
                }
            }
        }

        Ok(entries)
    }

    fn readable_entries(&self) -> Vec<Entry> {
        let mut entries = Vec::with_capacity(self.count);
        let mut page = Page::new();
        for number in 0..self.page_starts.len() {
            if self.load(number, &mut page).is_ok() {
                entries
                    .extend((0..page.count).filter_map(|slot| Entry::from_bytes(page.entry(slot))));
            }
        }

        entries
    }

    fn entries(&self) -> Lookup<Vec<Entry>> {
        let mut entries = Vec::with_capacity(self.count);
        let mut page = Page::new();
        for number in 0..self.page_starts.len() {
            self.load(number, &mut page)?;
            for slot in 0..page.count {
                entries.push(Entry::from_bytes(page.entry(slot)).ok_or(IndexDamaged)?);
            }
        }

        Ok(entries)
    }

    fn matches_data(&self, files: &DataFiles) -> bool {
        match id_at(files, self.last) {
            Ok(Some(id)) => id == self.last_id,
            Ok(None) => self.nearest_readable_record_matches(files),
            Err(error) => is_missing(&error) && self.nearest_readable_record_matches(files),
        }
    }

    fn nearest_readable_record_matches(&self, files: &DataFiles) -> bool {
        let mut entries = self.readable_entries();
        entries.sort_unstable_by_key(|entry| Reverse(entry.position));
        let mut missing_file = None;
        for entry in entries {
            if missing_file == Some(entry.position.file) {
                continue;
            }

            match id_at(files, entry.position) {
                Ok(Some(id)) => return id == entry.id,
                Ok(None) => {}
                Err(error) if is_missing(&error) => missing_file = Some(entry.position.file),
                Err(_) => return false,
            }
        }

        true
    }

    fn create(
        layout: &Layout,
        project: &ProjectId,
        start: Position,
        end: Position,
        entries: &[Entry],
    ) -> Option<Self> {
        let image = Self::image(project, start, end, entries);
        match write_segment_file(layout, end, &image) {
            Ok((file, path)) => Self::parse(Source::File(file), Some(path), project),
            Err(_) => Self::parse(Source::Memory(image), None, project),
        }
    }

    fn delete_file(&self) {
        if let Some(path) = &self.path {
            let _ = remove_if_present(path);
        }
    }
}

fn id_at(files: &DataFiles, position: Position) -> io::Result<Option<Id>> {
    let mut bytes = [0; HEADER_LENGTH];
    let file = files.get(position.file)?;
    let filled = read_fully(&*file, position.offset, &mut bytes)?;
    let header = RecordHeader::recover(&bytes).filter(|_| filled == HEADER_LENGTH);
    Ok(header.map(|(header, _)| header.id))
}

fn is_checksum_right(page: &[u8]) -> bool {
    crc32(&page[..CHECKSUM_AT]).to_le_bytes() == page[CHECKSUM_AT..]
}

fn write_segment_file(layout: &Layout, end: Position, image: &[u8]) -> io::Result<(File, PathBuf)> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);

    let mut nonce = [0; 8];
    win::fill_random(&mut nonce)?;
    let name = format!(
        "{:06}-{:08x}-{:016x}-{:x}",
        end.file,
        end.offset,
        u64::from_le_bytes(nonce),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    let dir = layout.index_dir();
    let temporary = dir.join(format!("{name}.tmp"));
    let path = dir.join(format!("{name}.idx"));
    let file = win::create_for_move(&temporary).or_else(|_| {
        fs::create_dir_all(&dir)?;
        win::create_for_move(&temporary)
    })?;
    let written = write_at(&file, 0, &image[..image.len() / 2]).and_then(|()| {
        failpoint::hit(failpoint::INDEX_PARTIAL);
        write_at(&file, image.len() as u64 / 2, &image[image.len() / 2..])?;
        retry(|| win::rename_open_file(&file, &path, false))
    });
    if let Err(error) = written {
        let _ = win::delete_open_file(&file);
        return Err(error);
    }

    Ok((file, path))
}

fn newest_first_without_duplicates(entries: &mut Vec<Entry>) {
    entries.sort_unstable_by(|a, b| a.id.cmp(&b.id).then_with(|| b.position.cmp(&a.position)));
    entries.dedup_by_key(|entry| entry.id);
}

pub struct Loaded {
    segments: Vec<Segment>,
    has_vanished: bool,
}

pub fn load_segments(layout: &Layout, project: &ProjectId) -> Loaded {
    let mut loaded = Loaded {
        segments: Vec::new(),
        has_vanished: false,
    };
    for path in segment_files(layout) {
        match File::open(&path) {
            Ok(file) => {
                let segment = Segment::parse(Source::File(file), Some(path), project);
                loaded.segments.extend(segment);
            }
            Err(_) => loaded.has_vanished = true,
        }
    }

    loaded
}

fn segment_files(layout: &Layout) -> Vec<PathBuf> {
    files_in_index_dir(layout)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "idx"))
        .collect()
}

fn files_in_index_dir(layout: &Layout) -> Vec<PathBuf> {
    fs::read_dir(layout.index_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| item.path())
        .collect()
}

#[derive(Default)]
struct Contents {
    segments: Arc<Vec<Arc<Segment>>>,
    recent: HashMap<Id, Entry>,
}

impl Contents {
    fn covered(&self) -> Position {
        self.segments
            .last()
            .map_or(Position::START, |segment| segment.end)
    }
}

pub struct Index {
    layout: Layout,
    project: ProjectId,
    contents: RwLock<Contents>,
}

impl Index {
    pub const LOAD_ATTEMPTS: usize = 3;

    pub fn assemble(
        layout: &Layout,
        project: &ProjectId,
        files: &DataFiles,
        loaded: Loaded,
        published: Position,
        end: Position,
    ) -> Result<(Self, bool)> {
        let has_vanished = loaded.has_vanished;
        let mut chain: Vec<Arc<Segment>> = Vec::new();
        let mut available: Vec<Segment> = loaded.segments;
        available.retain(|segment| segment.end <= published && segment.start < segment.end);
        loop {
            let covered = chain.last().map_or(Position::START, |segment| segment.end);
            let longest = available
                .iter()
                .enumerate()
                .filter(|(_, segment)| segment.start == covered)
                .max_by_key(|(_, segment)| segment.end)
                .map(|(index, _)| index);
            let Some(index) = longest else { break };
            let segment = available.swap_remove(index);
            if segment.matches_data(files) {
                chain.push(Arc::new(segment));
            }
        }

        let covered = chain.last().map_or(Position::START, |segment| segment.end);
        let mut recent = HashMap::new();
        scan_headers(files, covered, end, |entry| {
            recent.insert(entry.id, entry);
        })?;
        let is_incomplete = has_vanished && recent.len() >= SMALLEST_SEGMENT;
        let index = Self {
            layout: layout.clone(),
            project: *project,
            contents: RwLock::new(Contents {
                segments: Arc::new(chain),
                recent,
            }),
        };
        if !is_incomplete && index.read().recent.len() >= SURPRISING_TAIL {
            index.save(published);
        }

        Ok((index, is_incomplete))
    }

    fn read(&self) -> RwLockReadGuard<'_, Contents> {
        self.contents.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Contents> {
        self.contents
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn find(&self, id: &Id) -> Lookup<Option<Entry>> {
        let segments = {
            let contents = self.read();
            if let Some(entry) = contents.recent.get(id) {
                return Ok(Some(*entry));
            }

            contents.segments.clone()
        };
        for segment in segments.iter().rev() {
            if let Some(entry) = segment.find(id, &mut Page::new())? {
                return Ok(Some(entry));
            }
        }

        Ok(None)
    }

    pub fn holds_all(&self, wanted: &[(Id, Kind)]) -> Lookup<bool> {
        let (mut wanted, segments) = {
            let contents = self.read();
            let mut older = Vec::new();
            for (id, kind) in wanted {
                match contents.recent.get(id) {
                    Some(entry) if entry.kind == *kind => {}
                    Some(_) => return Ok(false),
                    None => older.push((*id, *kind)),
                }
            }

            (older, contents.segments.clone())
        };
        wanted.sort_unstable_by_key(|(id, _)| *id);
        for segment in segments.iter().rev() {
            let mut page = Page::new();
            let mut absent = Vec::new();
            for (id, kind) in wanted {
                match segment.find(&id, &mut page)? {
                    Some(entry) if entry.kind == kind => {}
                    Some(_) => return Ok(false),
                    None => absent.push((id, kind)),
                }
            }

            wanted = absent;
        }

        Ok(wanted.is_empty())
    }

    pub fn entries_in(&self, range: &RangeInclusive<Id>) -> Lookup<Vec<Entry>> {
        let (mut entries, segments) = {
            let contents = self.read();
            let recent = contents.recent.values().copied();
            let entries: Vec<Entry> = recent.filter(|entry| range.contains(&entry.id)).collect();
            (entries, contents.segments.clone())
        };
        for segment in segments.iter() {
            entries.extend(segment.entries_in(range)?);
        }

        Ok(entries)
    }

    pub fn find_recent(&self, id: &Id) -> Option<Entry> {
        self.read().recent.get(id).copied()
    }

    pub fn insert(&self, entry: Entry) {
        self.write().recent.insert(entry.id, entry);
    }

    fn entries_where(&self, is_wanted: impl Fn(&Entry) -> bool) -> Vec<Entry> {
        let contents = self.read();
        let mut entries: Vec<Entry> = contents
            .recent
            .values()
            .copied()
            .filter(&is_wanted)
            .collect();
        for segment in contents.segments.iter() {
            let found = segment.readable_entries().into_iter();
            entries.extend(found.filter(&is_wanted));
        }

        entries.sort_by_key(|entry| entry.position);
        entries.dedup_by_key(|entry| entry.position);
        entries
    }

    pub fn rebuild(&self, files: &DataFiles, published: Position, end: Position) -> Result<()> {
        let mut old_entries = Vec::new();
        let mut recent = HashMap::new();
        let losses = scan_headers(files, Position::START, end, |entry| {
            if entry.position < published {
                old_entries.push(entry);
            } else {
                recent.insert(entry.id, entry);
            }
        })?;
        if !losses.ranges.is_empty() {
            let present: HashSet<Id> = old_entries.iter().map(|entry| entry.id).collect();
            let lost = self
                .entries_where(|entry| losses.ranges.iter().any(|range| range.touches(entry)))
                .into_iter()
                .filter(|entry| !present.contains(&entry.id) && !recent.contains_key(&entry.id));
            old_entries.extend(lost);
        }

        newest_first_without_duplicates(&mut old_entries);

        let mut segments = Vec::new();
        if old_entries.len() >= SMALLEST_SEGMENT {
            let (start, project) = (Position::START, &self.project);
            let created = if !losses.is_data_short {
                Segment::create(&self.layout, project, start, published, &old_entries)
            } else {
                let image = Segment::image(project, start, published, &old_entries);
                Segment::parse(Source::Memory(image), None, project)
            };
            segments.extend(created.map(Arc::new));
        }

        if segments.is_empty() {
            for entry in old_entries {
                recent.entry(entry.id).or_insert(entry);
            }
        }

        let segments = Arc::new(segments);
        let replaced = std::mem::replace(&mut *self.write(), Contents { segments, recent });
        if !losses.is_data_short {
            for segment in replaced.segments.iter() {
                segment.delete_file();
            }
        }

        Ok(())
    }

    pub fn save(&self, published: Position) {
        let (mut segments, mut entries) = {
            let contents = self.read();
            if contents.recent.len() < SMALLEST_SEGMENT || contents.covered() >= published {
                return;
            }

            let is_published = |entry: &&Entry| entry.position < published;
            let entries: Vec<Entry> = contents
                .recent
                .values()
                .filter(is_published)
                .copied()
                .collect();
            (contents.segments.to_vec(), entries)
        };
        if entries.is_empty() {
            return;
        }

        let mut start = segments
            .last()
            .map_or(Position::START, |segment| segment.end);
        let mut merged = Vec::new();
        while let Some(previous) = segments.pop_if(|last| last.count < entries.len() * GROWTH) {
            let Ok(older) = previous.entries() else {
                segments.push(previous);
                break;
            };
            entries.extend(older);
            start = previous.start;
            merged.push(previous);
        }

        newest_first_without_duplicates(&mut entries);

        let created = Segment::create(&self.layout, &self.project, start, published, &entries);
        let Some(segment) = created else { return };
        segments.push(Arc::new(segment));
        {
            let mut contents = self.write();
            contents.segments = Arc::new(segments);
            contents
                .recent
                .retain(|_, entry| entry.position >= published);
        }
        for segment in merged {
            segment.delete_file();
        }
    }

    pub fn delete_unused_files(&self, files: &DataFiles, published: Position) {
        let contents = self.read();
        let is_used = |path: &Path| {
            contents
                .segments
                .iter()
                .any(|segment| segment.path.as_deref() == Some(path))
        };
        let mut unused = files_in_index_dir(&self.layout);
        unused.retain(|path| !is_used(path));
        if !unused.is_empty() && files.whole_lengths(published).is_ok() {
            for path in unused {
                let _ = remove_if_present(&path);
            }
        }
    }
}

pub struct Places<'a> {
    index: &'a Index,
    sorted: OnceCell<Vec<Entry>>,
}

impl<'a> Places<'a> {
    pub fn new(index: &'a Index) -> Self {
        Self {
            index,
            sorted: OnceCell::new(),
        }
    }

    pub fn between(&self, file: u32, from: u64, to: u64) -> &[Entry] {
        let sorted = self
            .sorted
            .get_or_init(|| self.index.entries_where(|_| true));
        let count_before = |offset: u64| {
            sorted.partition_point(|entry| entry.position < Position { file, offset })
        };
        &sorted[count_before(from)..count_before(to)]
    }
}

#[cfg(test)]
pub fn install_segment(layout: &Layout, project: &ProjectId, end: Position, entries: &[Entry]) {
    let image = Segment::image(project, Position::START, end, entries);
    write_segment_file(layout, end, &image).unwrap();
}

struct LostRange {
    file: u32,
    from: u64,
    to: u64,
}

impl LostRange {
    fn touches(&self, entry: &Entry) -> bool {
        let start = entry.position.offset;
        entry.position.file == self.file && start < self.to && start + entry.length() > self.from
    }
}

#[derive(Default)]
struct Losses {
    ranges: Vec<LostRange>,
    is_data_short: bool,
}

fn scan_headers(
    files: &DataFiles,
    start: Position,
    end: Position,
    mut visit: impl FnMut(Entry),
) -> Result<Losses> {
    let mut losses = Losses::default();
    for number in start.file..=end.file {
        if start >= end {
            break;
        }

        let length = files.length(number)?;
        let expected = if number == end.file {
            Some(end.offset)
        } else {
            files.recorded_length(number)?
        };
        if length.is_none_or(|length| Some(length) < expected) {
            losses.is_data_short = true;
            losses.ranges.push(LostRange {
                file: number,
                from: length.unwrap_or(0),
                to: u64::MAX,
            });
        }

        let from = if number == start.file {
            start.offset
        } else {
            FILE_HEADER_LENGTH as u64
        };
        let mut to = length.unwrap_or(0);
        if number == end.file {
            to = to.min(end.offset);
        }

        if from >= to {
            continue;
        }

        let io_error = |error| files.error(number, error);
        let file = files.get(number).map_err(io_error)?;
        let mut scanner = Scanner::new(Window::new(&*file, SCAN_BLOCK), from, to);
        while let Some(found) = scanner.next().map_err(io_error)? {
            match found {
                Found::Record { offset, header, .. } => {
                    let position = Position {
                        file: number,
                        offset,
                    };
                    visit(Entry::of(&header, position));
                }
                Found::Gap { offset, length, .. } => losses.ranges.push(LostRange {
                    file: number,
                    from: offset,
                    to: offset + length,
                }),
            }
        }
    }

    Ok(losses)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seed: u32) -> Entry {
        Entry {
            id: Id::of(Kind::Blob, &seed.to_le_bytes()),
            kind: Kind::Blob,
            position: Position {
                file: seed / 1000,
                offset: 32 + seed as u64,
            },
            stored_length: seed,
        }
    }

    fn segment(count: u32) -> (Segment, Vec<Entry>) {
        let mut entries: Vec<Entry> = (0..count).map(entry).collect();
        newest_first_without_duplicates(&mut entries);
        let end = Position {
            file: 99,
            offset: 1,
        };
        let image = Segment::image(&[1; 16], Position::START, end, &entries);
        let segment = Segment::parse(Source::Memory(image), None, &[1; 16]).unwrap();
        (segment, entries)
    }

    #[test]
    fn segments_find_exactly_what_they_hold() {
        for count in [1, 84, 85, 86, 3000] {
            let (segment, entries) = segment(count);
            assert_eq!(segment.count, count as usize);
            assert_eq!(segment.last, entry(count - 1).position);
            assert_eq!(segment.entries().unwrap(), entries);
            for wanted in &entries {
                assert_eq!(
                    segment.find(&wanted.id, &mut Page::new()).unwrap(),
                    Some(*wanted)
                );
            }

            for absent in count..count + 500 {
                assert_eq!(
                    segment.find(&entry(absent).id, &mut Page::new()).unwrap(),
                    None
                );
            }
        }
    }

    #[test]
    fn equal_prefixes_across_pages_are_found() {
        let mut entries: Vec<Entry> = (0..400u32)
            .map(|index| {
                let mut entry = entry(index);
                let mut id = [7; 32];
                id[28..].copy_from_slice(&index.to_be_bytes());
                entry.id = Id(id);
                entry
            })
            .collect();
        newest_first_without_duplicates(&mut entries);
        let image = Segment::image(&[1; 16], Position::START, entry(1).position, &entries);
        let segment = Segment::parse(Source::Memory(image), None, &[1; 16]).unwrap();
        for wanted in &entries {
            assert_eq!(
                segment.find(&wanted.id, &mut Page::new()).unwrap(),
                Some(*wanted)
            );
        }
    }

    #[test]
    fn damaged_segments_are_never_believed() {
        let (segment, entries) = segment(200);
        let Source::Memory(image) = segment.source else {
            unreachable!()
        };
        for position in (0..image.len()).step_by(97) {
            let mut broken = image.clone();
            broken[position] ^= 0x10;
            let Some(segment) = Segment::parse(Source::Memory(broken), None, &[1; 16]) else {
                continue;
            };
            for wanted in &entries {
                if let Ok(found) = segment.find(&wanted.id, &mut Page::new()) {
                    assert_eq!(found, Some(*wanted));
                }
            }
        }

        for length in (0..image.len()).step_by(1001) {
            let cut = Source::Memory(image[..length].to_vec());
            assert!(Segment::parse(cut, None, &[1; 16]).is_none());
        }
    }

    #[test]
    fn the_latest_copy_of_a_duplicate_wins() {
        let old = entry(5);
        let mut new = old;
        new.position.offset += 100;
        let mut entries = vec![old, new, entry(6)];
        newest_first_without_duplicates(&mut entries);
        assert_eq!(entries.len(), 2);
        assert!(entries.contains(&new));
    }
}
