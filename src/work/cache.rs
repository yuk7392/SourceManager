use std::path::Path;

use super::folder::{Folder, now};
use super::listing::{Entry, Listing, Stat, WorkFile};
use crate::codec::sha256::sha256;
use crate::store::{Id, ProjectId, Ref, RefKind};
use crate::wpath::WPath;

const MAGIC: &[u8; 8] = b"SMCACHE1";
const DIGEST: usize = 32;
const UNFLUSHED_WINDOW: i64 = 5 * 60 * 10_000_000;

const HAS_HEAD: u8 = 1;
const HAS_FILE: u8 = 2;
const IS_SAME: u8 = 4;
const IS_LINKED: u8 = 8;

pub fn pack_cache(folder: &Folder, project: &ProjectId, listing: &Listing) -> Vec<u8> {
    let (volume, root) = folder.identity();
    let mut bytes = Vec::with_capacity(128 + listing.entries.len() * 160);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(project);
    bytes.extend_from_slice(&volume.to_le_bytes());
    bytes.extend_from_slice(&root.to_le_bytes());
    bytes.extend_from_slice(&folder.boot_time().to_le_bytes());
    bytes.extend_from_slice(&now().to_le_bytes());
    bytes.extend_from_slice(&listing.tree.0);
    for entry in &listing.entries {
        pack_entry(&mut bytes, entry);
    }

    let digest = sha256(&[&bytes]);
    bytes.extend_from_slice(&digest);
    bytes
}

fn pack_entry(bytes: &mut Vec<u8>, entry: &Entry) {
    let known = entry
        .file
        .filter(|file| file.is_settled)
        .and_then(|file| Some((file, file.content?)));
    if entry.head.is_none() && known.is_none() {
        return;
    }

    let Ok(length) = u16::try_from(entry.path.as_bytes().len()) else {
        return;
    };
    let mut flags = 0;
    let mut is_same = false;
    if entry.head.is_some() {
        flags |= HAS_HEAD;
    }

    if let Some((file, content)) = known {
        is_same = entry.head == Some(content);
        flags |= HAS_FILE;
        flags |= if is_same { IS_SAME } else { 0 };
        flags |= if file.is_linked { IS_LINKED } else { 0 };
    }

    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.push(flags);
    bytes.extend_from_slice(entry.path.as_bytes());
    if let Some(head) = &entry.head {
        pack_ref(bytes, head);
    }

    if let Some((file, content)) = known {
        for number in [
            file.stat.size,
            file.stat.write_time as u64,
            file.stat.change_time as u64,
            file.stat.file_id,
        ] {
            bytes.extend_from_slice(&number.to_le_bytes());
        }

        if !is_same {
            pack_ref(bytes, &content);
        }
    }
}

fn pack_ref(bytes: &mut Vec<u8>, reference: &Ref) {
    bytes.push(reference.kind as u8);
    bytes.extend_from_slice(&reference.size.to_le_bytes());
    bytes.extend_from_slice(&reference.id.0);
}

struct Unpacker<'a> {
    rest: &'a [u8],
}

impl<'a> Unpacker<'a> {
    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.bytes(N)?.try_into().ok()
    }

    fn number(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn reference(&mut self) -> Option<Ref> {
        let kind = match self.array::<1>()?[0] {
            1 => RefKind::Blob,
            2 => RefKind::Chunks,
            _ => return None,
        };
        Some(Ref {
            kind,
            size: self.number()?,
            id: Id(self.array()?),
        })
    }

    fn entry(&mut self, suspicious_since: i64) -> Option<Entry> {
        let length = u16::from_le_bytes(self.array()?);
        let flags = self.array::<1>()?[0];
        let path = WPath::from_bytes(self.bytes(length as usize)?.to_vec())?;
        let mut head = None;
        if flags & HAS_HEAD != 0 {
            head = Some(self.reference()?);
        }

        let mut file = None;
        if flags & HAS_FILE != 0 {
            let stat = Stat {
                size: self.number()?,
                write_time: self.number()? as i64,
                change_time: self.number()? as i64,
                file_id: self.number()?,
            };
            let content = if flags & IS_SAME != 0 {
                head?
            } else {
                self.reference()?
            };
            file = (stat.last_change() < suspicious_since).then_some(WorkFile {
                stat,
                attributes: 0,
                content: Some(content),
                is_settled: true,
                is_linked: flags & IS_LINKED != 0,
                is_remembered: true,
            });
        }

        Some(Entry { path, head, file })
    }
}

pub fn load_cache(folder: &Folder, project: &ProjectId, path: &Path) -> Option<Listing> {
    let bytes = std::fs::read(path).ok()?;
    let (body, digest) = bytes.split_at_checked(bytes.len().checked_sub(DIGEST)?)?;
    if sha256(&[body]) != digest {
        return None;
    }

    let mut unpacker = Unpacker { rest: body };
    let is_ours = unpacker.array()? == *MAGIC && unpacker.array()? == *project;
    let volume = u32::from_le_bytes(unpacker.array()?);
    let root = unpacker.number()?;
    if !is_ours || (volume, root) != folder.identity() {
        return None;
    }

    let boot_time = unpacker.number()? as i64;
    let saved_at = unpacker.number()? as i64;
    let suspicious_since = if boot_time == folder.boot_time() {
        i64::MAX
    } else {
        saved_at.saturating_sub(UNFLUSHED_WINDOW)
    };
    let tree = Id(unpacker.array()?);
    let mut entries = Vec::with_capacity(unpacker.rest.len() / 120);
    while !unpacker.rest.is_empty() {
        entries.push(unpacker.entry(suspicious_since)?);
    }

    Some(Listing { tree, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("sm-cache-{}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PROJECT: ProjectId = [7; 16];

    fn reference(seed: u8) -> Ref {
        Ref {
            kind: RefKind::Blob,
            size: seed as u64,
            id: Id([seed; 32]),
        }
    }

    fn entry(name: &str, head: Option<u8>, content: Option<u8>, last_change: i64) -> Entry {
        Entry {
            path: WPath::from_bytes(name.into()).unwrap(),
            head: head.map(reference),
            file: content.map(|seed| WorkFile {
                stat: Stat {
                    size: 1,
                    write_time: last_change - 5,
                    change_time: last_change,
                    file_id: 3,
                },
                attributes: 0,
                content: Some(reference(seed)),
                is_settled: true,
                is_linked: seed == 9,
                is_remembered: true,
            }),
        }
    }

    fn sample() -> Listing {
        Listing {
            tree: Id([1; 32]),
            entries: vec![
                entry("a", Some(1), Some(1), 100),
                entry("b/가", Some(1), Some(2), now()),
                entry("c", Some(1), None, 0),
                entry("d", None, Some(9), 100),
            ],
        }
    }

    #[test]
    fn a_listing_survives_and_damage_is_noticed() {
        let dir = TempDir::new();
        let folder = Folder::open(&dir.0).unwrap();
        let path = dir.0.join("cache");
        let sample = sample();
        let bytes = pack_cache(&folder, &PROJECT, &sample);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(load_cache(&folder, &PROJECT, &path), Some(sample.clone()));
        assert_eq!(load_cache(&folder, &[8; 16], &path), None);
        for position in 0..bytes.len() {
            let mut broken = bytes.clone();
            broken[position] ^= 1;
            fs::write(&path, &broken).unwrap();
            assert_eq!(load_cache(&folder, &PROJECT, &path), None);
        }

        let mut before_boot = bytes[..bytes.len() - DIGEST].to_vec();
        before_boot[36..44].copy_from_slice(&1i64.to_le_bytes());
        let digest = sha256(&[&before_boot]);
        before_boot.extend_from_slice(&digest);
        fs::write(&path, &before_boot).unwrap();
        let mut expected = sample;
        expected.entries[1].file = None;
        assert_eq!(load_cache(&folder, &PROJECT, &path), Some(expected));
    }
}
