use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::message;
use super::object::{ChunkList, Id, Kind, Object, Ref, RefKind};
use crate::codec::chunker::{Chunker, MAX_CHUNK};
use crate::{Error, Result};

const INLINE_LIMIT: usize = 4 * 1024 * 1024;
const READ_SIZE: usize = 1024 * 1024;
const MOST_THREADS: usize = 16;
const MOST_READERS: usize = 8;
const INLINE_CHUNKS: usize = 3;

pub type Put<'a> = &'a (dyn Fn(Kind, &[u8]) -> Result<Id> + Sync);

pub fn thread_count() -> usize {
    thread_count_within(MOST_THREADS)
}

pub fn thread_count_within(most: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(2, most)
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn parallel_map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    parallel_map_within(MOST_THREADS, items, work)
}

pub fn parallel_map_within<T: Sync, R: Send>(
    most_threads: usize,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let threads = thread_count_within(most_threads).min(items.len());
    if threads < 2 {
        return items.iter().map(work).collect();
    }

    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        while let Some((index, item)) = {
            let index = next.fetch_add(1, Ordering::Relaxed);
            items.get(index).map(|item| (index, item))
        } {
            done.push((index, work(item)));
        }
        done
    };
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
        workers
            .into_iter()
            .flat_map(|worker| match worker.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

pub fn compute_ref(reader: &mut dyn Read) -> Result<Ref> {
    split(reader, &|kind, payload| Ok(Id::of(kind, payload)))
}

pub fn split(reader: &mut dyn Read, put: Put) -> Result<Ref> {
    static LARGE_FILE: Mutex<()> = Mutex::new(());

    let mut front = Vec::new();
    reader.take(INLINE_LIMIT as u64).read_to_end(&mut front)?;
    let chunks = if front.len() < INLINE_LIMIT {
        split_inline(&front, put)?
    } else {
        let _one_at_a_time = lock(&LARGE_FILE);
        split_in_parallel(front, reader, put)?
    };

    if let [(id, length)] = chunks[..] {
        return Ok(Ref {
            kind: RefKind::Blob,
            size: length as u64,
            id,
        });
    }

    let size = chunks.iter().map(|&(_, length)| length as u64).sum();
    let list = ChunkList { size, chunks };
    Ok(Ref {
        kind: RefKind::Chunks,
        size,
        id: put(Kind::Chunks, &list.encode()?)?,
    })
}

fn split_inline(bytes: &[u8], put: Put) -> Result<Vec<(Id, u32)>> {
    let mut chunker = Chunker::new();
    let mut chunks = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() || chunks.is_empty() {
        let length = chunker.feed(rest).unwrap_or(rest.len());
        let (chunk, following) = rest.split_at(length);
        chunks.push((put(Kind::Blob, chunk)?, length as u32));
        rest = following;
    }

    Ok(chunks)
}

fn split_in_parallel(front: Vec<u8>, reader: &mut dyn Read, put: Put) -> Result<Vec<(Id, u32)>> {
    let threads = thread_count();
    let (sender, receiver) = sync_channel::<(usize, Vec<u8>)>(threads);
    let receiver = Mutex::new(receiver);
    let chunks = Mutex::new(Vec::new());
    let failure = Mutex::new(None);
    let has_failed = AtomicBool::new(false);

    let work = || {
        loop {
            let received = lock(&receiver).recv();
            let Ok((index, chunk)) = received else { return };
            if has_failed.load(Ordering::Relaxed) {
                continue;
            }

            match put(Kind::Blob, &chunk) {
                Ok(id) => lock(&chunks).push((index, (id, chunk.len() as u32))),
                Err(error) => {
                    has_failed.store(true, Ordering::Relaxed);
                    lock(&failure).get_or_insert(error);
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(work);
        }

        let mut count = 0;
        let cut = cut_chunks(front, reader, |chunk| {
            let is_sent = sender.send((count, chunk)).is_ok();
            count += 1;
            is_sent && !has_failed.load(Ordering::Relaxed)
        });
        drop(sender);
        cut
    })?;

    if let Some(error) = lock(&failure).take() {
        return Err(error);
    }

    let mut chunks = std::mem::take(&mut *lock(&chunks));
    chunks.sort_unstable_by_key(|(index, _)| *index);
    Ok(chunks.into_iter().map(|(_, chunk)| chunk).collect())
}

fn cut_chunks(
    front: Vec<u8>,
    reader: &mut dyn Read,
    mut emit: impl FnMut(Vec<u8>) -> bool,
) -> Result<()> {
    let mut chunker = Chunker::new();
    let mut chunk = Vec::with_capacity(MAX_CHUNK);
    let mut buffer = front;
    let mut filled = buffer.len();
    while filled > 0 {
        let mut rest = &buffer[..filled];
        while let Some(length) = chunker.feed(rest) {
            chunk.extend_from_slice(&rest[..length]);
            rest = &rest[length..];
            let next = Vec::with_capacity(MAX_CHUNK);
            if !emit(std::mem::replace(&mut chunk, next)) {
                return Ok(());
            }
        }

        chunk.extend_from_slice(rest);

        if buffer.len() != READ_SIZE {
            buffer = vec![0; READ_SIZE];
        }

        filled = read_some(reader, &mut buffer)?;
    }

    if !chunk.is_empty() {
        emit(chunk);
    }

    Ok(())
}

fn read_some(reader: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            finished => return finished,
        }
    }
}

struct Progress {
    next: usize,
    delivered: usize,
    is_stopped: bool,
    ready: BTreeMap<usize, Result<Vec<u8>>>,
}

struct StopOnDrop<'a> {
    progress: &'a Mutex<Progress>,
    changed: &'a Condvar,
}

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        lock(self.progress).is_stopped = true;
        self.changed.notify_all();
    }
}

pub fn deliver_in_order(
    list: &ChunkList,
    read: impl Fn(&Id, u32) -> Result<Vec<u8>> + Sync,
    sink: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    if list.chunks.len() <= INLINE_CHUNKS {
        return list
            .chunks
            .iter()
            .try_for_each(|(id, length)| sink(&read(id, *length)?));
    }

    let threads = thread_count().min(MOST_READERS).min(list.chunks.len());
    let ahead = threads * 2;
    let changed = Condvar::new();
    let progress = Mutex::new(Progress {
        next: 0,
        delivered: 0,
        is_stopped: false,
        ready: BTreeMap::new(),
    });
    let wait = |guard| changed.wait(guard).unwrap_or_else(PoisonError::into_inner);

    let work = || {
        loop {
            let mut state = lock(&progress);
            while !state.is_stopped && state.next >= state.delivered + ahead {
                state = wait(state);
            }

            let Some((id, length)) = list.chunks.get(state.next).filter(|_| !state.is_stopped)
            else {
                return;
            };
            let index = state.next;
            state.next += 1;
            drop(state);

            let bytes = read(id, *length);
            lock(&progress).ready.insert(index, bytes);
            changed.notify_all();
        }
    };
    let mut deliver = || {
        for index in 0..list.chunks.len() {
            let mut state = lock(&progress);
            let bytes = loop {
                if let Some(bytes) = state.ready.remove(&index) {
                    break bytes;
                }

                state = wait(state);
            };
            state.delivered = index + 1;
            drop(state);
            changed.notify_all();
            sink(&bytes?)?;
        }

        Ok(())
    };
    std::thread::scope(|scope| {
        let _stop = StopOnDrop {
            progress: &progress,
            changed: &changed,
        };
        for _ in 0..threads {
            scope.spawn(work);
        }

        deliver()
    })
}

pub fn not_a_file() -> Error {
    message::internal("폴더를 파일로 읽음")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Trickle<'a> {
        rest: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.rest.len().min(buffer.len()).min(self.step);
            buffer[..count].copy_from_slice(&self.rest[..count]);
            self.rest = &self.rest[count..];
            Ok(count)
        }
    }

    fn noise(length: usize) -> Vec<u8> {
        let mut seed = length as u64;
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                (seed >> 56) as u8
            })
            .collect()
    }

    #[test]
    fn the_same_bytes_always_give_the_same_reference() {
        let sizes = [
            0,
            1,
            65_535,
            65_536,
            65_537,
            300_000,
            INLINE_LIMIT - 1,
            INLINE_LIMIT,
            INLINE_LIMIT + 1,
            9_000_000,
        ];
        for size in sizes {
            let bytes = noise(size);
            let whole = compute_ref(&mut bytes.as_slice()).unwrap();
            let inline = split_inline(&bytes, &|kind, payload| Ok(Id::of(kind, payload))).unwrap();
            let expected = ChunkList {
                size: size as u64,
                chunks: inline,
            };
            assert_eq!(whole.size, size as u64);
            if expected.chunks.len() == 1 {
                assert_eq!(whole.kind, RefKind::Blob);
                assert_eq!(whole.id, Id::of(Kind::Blob, &bytes));
            } else {
                assert_eq!(whole.kind, RefKind::Chunks);
                let payload = expected.encode().unwrap();
                assert_eq!(whole.id, Id::of(Kind::Chunks, &payload));
                assert!(ChunkList::decode(&payload).is_ok());
            }

            let mut trickle = Trickle {
                rest: &bytes,
                step: 70_001,
            };
            assert_eq!(compute_ref(&mut trickle).unwrap(), whole);
            assert!(size > 65_536 || whole.kind == RefKind::Blob);
        }
    }

    #[test]
    fn errors_stop_both_directions() {
        let bytes = noise(20_000_000);
        let failing = split(&mut bytes.as_slice(), &|_, _| Err(Error::stopped("no")));
        assert_eq!(failing.unwrap_err().message, "no");

        let kept = Mutex::new(HashMap::new());
        let reference = split(&mut bytes.as_slice(), &|kind, payload| {
            let id = Id::of(kind, payload);
            lock(&kept).insert(id, payload.to_vec());
            Ok(id)
        })
        .unwrap();
        let kept = kept.into_inner().unwrap();
        let list = ChunkList::decode(&kept[&reference.id]).unwrap();
        let mut restored = Vec::new();
        deliver_in_order(&list, |id, _| Ok(kept[id].clone()), &mut |part| {
            restored.extend_from_slice(part);
            Ok(())
        })
        .unwrap();
        assert!(restored == bytes);

        let unreadable = deliver_in_order(
            &list,
            |id, _| {
                if *id == list.chunks[5].0 {
                    Err(Error::damaged("bad"))
                } else {
                    Ok(Vec::new())
                }
            },
            &mut |_| Ok(()),
        );
        assert_eq!(unreadable.unwrap_err().message, "bad");
        let mut calls = 0;
        let refused = deliver_in_order(&list, |_, _| Ok(Vec::new()), &mut |_| {
            calls += 1;
            if calls == 4 {
                Err(Error::stopped("full"))
            } else {
                Ok(())
            }
        });
        assert_eq!(refused.unwrap_err().message, "full");
    }

    #[test]
    fn parallel_map_keeps_the_order() {
        let items: Vec<usize> = (0..10_000).collect();
        assert_eq!(parallel_map(&items, |item| item * 2)[9_999], 19_998);
        let doubled = parallel_map(&items, |item| item * 2);
        assert!(doubled.iter().enumerate().all(|(i, value)| *value == i * 2));
        assert!(parallel_map(&[] as &[usize], |item| *item).is_empty());
    }
}
