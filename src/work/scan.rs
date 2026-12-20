use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use super::folder::{Folder, KEPT_ATTRIBUTES, is_reserved_name};
use super::listing::Stat;
use super::read::{HELD_BY_OTHERS, Unreadable, is_gone, is_held_by_others};
use crate::store::thread_count;
use crate::text::ignore::{IgnoreSet, Verdict};
use crate::win::{self, DirBuffer, DirEntry};
use crate::wpath::{self, WPath};
use crate::{Error, Result};

const MOST_THREADS: usize = 12;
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
    pub files: Vec<ScannedFile>,
    pub links: Vec<WPath>,
    pub unreadable: Vec<Unreadable>,
}

pub struct TrackedNames<'a> {
    list: Box<dyn Fn() -> Vec<Vec<u16>> + Sync + 'a>,
    folded: OnceLock<Vec<Vec<u16>>>,
}

impl<'a> TrackedNames<'a> {
    pub fn new(list: impl Fn() -> Vec<Vec<u16>> + Sync + 'a) -> Self {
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

struct Job {
    dir: WPath,
    path: PathBuf,
    rules: Arc<IgnoreSet>,
    is_ignored: bool,
}

struct Queue {
    jobs: Vec<Job>,
    running: usize,
    failure: Option<Error>,
}

struct Walk<'a> {
    tracked: &'a TrackedNames<'a>,
    queue: Mutex<Queue>,
    changed: Condvar,
}

pub fn scan(folder: &Folder, tracked: &TrackedNames) -> Result<Scan> {
    let walk = Walk {
        tracked,
        queue: Mutex::new(Queue {
            jobs: vec![Job {
                dir: WPath::root(),
                path: folder.root().to_path_buf(),
                rules: Arc::new(IgnoreSet::new()),
                is_ignored: false,
            }],
            running: 0,
            failure: None,
        }),
        changed: Condvar::new(),
    };
    let threads = thread_count().min(MOST_THREADS);
    let parts: Vec<Scan> = std::thread::scope(|scope| {
        let workers: Vec<_> = (1..threads).map(|_| scope.spawn(|| walk.work())).collect();
        let mut parts = vec![walk.work()];
        for worker in workers {
            match worker.join() {
                Ok(part) => parts.push(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }

        parts
    });

    let queue = walk
        .queue
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(error) = queue.failure {
        return Err(error);
    }

    let mut whole = Scan::default();
    for mut part in parts {
        whole.files.append(&mut part.files);
        whole.links.append(&mut part.links);
        whole.unreadable.append(&mut part.unreadable);
    }

    whole
        .files
        .sort_unstable_by(|left, right| left.path.cmp(&right.path));
    whole.links.sort_unstable();
    whole
        .unreadable
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(whole)
}

impl Walk<'_> {
    fn work(&self) -> Scan {
        let mut found = Scan::default();
        let mut buffer = DirBuffer::new();
        let mut inner = Vec::new();
        while let Some(job) = self.next_job() {
            let visited = self.visit(&job, &mut buffer, &mut found, &mut inner);
            self.finish_job(&mut inner, visited.err());
        }

        found
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_job(&self) -> Option<Job> {
        let mut queue = self.lock();
        loop {
            if queue.failure.is_some() {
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
        found: &mut Scan,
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
                if !is_ignored || self.tracked.has_inside(&path) {
                    inner.push(Job {
                        path: child(&job.path, &entry.name),
                        dir: path,
                        rules: rules.clone(),
                        is_ignored,
                    });
                }
            } else if !is_ignored || self.tracked.contains(&path) {
                if is_link {
                    found.links.push(path);
                } else {
                    found.files.push(ScannedFile {
                        path,
                        stat: Stat {
                            size: entry.size,
                            write_time: entry.write_time,
                            change_time: entry.change_time,
                            file_id: entry.file_id,
                        },
                        attributes: entry.attributes & KEPT_ATTRIBUTES,
                    });
                }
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
