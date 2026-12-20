use super::cache::load_cache;
use super::folder::{Folder, now};
use super::listing::{Entry, Listing, WorkFile};
use super::read::{Digest, Opened, Unreadable, describe, is_gone, read_stable};
use super::scan::{Scan, ScannedFile, TrackedNames, scan};
use super::trees::list_files;
use crate::store::{Id, Store, compute_ref, parallel_map};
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

impl Survey {
    pub fn take(folder: &Folder, store: &Store, tree: Id, also_tracked: &[Id]) -> Result<Self> {
        let cached = load_cache(folder, store.project(), &store.cache_path());
        let mut has_news = cached.as_ref().is_none_or(|listing| listing.tree != tree);
        let mut listing = cached.unwrap_or_else(Listing::empty);
        listing.move_to(store, tree)?;
        let mut others = Vec::new();
        for &other in also_tracked.iter().filter(|other| !other.is_none()) {
            others.append(&mut list_files(store, other)?);
        }

        let tracked = TrackedNames::new(|| {
            let heads = listing.entries.iter().filter(|entry| entry.head.is_some());
            let others = others.iter().map(|(path, _)| path.fold());
            heads.map(|entry| entry.path.fold()).chain(others).collect()
        });
        let found = scan(folder, &tracked)?;
        drop(tracked);

        let known_files = listing
            .entries
            .iter()
            .filter(|entry| entry.file.is_some())
            .count();
        let (entries, trusted) = join(folder, listing.entries, &found);
        has_news |= trusted != known_files;
        let mut survey = Self {
            listing: Listing { tree, entries },
            links: found.links,
            unreadable: found.unreadable,
            has_news,
        };
        survey.check_linked(folder)?;
        Ok(survey)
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
            }

            Ok(seen)
        })
    }

    pub fn compare_with_head(&mut self, folder: &Folder) -> Result<()> {
        let is_unknown = |entry: &Entry| {
            entry.head.is_some() && entry.file.is_some_and(|file| file.content.is_none())
        };
        self.look_at(is_unknown, |entry| {
            let Some(head) = entry.head else {
                return Ok(Look::Gone);
            };
            match look_through_handle(folder, &entry.path)? {
                Look::File(file) if file.stat.size == head.size => {
                    read_one(folder, &entry.path, &|reader| compute_ref(reader))
                }
                seen => Ok(seen),
            }
        })
    }

    pub fn read_where(
        &mut self,
        folder: &Folder,
        digest: Digest,
        is_needed: impl Fn(&Entry) -> bool,
    ) -> Result<()> {
        self.look_at(
            |entry| entry.file.is_some() && is_needed(entry),
            |entry| read_one(folder, &entry.path, digest),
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

fn read_one(folder: &Folder, path: &WPath, digest: Digest) -> Result<Look> {
    Ok(match read_stable(folder, path, digest)? {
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
    let mut joined = Vec::with_capacity(known.len().max(found.files.len()));
    let mut files = found.files.iter().peekable();
    let mut trusted = 0;
    let unknown = |file: &ScannedFile, content| WorkFile {
        stat: file.stat,
        attributes: file.attributes,
        content,
        is_settled: false,
        is_linked: false,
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
