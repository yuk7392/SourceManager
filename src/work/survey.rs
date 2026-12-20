use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::background::Background;
use super::cache::load_cache;
use super::folder::{Folder, now};
use super::listing::{Entry, Listing, WorkFile};
use super::read::{Digest, Opened, PATIENCE, Unreadable, describe, is_gone, read_stable_within};
use super::scan::{Scan, ScannedFile, Scanning, TrackedNames};
use super::trees::list_files;
use crate::store::{Id, Location, Store, compute_ref, parallel_map};
use crate::win;
use crate::wpath::WPath;
use crate::{Error, Result};

pub struct Survey {
    pub listing: Listing,
    pub links: Vec<WPath>,
    pub unreadable: Vec<Unreadable>,
    has_news: bool,
}

enum Look {
    Gone,
    File(WorkFile),
    Closed(Unreadable),
}

struct Known {
    listing: Listing,
    has_news: bool,
}

pub struct Surveying {
    folder: Folder,
    scanning: Scanning,
    remembering: Background<Option<Known>>,
}

impl Surveying {
    pub fn start(folder: &Folder, location: &Location) -> Self {
        let scanning = Scanning::start(folder);
        let (seen, project, path) = (folder.clone(), *location.project(), location.cache_path());
        Self {
            folder: folder.clone(),
            scanning,
            remembering: Background::start(move |is_unwanted| {
                let listing = load_cache(&seen, &project, &path)?;
                Some(read_unknown(&seen, listing, is_unwanted))
            }),
        }
    }

    pub fn finish(self, store: &Store, tree: Id, also_tracked: &[Id]) -> Result<Survey> {
        let folder = &self.folder;
        let known = self.remembering.finish();
        let mut has_news = known
            .as_ref()
            .is_none_or(|known| known.has_news || known.listing.tree != tree);
        let mut listing = known.map_or_else(Listing::empty, |known| known.listing);
        listing.move_to(store, tree)?;
        let mut others = Vec::new();
        for &other in also_tracked.iter().filter(|other| !other.is_none()) {
            others.append(&mut list_files(store, other)?);
        }

        let heads = listing.entries.iter().filter(|entry| entry.head.is_some());
        let others = others.iter().map(|(path, _)| path);
        let tracked = TrackedNames::new(heads.map(|entry| &entry.path).chain(others));
        let found = self.scanning.finish(&tracked)?;

        let known_files = listing
            .entries
            .iter()
            .filter(|entry| entry.file.is_some())
            .count();
        let (entries, trusted) = join(folder, listing.entries, &found);
        has_news |= trusted != known_files;
        let mut survey = Survey {
            listing: Listing { tree, entries },
            links: found.links,
            unreadable: found.unreadable,
            has_news,
        };
        survey.check_linked(folder)?;
        Ok(survey)
    }
}

fn read_unknown(folder: &Folder, mut listing: Listing, is_unwanted: &AtomicBool) -> Known {
    let mut has_news = false;
    if folder.tracks_change_time() {
        let entries = &listing.entries;
        let unknown: Vec<usize> = (0..entries.len())
            .filter(|&index| entries[index].head.is_some() && entries[index].file.is_none())
            .collect();
        let looks = parallel_map(&unknown, |&index| {
            let is_wanted = !is_unwanted.load(Ordering::Relaxed);
            is_wanted.then(|| compare(folder, &entries[index], Duration::ZERO))
        });
        for (index, look) in unknown.into_iter().zip(looks) {
            if let Some(Ok(Look::File(file))) = look
                && file.content.is_some()
            {
                listing.entries[index].file = Some(file);
                has_news = true;
            }
        }
    }

    Known { listing, has_news }
}

impl Survey {
    pub fn take(folder: &Folder, store: &Store, tree: Id, also_tracked: &[Id]) -> Result<Self> {
        Surveying::start(folder, &store.location()).finish(store, tree, also_tracked)
    }

    pub fn has_news(&self) -> bool {
        self.has_news
    }

    fn check_linked(&mut self, folder: &Folder) -> Result<()> {
        let is_linked = |entry: &Entry| {
            entry
                .file
                .is_some_and(|file| file.is_linked && file.content.is_some())
        };
        self.look_at(is_linked, |entry| {
            let mut seen = look_through_handle(folder, &entry.path)?;
            if let (Look::File(file), Some(cached)) = (&mut seen, entry.file)
                && file.stat == cached.stat
            {
                file.content = cached.content;
                file.is_settled = cached.is_settled;
                file.is_remembered = cached.is_remembered;
            }

            Ok(seen)
        })
    }

    pub fn compare_with_head(&mut self, folder: &Folder) -> Result<()> {
        let is_unknown = |entry: &Entry| {
            entry.head.is_some() && entry.file.is_some_and(|file| file.content.is_none())
        };
        self.look_at(is_unknown, |entry| compare(folder, entry, PATIENCE))
    }

    pub fn read_where(
        &mut self,
        folder: &Folder,
        digest: Digest,
        is_needed: impl Fn(&Entry) -> bool,
    ) -> Result<()> {
        self.look_at(
            |entry| entry.file.is_some() && is_needed(entry),
            |entry| read_one(folder, &entry.path, PATIENCE, digest),
        )
    }

    fn look_at(
        &mut self,
        is_wanted: impl Fn(&Entry) -> bool,
        look: impl Fn(&Entry) -> Result<Look> + Sync,
    ) -> Result<()> {
        let wanted: Vec<usize> = (0..self.listing.entries.len())
            .filter(|&index| is_wanted(&self.listing.entries[index]))
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }

        let entries = &self.listing.entries;
        let looks = parallel_map(&wanted, |&index| look(&entries[index]));
        let mut is_any_gone = false;
        for (index, look) in wanted.into_iter().zip(looks) {
            let entry = &mut self.listing.entries[index];
            match look? {
                Look::Gone => {
                    entry.file = None;
                    is_any_gone = true;
                }
                Look::File(file) => {
                    self.has_news |= file.content.is_some() && entry.content().is_none();
                    entry.file = Some(file);
                }
                Look::Closed(closed) => {
                    let mut known = self.unreadable.iter();
                    if !known.any(|unreadable| unreadable.path == closed.path) {
                        self.unreadable.push(closed);
                    }
                }
            }
        }

        if is_any_gone {
            self.listing
                .entries
                .retain(|entry| entry.head.is_some() || entry.file.is_some());
        }

        Ok(())
    }
}

fn compare(folder: &Folder, entry: &Entry, patience: Duration) -> Result<Look> {
    let Some(head) = entry.head else {
        return Ok(Look::Gone);
    };
    match look_through_handle(folder, &entry.path)? {
        Look::File(file) if file.stat.size == head.size => {
            let digest = |reader: &mut dyn Read| compute_ref(reader);
            read_one(folder, &entry.path, patience, &digest)
        }
        seen => Ok(seen),
    }
}

fn read_one(folder: &Folder, path: &WPath, patience: Duration, digest: Digest) -> Result<Look> {
    Ok(match read_stable_within(patience, folder, path, digest)? {
        Ok(Opened::Gone) => Look::Gone,
        Ok(Opened::File(file)) => Look::File(file),
        Err(unreadable) => Look::Closed(unreadable),
    })
}

fn look_through_handle(folder: &Folder, path: &WPath) -> Result<Look> {
    let full_path = folder.path(path);
    let seen_at = now();
    let info = win::open_for_info(&full_path).and_then(|file| win::file_info(&file));
    match info {
        Ok(info) if info.is_dir() => Ok(Look::Gone),
        Ok(info) => Ok(Look::File(describe(folder, &info, None, seen_at))),
        Err(error) if is_gone(&error) => Ok(Look::Gone),
        Err(error) if super::read::is_held_by_others(&error) => Ok(Look::Closed(Unreadable {
            path: path.clone(),
            reason: crate::error::describe_io(&error),
        })),
        Err(error) => Err(Error::at_path(&full_path, &error)),
    }
}

fn join(folder: &Folder, known: Vec<Entry>, found: &Scan) -> (Vec<Entry>, usize) {
    let files = found.sorted_files();
    let mut joined = Vec::with_capacity(known.len().max(files.len()));
    let mut files = files.into_iter().peekable();
    let mut trusted = 0;
    let unknown = |file: &ScannedFile, content| WorkFile {
        stat: file.stat,
        attributes: file.attributes,
        content,
        is_settled: false,
        is_linked: false,
        is_remembered: false,
    };
    let added = |file: &ScannedFile| Entry {
        path: file.path.clone(),
        head: None,
        file: Some(unknown(file, None)),
    };

    for mut entry in known {
        while let Some(file) = files.next_if(|file| file.path < entry.path) {
            joined.push(added(file));
        }

        match files.next_if(|file| file.path == entry.path) {
            Some(file) => {
                let cached = entry.file.filter(|cached| {
                    folder.tracks_change_time() && (cached.is_linked || cached.stat == file.stat)
                });
                trusted += cached.is_some() as usize;
                entry.file = Some(match cached {
                    Some(cached) => WorkFile {
                        attributes: file.attributes,
                        ..cached
                    },
                    None => unknown(file, None),
                });
                joined.push(entry);
            }
            None if is_hidden_from_us(&entry.path, &found.unreadable) => {
                entry.file = entry.head.map(|head| WorkFile {
                    stat: super::listing::Stat {
                        size: head.size,
                        write_time: 0,
                        change_time: 0,
                        file_id: 0,
                    },
                    attributes: 0,
                    content: Some(head),
                    is_settled: false,
                    is_linked: false,
                    is_remembered: false,
                });
                joined.push(entry);
            }
            None if entry.head.is_some() => {
                entry.file = None;
                joined.push(entry);
            }
            None => {}
        }
    }

    joined.extend(files.map(added));
    (joined, trusted)
}

fn is_hidden_from_us(path: &WPath, unreadable: &[Unreadable]) -> bool {
    unreadable.iter().any(|dir| path.is_inside(&dir.path))
}
