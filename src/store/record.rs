use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;

use super::layout::{ProjectId, retry};
use super::object::{Id, Kind};
use crate::codec::crc32::crc32;
use crate::codec::deflate::{compress, decompress};
use crate::win;

pub const HEADER_LENGTH: usize = 56;
pub const FILE_HEADER_LENGTH: usize = 32;
pub const FILE_LIMIT: u64 = 1 << 30;
pub const SECTOR: usize = 4096;
pub const LARGEST_STORED: usize = u32::MAX as usize - FILE_HEADER_LENGTH - HEADER_LENGTH;

const MAGIC: &[u8; 4] = b"SMR1";
const FILE_MAGIC: &[u8; 8] = b"SMDATA1\0";
const CHECKED_LENGTH: usize = HEADER_LENGTH - 4;
const SEARCH_STEP: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub file: u32,
    pub offset: u64,
}

impl Position {
    pub const START: Position = Position {
        file: 0,
        offset: FILE_HEADER_LENGTH as u64,
    };

    pub fn to_bytes(self) -> [u8; 12] {
        let mut bytes = [0; 12];
        bytes[..4].copy_from_slice(&self.file.to_le_bytes());
        bytes[4..].copy_from_slice(&self.offset.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: [u8; 12]) -> Self {
        let [a, b, c, d, offset @ ..] = bytes;
        Self {
            file: u32::from_le_bytes([a, b, c, d]),
            offset: u64::from_le_bytes(offset),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    Plain = 0,
    Deflate = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordHeader {
    pub kind: Kind,
    pub codec: Codec,
    pub stored_length: u32,
    pub raw_length: u32,
    pub id: Id,
    pub stored_checksum: u32,
}

impl RecordHeader {
    pub fn to_bytes(self) -> [u8; HEADER_LENGTH] {
        let mut bytes = [0; HEADER_LENGTH];
        bytes[..4].copy_from_slice(MAGIC);
        bytes[4] = self.kind as u8;
        bytes[5] = self.codec as u8;
        bytes[8..12].copy_from_slice(&self.stored_length.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.raw_length.to_le_bytes());
        bytes[16..48].copy_from_slice(&self.id.0);
        bytes[48..52].copy_from_slice(&self.stored_checksum.to_le_bytes());
        let checksum = crc32(&bytes[..CHECKED_LENGTH]);
        bytes[CHECKED_LENGTH..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8; HEADER_LENGTH]) -> Option<Self> {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        if &bytes[..4] != MAGIC
            || bytes[6..8] != [0, 0]
            || u32_at(CHECKED_LENGTH) != crc32(&bytes[..CHECKED_LENGTH])
        {
            return None;
        }

        Some(Self {
            kind: Kind::from_byte(bytes[4])?,
            codec: match bytes[5] {
                0 => Codec::Plain,
                1 => Codec::Deflate,
                _ => return None,
            },
            stored_length: u32_at(8),
            raw_length: u32_at(12),
            id: Id(bytes[16..48].try_into().unwrap()),
            stored_checksum: u32_at(48),
        })
    }

    pub fn recover(bytes: &[u8; HEADER_LENGTH]) -> Option<(Self, bool)> {
        match Self::from_bytes(bytes) {
            Some(header) => Some((header, false)),
            None => Self::from_bytes_with_one_wrong(bytes).map(|header| (header, true)),
        }
    }

    fn from_bytes_with_one_wrong(bytes: &[u8; HEADER_LENGTH]) -> Option<Self> {
        let matching = bytes[..4].iter().zip(MAGIC).filter(|(a, b)| a == b);
        if matching.count() < MAGIC.len() - 1 {
            return None;
        }

        let mut candidate = *bytes;
        for position in 0..HEADER_LENGTH {
            for value in 0..=u8::MAX {
                candidate[position] = value;
                if let Some(header) = Self::from_bytes(&candidate) {
                    return Some(header);
                }
            }

            candidate[position] = bytes[position];
        }

        None
    }

    pub fn length(&self) -> u64 {
        record_length(self.stored_length)
    }

    pub fn unpack(&self, stored: &[u8]) -> Option<Vec<u8>> {
        if stored.len() != self.stored_length as usize {
            return None;
        }

        let payload = match self.codec {
            Codec::Plain if self.stored_length == self.raw_length => stored.to_vec(),
            Codec::Plain => return None,
            Codec::Deflate => decompress(stored, self.raw_length as usize).ok()?,
        };
        (Id::of(self.kind, &payload) == self.id).then_some(payload)
    }
}

pub fn record_length(stored_length: u32) -> u64 {
    HEADER_LENGTH as u64 + stored_length as u64
}

pub struct Packed<'a> {
    pub header: RecordHeader,
    pub compressed: Option<Vec<u8>>,
    pub payload: &'a [u8],
}

impl<'a> Packed<'a> {
    pub fn new(kind: Kind, id: Id, payload: &'a [u8]) -> Option<Self> {
        let raw_length = u32::try_from(payload.len()).ok()?;
        let compressed = Some(compress(payload)).filter(|bytes| bytes.len() < payload.len());
        let stored = compressed.as_deref().unwrap_or(payload);
        if stored.len() > LARGEST_STORED {
            return None;
        }

        Some(Self {
            header: RecordHeader {
                kind,
                codec: if compressed.is_some() {
                    Codec::Deflate
                } else {
                    Codec::Plain
                },
                stored_length: stored.len() as u32,
                raw_length,
                id,
                stored_checksum: crc32(stored),
            },
            compressed,
            payload,
        })
    }

    pub fn stored(&self) -> &[u8] {
        self.compressed.as_deref().unwrap_or(self.payload)
    }
}

pub fn file_header(
    number: u32,
    previous_length: u32,
    project: &ProjectId,
) -> [u8; FILE_HEADER_LENGTH] {
    let mut bytes = [0; FILE_HEADER_LENGTH];
    bytes[..8].copy_from_slice(FILE_MAGIC);
    bytes[8..12].copy_from_slice(&number.to_le_bytes());
    bytes[12..16].copy_from_slice(&previous_length.to_le_bytes());
    bytes[16..].copy_from_slice(project);
    bytes
}

pub fn previous_length_in(header: &[u8], number: u32, project: &ProjectId) -> Option<u32> {
    let previous_length = u32::from_le_bytes(header.get(12..16)?.try_into().ok()?);
    let is_right = header == file_header(number, previous_length, project)
        && (number > 0 || previous_length == 0);
    is_right.then_some(previous_length)
}

pub fn is_unreadable_media(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(win::is_unreadable_media)
}

pub trait ReadAt {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize>;
}

impl ReadAt for File {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        retry(|| self.seek_read(buffer, offset))
    }
}

impl<R: ReadAt> ReadAt for &R {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buffer)
    }
}

pub fn read_fully(reader: &impl ReadAt, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let count = reader.read_at(offset + filled as u64, &mut buffer[filled..])?;
        if count == 0 {
            break;
        }

        filled += count;
    }

    Ok(filled)
}

struct AlignedBuffer {
    bytes: Vec<u8>,
    shift: usize,
}

impl AlignedBuffer {
    fn new(capacity: usize) -> Self {
        let bytes = vec![0; capacity + SECTOR];
        let misalignment = bytes.as_ptr() as usize % SECTOR;
        Self {
            shift: (SECTOR - misalignment) % SECTOR,
            bytes,
        }
    }

    fn capacity(&self) -> usize {
        self.bytes.len() - SECTOR
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[self.shift..self.shift + self.capacity()]
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        let range = self.shift..self.shift + self.capacity();
        &mut self.bytes[range]
    }
}

pub struct Window<R> {
    reader: R,
    buffer: AlignedBuffer,
    start: u64,
    length: usize,
    block: usize,
    unreadable: Option<Vec<u64>>,
}

impl<R: ReadAt> Window<R> {
    pub fn new(reader: R, block: usize) -> Self {
        Self {
            reader,
            buffer: AlignedBuffer::new(block),
            start: 0,
            length: 0,
            block,
            unreadable: None,
        }
    }

    pub fn tolerating_bad_sectors(reader: R, block: usize) -> Self {
        Self {
            unreadable: Some(Vec::new()),
            ..Self::new(reader, block)
        }
    }

    pub fn take_unreadable(&mut self) -> Vec<u64> {
        self.unreadable.take().unwrap_or_default()
    }

    pub fn bytes(&mut self, offset: u64, length: usize) -> io::Result<&[u8]> {
        let end = offset + length as u64;
        let window_end = self.start + self.length as u64;
        if offset < self.start || end > window_end {
            self.load(offset, length)?;
        }

        let from = (offset - self.start) as usize;
        let to = (from + length).min(self.length);
        Ok(self.buffer.as_slice().get(from..to).unwrap_or_default())
    }

    fn load(&mut self, offset: u64, length: usize) -> io::Result<()> {
        let window_end = self.start + self.length as u64;
        let new_start = offset - offset % SECTOR as u64;
        let is_jump = offset > window_end;
        let can_keep =
            (self.start..window_end).contains(&new_start) && self.length.is_multiple_of(SECTOR);
        let kept = if can_keep {
            (window_end - new_start) as usize
        } else {
            0
        };

        let needed = (offset - new_start) as usize + length;
        let ahead = if is_jump { SECTOR } else { self.block };
        let target = needed.max(ahead).next_multiple_of(SECTOR);
        let kept_from = self.length - kept;
        if target > self.buffer.capacity() {
            let mut larger = AlignedBuffer::new(target);
            larger.as_mut_slice()[..kept]
                .copy_from_slice(&self.buffer.as_slice()[kept_from..kept_from + kept]);
            self.buffer = larger;
        } else {
            self.buffer
                .as_mut_slice()
                .copy_within(kept_from..kept_from + kept, 0);
        }

        self.start = new_start;
        self.length = kept;
        while self.length < target {
            let from = self.start + self.length as u64;
            let free = &mut self.buffer.as_mut_slice()[self.length..target];
            let count = match self.reader.read_at(from, free) {
                Err(error) if self.unreadable.is_some() && is_unreadable_media(&error) => {
                    self.read_sector_by_sector(target)?
                }
                read => read?,
            };
            self.length += count;
            if count == 0 || count % SECTOR != 0 {
                break;
            }
        }

        Ok(())
    }

    fn read_sector_by_sector(&mut self, target: usize) -> io::Result<usize> {
        let mut total = 0;
        while self.length + total < target {
            let at = self.length + total;
            let from = self.start + at as u64;
            let sector = &mut self.buffer.as_mut_slice()[at..at + SECTOR];
            let count = match self.reader.read_at(from, sector) {
                Err(error) if is_unreadable_media(&error) => {
                    sector.fill(0);
                    if let Some(unreadable) = &mut self.unreadable {
                        unreadable.push(from);
                    }

                    SECTOR
                }
                read => read?,
            };
            total += count;
            if count < SECTOR {
                break;
            }
        }

        Ok(total)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Record {
        offset: u64,
        header: RecordHeader,
        is_header_damaged: bool,
    },
    Gap {
        offset: u64,
        length: u64,
        id: Option<Id>,
    },
}

pub struct Scanner<R> {
    window: Window<R>,
    next: u64,
    end: u64,
}

impl<R: ReadAt> Scanner<R> {
    pub fn new(window: Window<R>, start: u64, end: u64) -> Self {
        Self {
            window,
            next: start,
            end,
        }
    }

    pub fn window(&mut self) -> &mut Window<R> {
        &mut self.window
    }

    pub fn next(&mut self) -> io::Result<Option<Found>> {
        let offset = self.next;
        if offset >= self.end {
            return Ok(None);
        }

        let bytes = self.window.bytes(offset, HEADER_LENGTH)?;
        let mut lost_id = None;
        if let Ok(bytes) = <&[u8; HEADER_LENGTH]>::try_from(bytes)
            && let Some((header, is_header_damaged)) = RecordHeader::recover(bytes)
        {
            if offset + header.length() <= self.end {
                self.next = offset + header.length();
                return Ok(Some(Found::Record {
                    offset,
                    header,
                    is_header_damaged,
                }));
            }

            lost_id = Some(header.id);
        }

        self.next = self.find_header(offset + 1)?;
        Ok(Some(Found::Gap {
            offset,
            length: self.next - offset,
            id: lost_id,
        }))
    }

    fn find_header(&mut self, from: u64) -> io::Result<u64> {
        let mut base = from;
        while base + (HEADER_LENGTH as u64) <= self.end {
            let wanted = ((self.end - base) as usize).min(SEARCH_STEP);
            let bytes = self.window.bytes(base, wanted)?;
            if bytes.len() < HEADER_LENGTH {
                break;
            }

            for (start, candidate) in bytes.windows(HEADER_LENGTH).enumerate() {
                if !candidate.starts_with(MAGIC) {
                    continue;
                }

                let offset = base + start as u64;
                let header = candidate.try_into().ok().and_then(RecordHeader::from_bytes);
                if header.is_some_and(|header| offset + header.length() <= self.end) {
                    return Ok(offset);
                }
            }

            base += (bytes.len() - HEADER_LENGTH + 1) as u64;
        }

        Ok(self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ReadAt for &[u8] {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let rest = self.get(offset as usize..).unwrap_or_default();
            let count = rest.len().min(buffer.len());
            buffer[..count].copy_from_slice(&rest[..count]);
            Ok(count)
        }
    }

    struct Unplugged<'a> {
        bytes: &'a [u8],
        from: u64,
        code: i32,
    }

    impl ReadAt for Unplugged<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
            if offset + buffer.len() as u64 > self.from {
                return Err(io::Error::from_raw_os_error(self.code));
            }

            self.bytes.read_at(offset, buffer)
        }
    }

    struct BadSector<'a> {
        bytes: &'a [u8],
        bad: u64,
    }

    impl ReadAt for BadSector<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
            let end = offset + buffer.len() as u64;
            if (offset..end).contains(&self.bad) {
                return Err(io::Error::from_raw_os_error(23));
            }

            self.bytes.read_at(offset, buffer)
        }
    }

    fn record(payload: &[u8]) -> Vec<u8> {
        let id = Id::of(Kind::Blob, payload);
        let packed = Packed::new(Kind::Blob, id, payload).unwrap();
        let mut bytes = packed.header.to_bytes().to_vec();
        bytes.extend_from_slice(packed.stored());
        bytes
    }

    #[test]
    fn the_stored_checksum_covers_the_stored_bytes() {
        for payload in [noise(300, 1), vec![7; 300], Vec::new()] {
            let bytes = record(&payload);
            let (header, stored) = bytes.split_first_chunk::<HEADER_LENGTH>().unwrap();
            let header = RecordHeader::from_bytes(header).unwrap();
            assert_eq!(header.stored_checksum, crc32(stored));
            assert_eq!(header.stored_length as usize, stored.len());
        }
    }

    fn scan<R: ReadAt>(window: Window<R>, end: usize) -> Vec<Found> {
        let mut scanner = Scanner::new(window, 0, end as u64);
        let mut found = Vec::new();
        while let Some(item) = scanner.next().unwrap() {
            found.push(item);
        }

        found
    }

    fn noise(length: usize, mut seed: u64) -> Vec<u8> {
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                (seed >> 56) as u8
            })
            .collect()
    }

    #[test]
    fn header_layout_matches_the_format_document() {
        let header = RecordHeader {
            kind: Kind::Tree,
            codec: Codec::Deflate,
            stored_length: 0x0102,
            raw_length: 0x0304,
            id: Id([7; 32]),
            stored_checksum: 0x0506,
        };
        let bytes = header.to_bytes();
        assert_eq!(&bytes[..16], b"SMR1\x03\x01\0\0\x02\x01\0\0\x04\x03\0\0");
        assert_eq!(bytes[16..48], [7; 32]);
        assert_eq!(bytes[48..52], [6, 5, 0, 0]);
        assert_eq!(bytes[52..], crc32(&bytes[..52]).to_le_bytes());
        assert_eq!(RecordHeader::from_bytes(&bytes), Some(header));

        let file = file_header(3, 0x0506, &[9; 16]);
        assert_eq!(&file[..16], b"SMDATA1\0\x03\0\0\0\x06\x05\0\0");
        assert_eq!(file[16..], [9; 16]);
        assert_eq!(previous_length_in(&file, 3, &[9; 16]), Some(0x0506));
        assert_eq!(previous_length_in(&file, 2, &[9; 16]), None);
        assert_eq!(previous_length_in(&file[..20], 3, &[9; 16]), None);
        assert_eq!(
            previous_length_in(&file_header(0, 1, &[9; 16]), 0, &[9; 16]),
            None
        );
    }

    #[test]
    fn any_single_wrong_header_byte_is_corrected() {
        let bytes: [u8; HEADER_LENGTH] = record(b"payload")[..HEADER_LENGTH].try_into().unwrap();
        let header = RecordHeader::from_bytes(&bytes).unwrap();
        for position in 0..HEADER_LENGTH {
            for flip in [1, 0x80, 0xFF] {
                let mut broken = bytes;
                broken[position] ^= flip;
                assert_eq!(RecordHeader::from_bytes(&broken), None);
                assert_eq!(
                    RecordHeader::from_bytes_with_one_wrong(&broken),
                    Some(header)
                );
            }
        }

        assert_eq!(
            RecordHeader::from_bytes_with_one_wrong(&[0; HEADER_LENGTH]),
            None
        );
    }

    #[test]
    fn scanning_works_with_any_block_size_and_skips_damage() {
        let payloads = [noise(10, 1), noise(9000, 2), vec![], noise(70_000, 3)];
        let mut bytes = Vec::new();
        let mut starts = Vec::new();
        for payload in &payloads {
            starts.push(bytes.len() as u64);
            bytes.extend(record(payload));
        }

        for block in [4096, 8192, 1 << 20] {
            let found = scan(Window::new(bytes.as_slice(), block), bytes.len());
            let offsets: Vec<u64> = found
                .iter()
                .map(|item| match item {
                    Found::Record { offset, .. } => *offset,
                    Found::Gap { .. } => panic!("{item:?}"),
                })
                .collect();
            assert_eq!(offsets, starts);
        }

        let mut broken = bytes.clone();
        let second = starts[1] as usize;
        broken[second..second + 40].fill(0xEE);
        let found = scan(Window::new(broken.as_slice(), 4096), broken.len());
        assert_eq!(found.len(), 4);
        assert_eq!(
            found[1],
            Found::Gap {
                offset: starts[1],
                length: starts[2] - starts[1],
                id: None
            }
        );

        let cut = scan(Window::new(bytes.as_slice(), 4096), bytes.len() - 1);
        assert_eq!(
            cut[3],
            Found::Gap {
                offset: starts[3],
                length: bytes.len() as u64 - 1 - starts[3],
                id: Some(Id::of(Kind::Blob, &payloads[3]))
            }
        );
    }

    #[test]
    fn a_drive_that_went_away_is_not_a_bad_sector() {
        let bytes = record(&noise(50_000, 1));
        for code in [
            win::ERROR_DEVICE_NOT_CONNECTED,
            win::ERROR_NOT_READY,
            win::ERROR_NO_SUCH_DEVICE,
        ] {
            let source = Unplugged {
                bytes: &bytes,
                from: 24_576,
                code,
            };
            let mut window = Window::tolerating_bad_sectors(source, 4096);
            assert!(window.bytes(0, 4096).is_ok());
            let error = window.bytes(0, bytes.len()).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
            assert!(window.take_unreadable().is_empty());
        }
    }

    #[test]
    fn a_bad_sector_does_not_hide_its_neighbours() {
        let payloads = [noise(20_000, 1), noise(20_000, 2), noise(20_000, 3)];
        let bytes: Vec<u8> = payloads
            .iter()
            .flat_map(|payload| record(payload))
            .collect();
        let source = BadSector {
            bytes: &bytes,
            bad: 24_576 + 100,
        };
        let mut scanner = Scanner::new(
            Window::tolerating_bad_sectors(source, 1 << 20),
            0,
            bytes.len() as u64,
        );
        let mut intact = 0;
        while let Some(Found::Record { offset, header, .. }) = scanner.next().unwrap() {
            let stored = scanner
                .window()
                .bytes(offset + HEADER_LENGTH as u64, header.stored_length as usize)
                .unwrap();
            intact += header.unpack(stored).is_some() as u32;
        }

        assert_eq!(intact, 2);
        assert_eq!(scanner.window().take_unreadable(), [24_576]);
    }
}
