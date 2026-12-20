use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::Scope;
use std::time::Duration;

use super::background::Background;
use super::folder::{Folder, KEPT_ATTRIBUTES, is_reserved_name};
use super::listing::Stat;
use super::read::{HELD_BY_OTHERS, Unreadable, is_gone, is_held_by_others};
use crate::store::thread_count_within;
use crate::text::ignore::{IgnoreSet, Verdict};
use crate::win::{self, DirBuffer, DirEntry};
use crate::wpath::{self, WPath};
use crate::{Error, Result};

const MOST_THREADS: usize = 24;
const PATIENCE: Duration = Duration::from_millis(300);

pub const IGNORE_FILES: [&[u8]; 2] = [b".gitignore", b".smignore"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    pub path: WPath,
    pub stat: Stat,
    pub attributes: u32,
}

#[derive(Debug, Default)]
pub struct Scan {
    files_by_worker: Vec<Vec<ScannedFile>>,
    pub links: Vec<WPath>,
    pub unreadable: Vec<Unreadable>,
}

impl Scan {
    pub fn sorted_files(&self) -> Vec<&ScannedFile> {
        let mut files: Vec<&ScannedFile> = self.files_by_worker.iter().flatten().collect();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        files
    }
}

#[derive(Default)]
struct Ignored {
    files: Vec<ScannedFile>,
    links: Vec<WPath>,
    dirs: Vec<Job>,
}

#[derive(Default)]
struct Found {
    files: Vec<ScannedFile>,
    links: Vec<WPath>,
    unreadable: Vec<Unreadable>,
    ignored: Ignored,
}

pub struct TrackedNames<'a> {
    list: Box<dyn Fn() -> Vec<Vec<u16>> + 'a>,
    folded: OnceLock<Vec<Vec<u16>>>,
}

impl<'a> TrackedNames<'a> {
    pub fn new(list: impl Fn() -> Vec<Vec<u16>> + 'a) -> Self {
        Self {
            list: Box::new(list),
            folded: OnceLock::new(),
        }
    }

    fn folded(&self) -> &[Vec<u16>] {
        self.folded.get_or_init(|| {
            let mut names = (self.list)();
            names.sort_unstable();
            names
        })
    }

    fn contains(&self, path: &WPath) -> bool {
        self.folded().binary_search(&path.fold()).is_ok()
    }

    fn has_inside(&self, dir: &WPath) -> bool {
        let mut prefix = dir.fold();
        prefix.push(wpath::SEPARATOR as u16);
        let names = self.folded();
        let first = names.partition_point(|name| *name < prefix);
        names
            .get(first)
            .is_some_and(|name| name.starts_with(&prefix))
    }
}

pub fn is_link(attributes: u32, reparse_tag: u32) -> bool {
    const NAME_SURROGATE: u32 = 0x2000_0000;
    const SOCKETS_AND_DEVICES: std::ops::RangeInclusive<u32> = 0x8000_0023..=0x8000_0026;
    attributes & win::ATTRIBUTE_REPARSE_POINT != 0
        && (reparse_tag & NAME_SURROGATE != 0 || SOCKETS_AND_DEVICES.contains(&reparse_tag))
}

pub fn stat_in(entry: &DirEntry) -> Stat {
    Stat {
        size: entry.size,
        write_time: entry.write_time,
        change_time: entry.change_time,
        file_id: entry.file_id,
    }
}

struct Job {
    dir: WPath,
    path: PathBuf,
    rules: Arc<IgnoreSet>,
    is_ignored: bool,
}

struct Queue {
    jobs: Vec<Job>,
    running: usize,
    spare_threads: usize,
    parts: Vec<Found>,
    failure: Option<Error>,
}

struct Walk<'a> {
    is_unwanted: &'a AtomicBool,
    queue: Mutex<Queue>,
    changed: Condvar,
}

pub struct Scanning {
    walker: Background<Result<Vec<Found>>>,
}

impl Scanning {
    pub fn start(folder: &Folder) -> Self {
        let top = Job {
            dir: WPath::root(),
            path: folder.root().to_path_buf(),
            rules: Arc::new(IgnoreSet::new()),
            is_ignored: false,
        };
        Self {
            walker: Background::start(move |is_unwanted| walk(vec![top], is_unwanted)),
        }
    }

    pub fn finish(self, tracked: &TrackedNames) -> Result<Scan> {
        let mut parts = self.walker.finish().unwrap_or(Ok(Vec::new()))?;
        let mut whole = Scan::default();
        loop {
            let mut dirs = Vec::new();
            for mut part in parts {
                whole.links.append(&mut part.links);
                whole.unreadable.append(&mut part.unreadable);
                let ignored = part.ignored;
                let files = ignored.files.into_iter();
                let kept = files.filter(|file| tracked.contains(&file.path)).collect();
                whole.files_by_worker.extend([part.files, kept]);
                let links = ignored.links.into_iter();
                whole
                    .links
                    .extend(links.filter(|link| tracked.contains(link)));
                let inner = ignored.dirs.into_iter();
                dirs.extend(inner.filter(|job| tracked.has_inside(&job.dir)));
            }

            if dirs.is_empty() {
                break;
            }

            parts = walk(dirs, &AtomicBool::new(false))?;
        }

        whole.links.sort_unstable();
        whole
            .unreadable
            .sort_by(|left, right| left.path.cmp(&right.path));
        Ok(whole)
    }
}

fn walk(jobs: Vec<Job>, is_unwanted: &AtomicBool) -> Result<Vec<Found>> {
    let walk = Walk {
        is_unwanted,
        queue: Mutex::new(Queue {
            jobs,
            running: 0,
            spare_threads: thread_count_within(MOST_THREADS) - 1,
            parts: Vec::new(),
            failure: None,
        }),
        changed: Condvar::new(),
    };
    std::thread::scope(|scope| walk.work(scope));
    let queue = walk
        .queue
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    match queue.failure {
        Some(error) => Err(error),
        None => Ok(queue.parts),
    }
}

impl Walk<'_> {
    fn work<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>) {
        let mut found = Found::default();
        let mut buffer = DirBuffer::new();
        let mut inner = Vec::new();
        while let Some(job) = self.next_job() {
            if self.needs_another_thread() {
                scope.spawn(|| self.work(scope));
            }

            let visited = self.visit(&job, &mut buffer, &mut found, &mut inner);
            self.finish_job(&mut inner, visited.err());
        }

        found
            .files
            .sort_unstable_by(|left, right| left.path.cmp(&right.path));
        self.lock().parts.push(found);
    }

    fn needs_another_thread(&self) -> bool {
        let mut queue = self.lock();
        let is_needed = !queue.jobs.is_empty() && queue.spare_threads > 0;
        queue.spare_threads -= usize::from(is_needed);
        is_needed
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_job(&self) -> Option<Job> {
        let mut queue = self.lock();
        loop {
            if queue.failure.is_some() || self.is_unwanted.load(Ordering::Relaxed) {
                self.changed.notify_all();
                return None;
            }

            if let Some(job) = queue.jobs.pop() {
                queue.running += 1;
                return Some(job);
            }

            if queue.running == 0 {
                return None;
            }

            queue = self
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finish_job(&self, inner: &mut Vec<Job>, failure: Option<Error>) {
        let added = inner.len();
        let mut queue = self.lock();
        queue.running -= 1;
        queue.jobs.append(inner);
        if let Some(error) = failure {
            queue.failure.get_or_insert(error);
        }

        let is_over = queue.failure.is_some() || queue.running == 0 && queue.jobs.is_empty();
        drop(queue);
        if is_over || added > 2 {
            self.changed.notify_all();
        } else {
            for _ in 0..added {
                self.changed.notify_one();
            }
        }
    }

    fn visit(
        &self,
        job: &Job,
        buffer: &mut DirBuffer,
        found: &mut Found,
        inner: &mut Vec<Job>,
    ) -> Result<()> {
        let listed = win::retry_on(&HELD_BY_OTHERS, PATIENCE, || {
            win::list_dir(&job.path, buffer)
        });
        let entries = match listed {
            Ok(entries) => entries,
            Err(error) if is_gone(&error) && !job.dir.is_root() => return Ok(()),
            Err(error) if is_held_by_others(&error) && !job.dir.is_root() => {
                found.unreadable.push(Unreadable {
                    path: job.dir.clone(),
                    reason: crate::error::describe_io(&error),
                });
                return Ok(());
            }
            Err(error) => return Err(Error::at_path(&job.path, &error)),
        };

        let rules = if job.is_ignored {
            job.rules.clone()
        } else {
            add_rules(job, &entries)?
        };
        for entry in entries {
            if is_reserved_name(&entry.name) {
                continue;
            }

            let Some(path) = job.dir.join(&entry.name) else {
                return Err(Error::stopped(format!(
                    "저장할 수 없는 이름의 파일이 있습니다: {}/{}",
                    job.dir,
                    wpath::to_display(&entry.name)
                )));
            };
            let is_link = is_link(entry.attributes, entry.reparse_tag);
            let is_dir = entry.is_dir() && !is_link;
            let is_ignored =
                job.is_ignored || rules.check(path.as_bytes(), entry.is_dir()) == Verdict::Ignored;
            if is_dir {
                let jobs = if is_ignored {
                    &mut found.ignored.dirs
                } else {
                    &mut *inner
                };
                jobs.push(Job {
                    path: child(&job.path, &entry.name),
                    dir: path,
                    rules: rules.clone(),
                    is_ignored,
                });
                continue;
            }

            let (files, links) = if is_ignored {
                (&mut found.ignored.files, &mut found.ignored.links)
            } else {
                (&mut found.files, &mut found.links)
            };
            if is_link {
                links.push(path);
            } else {
                files.push(ScannedFile {
                    path,
                    stat: stat_in(&entry),
                    attributes: entry.attributes & KEPT_ATTRIBUTES,
                });
            }
        }

        Ok(())
    }
}

fn child(dir: &Path, name: &[u8]) -> PathBuf {
    let units = wpath::to_wide(name).unwrap_or_default();
    dir.join(OsString::from_wide(&units))
}

fn add_rules(job: &Job, entries: &[DirEntry]) -> Result<Arc<IgnoreSet>> {
    let mut rules = job.rules.clone();
    for wanted in IGNORE_FILES {
        let is_rule_file = |entry: &&DirEntry| {
            entry.name.eq_ignore_ascii_case(wanted)
                && !entry.is_dir()
                && !is_link(entry.attributes, entry.reparse_tag)
        };
        let Some(entry) = entries.iter().find(is_rule_file) else {
            continue;
        };
        let path = child(&job.path, &entry.name);
        match win::retry_on(&HELD_BY_OTHERS, PATIENCE, || std::fs::read(&path)) {
            Ok(content) => Arc::make_mut(&mut rules).push_file(job.dir.as_bytes(), &content),
            Err(error) if is_gone(&error) => {}
            Err(error) => return Err(Error::at_path(&path, &error)),
        }
    }

    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn a_walk_nobody_waits_for_ends() {
        let root = std::env::temp_dir().join(format!("sm-scan-{}", std::process::id()));
        let chain: PathBuf = (0..30).map(|_| "in").collect();
        fs::create_dir_all(root.join(chain)).unwrap();
        for number in 0..8 {
            fs::create_dir(root.join(number.to_string())).unwrap();
        }

        let folder = Folder::open(&root).unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for turn in 0..3000 {
                let scanning = Scanning::start(&folder);
                let wanted_for = Duration::from_micros(turn % 1000);
                let started = Instant::now();
                while started.elapsed() < wanted_for {
                    std::hint::spin_loop();
                }

                drop(scanning);
            }

            let _ = sender.send(());
        });
        let ended = receiver.recv_timeout(Duration::from_secs(60));
        let _ = fs::remove_dir_all(&root);
        assert!(ended.is_ok());
    }
}
