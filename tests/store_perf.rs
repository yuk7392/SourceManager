mod store_support;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sourcemanager::store::{
    Id, Op, Ref, Store, Tree, TreeEntry, Writer, compute_ref, parallel_map,
};
use store_support::*;

fn timed<T>(label: &str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = work();
    println!("{label}: {:.1}ms", started.elapsed().as_secs_f64() * 1e3);
    result
}

fn files_under(dir: &Path, found: &mut Vec<PathBuf>) {
    for item in fs::read_dir(dir).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_dir() {
            files_under(&item.path(), found);
        } else {
            found.push(item.path());
        }
    }
}

fn publish(writer: &mut Writer, label: &str) {
    let op = record(writer, label, &Vec::new()).unwrap();
    writer.publish(&op).unwrap();
}

#[test]
#[ignore = "measures time; set SM_PERF_TREE to a folder"]
fn small_files_speed() {
    let mut paths = Vec::new();
    files_under(
        Path::new(&std::env::var("SM_PERF_TREE").unwrap()),
        &mut paths,
    );
    let total: u64 = paths
        .iter()
        .map(|path| fs::metadata(path).unwrap().len())
        .sum();
    println!("{} files, {:.1}MB", paths.len(), total as f64 / 1e6);
    let compute = |path: &PathBuf| compute_ref(&mut File::open(path).unwrap()).unwrap();
    parallel_map(&paths, compute);
    timed("compute refs", || parallel_map(&paths, compute));

    for round in 0..3 {
        let temp = TempDir::new(&format!("perf-small-{round}"));
        let root = temp.root();
        create(&root, "init", &Vec::new());
        let mut writer = Writer::open(&root).unwrap();
        let put = |writer: &Writer| -> Vec<Ref> {
            parallel_map(&paths, |path| {
                writer.put_file(&mut File::open(path).unwrap()).unwrap()
            })
        };
        let started = Instant::now();
        let stored = timed("  put", || put(&writer));
        timed("  flush", || writer.flush().unwrap());
        timed("  publish", || publish(&mut writer, "files"));
        timed("  index", || writer.finish());
        println!("first save: {:?}", started.elapsed());
        println!("data: {:.1}MB", data_bytes(&root) as f64 / 1e6);

        let store = timed("open", || Store::open(&root).unwrap());
        timed("read all", || {
            parallel_map(&stored, |reference| {
                store.read_file_to_vec(reference).unwrap().len()
            })
        });
        timed("check", || assert_intact(&store));
        let writer = Writer::open(&root).unwrap();
        timed("put again", || put(&writer));
        drop(writer);
        timed("tiny command", || {
            append(&root, "tiny", &small_files("tiny", 1))
        });
        timed("rebuild index", || {
            fs::remove_dir_all(root.join("index")).unwrap();
            Store::open(&root).unwrap()
        });
    }

    println!("peak {:.0}MB", peak_memory() as f64 / 1e6);
}

#[test]
#[ignore = "measures time; set SM_PERF_FILE to a large file"]
fn large_file_speed() {
    let path = PathBuf::from(std::env::var("SM_PERF_FILE").unwrap());
    let size = fs::metadata(&path).unwrap().len();
    let temp = TempDir::new("perf-large");
    let root = temp.root();
    create(&root, "init", &Vec::new());
    let mut writer = Writer::open(&root).unwrap();
    let speed = |label: &str, time: Duration| {
        println!(
            "{label}: {time:?}, {:.2}GB/s, peak {:.0}MB",
            size as f64 / time.as_secs_f64() / 1e9,
            peak_memory() as f64 / 1e6
        );
    };

    let started = Instant::now();
    let computed = compute_ref(&mut File::open(&path).unwrap()).unwrap();
    speed("compute", started.elapsed());
    let started = Instant::now();
    let stored = writer.put_file(&mut File::open(&path).unwrap()).unwrap();
    writer.flush().unwrap();
    speed("store and flush", started.elapsed());
    assert_eq!(stored, computed);
    publish(&mut writer, "large");
    writer.finish();

    let store = Store::open(&root).unwrap();
    let started = Instant::now();
    let mut length = 0;
    store
        .read_file(&stored, &mut |part| {
            length += part.len() as u64;
            Ok(())
        })
        .unwrap();
    speed("read", started.elapsed());
    assert_eq!(length, size);
    let started = Instant::now();
    assert_intact(&store);
    speed("check", started.elapsed());
    let writer = Writer::open(&root).unwrap();
    let started = Instant::now();
    writer.put_file(&mut File::open(&path).unwrap()).unwrap();
    speed("store again", started.elapsed());
    drop(writer);

    let target = temp.join("copy/.sm");
    let started = Instant::now();
    let mut mirror = store.mirror_to(&target).unwrap();
    mirror.copy(&mut |_, _| {}).unwrap();
    speed("mirror copy", started.elapsed());
    mirror.publish().unwrap();
}

#[test]
#[ignore = "measures time with a million objects"]
fn million_objects_speed() {
    let temp = TempDir::new("perf-million");
    let root = temp.root();
    create(&root, "init", &Vec::new());
    let mut writer = Writer::open(&root).unwrap();
    let numbers: Vec<u32> = (0..1_000_000).collect();
    let stored = timed("put a million", || {
        parallel_map(&numbers, |number| {
            let text = format!("object {number}");
            writer.put_file(&mut text.as_bytes()).unwrap()
        })
    });
    timed("publish", || publish(&mut writer, "million"));
    timed("finish", || writer.finish());
    println!("peak {:.0}MB", peak_memory() as f64 / 1e6);

    for _ in 0..3 {
        let store = timed("open", || Store::open(&root).unwrap());
        timed("first read", || store.read_file_to_vec(&stored[7]).unwrap());
        timed("10,000 reads, one thread", || {
            for reference in stored.iter().step_by(100) {
                store.read_file_to_vec(reference).unwrap();
            }
        });
    }

    for round in 0..4 {
        timed("tiny command", || {
            append(&root, &format!("t{round}"), &small_files("t", 1))
        });
    }

    timed("open for writing", || drop(Writer::open(&root).unwrap()));
    timed("check", || assert_intact(&Store::open(&root).unwrap()));
    fs::remove_dir_all(root.join("index")).unwrap();
    let store = timed("rebuild", || Store::open(&root).unwrap());
    assert!(!store.contains(&Id([1; 32])).unwrap());
    timed("open after rebuild", || Store::open(&root).unwrap());
    println!("peak {:.0}MB", peak_memory() as f64 / 1e6);
}

#[test]
#[ignore = "measures time with wide objects"]
fn wide_objects_speed() {
    let temp = TempDir::new("perf-wide");
    let root = temp.root();
    let files = small_files("a", 10_000);
    create(&root, "init", &files);
    let numbers: Vec<u32> = (0..500_000).collect();
    let mut writer = Writer::open(&root).unwrap();
    parallel_map(&numbers, |number| {
        let text = format!("object {number}");
        writer.put_file(&mut text.as_bytes()).unwrap()
    });
    publish(&mut writer, "many");
    writer.finish();

    let store = Store::open(&root).unwrap();
    let many: Op = store.read(&store.head().op).unwrap();
    let init: Op = store.read(&many.previous).unwrap();
    for round in 0..3u32 {
        let writer = Writer::open(&root).unwrap();
        let mut entries: Vec<TreeEntry> = init
            .changes
            .iter()
            .map(|change| TreeEntry {
                target: change.after.unwrap().content,
                name: change.path.name().to_vec(),
            })
            .collect();
        entries[0].name = format!("!{round}").into_bytes();
        let tree = Tree { entries };
        timed("tree of 10,000", || writer.put(&tree).unwrap());
        let op = Op {
            message: format!("{round}"),
            ..init.clone()
        };
        timed("op of 10,000", || writer.put(&op).unwrap());
    }
}
