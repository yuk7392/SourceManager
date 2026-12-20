#![cfg(feature = "failpoints")]

mod cli_support;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use cli_support::{Project, Said, sm};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Changes {
    Record,
    Folder,
    NewStore,
    NewStoreAndFolder,
}

impl Changes {
    fn makes_a_store(self) -> bool {
        matches!(self, Self::NewStore | Self::NewStoreAndFolder)
    }

    fn touches_the_folder(self) -> bool {
        matches!(self, Self::Folder | Self::NewStoreAndFolder)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Journal {
    Absent,
    Placed,
    Settled,
}

struct Disk {
    root: PathBuf,
    store: PathBuf,
    changes: Changes,
    data_files: HashSet<PathBuf>,
    nameless: HashSet<PathBuf>,
    unflushed: HashMap<String, PathBuf>,
    heads: BTreeSet<PathBuf>,
    journal: Journal,
    has_format: bool,
    touched: usize,
    broken: BTreeSet<&'static str>,
}

impl Disk {
    fn before(root: &Path, changes: Changes) -> Self {
        let store = root.join(".sm");
        let data_files = fs::read_dir(store.join("data"))
            .into_iter()
            .flatten()
            .map(|item| item.unwrap().path())
            .collect();
        Self {
            root: root.to_path_buf(),
            store,
            changes,
            data_files,
            nameless: HashSet::new(),
            unflushed: HashMap::new(),
            heads: BTreeSet::new(),
            journal: Journal::Absent,
            has_format: false,
            touched: 0,
            broken: BTreeSet::new(),
        }
    }

    fn must(&mut self, is_kept: bool, rule: &'static str) {
        if !is_kept {
            self.broken.insert(rule);
        }
    }

    fn is_data(&self, path: &Path) -> bool {
        path.starts_with(self.store.join("data"))
    }

    fn is_head(&self, path: &Path) -> bool {
        path == self.store.join("head.a") || path == self.store.join("head.b")
    }

    fn is_data_settled(&self) -> bool {
        self.nameless.is_empty() && !self.unflushed.values().any(|path| self.is_data(path))
    }

    fn are_heads_settled(&self) -> bool {
        !self.heads.is_empty() && !self.unflushed.values().any(|path| self.is_head(path))
    }

    fn write(&mut self, id: &str, path: &Path) {
        if self.is_head(path) {
            self.must(self.is_data_settled(), "data before the head");
            let is_first_settled = !self
                .unflushed
                .values()
                .any(|other| other != path && self.is_head(other));
            self.must(is_first_settled, "one head before the other");
            self.heads.insert(path.to_path_buf());
        }

        if self.is_data(path) && self.data_files.insert(path.to_path_buf()) {
            self.nameless.insert(path.to_path_buf());
        }

        self.unflushed.insert(id.to_owned(), path.to_path_buf());
    }

    fn flush(&mut self, id: &str, path: &Path) {
        self.unflushed.remove(id);
        if path == self.store.join("data") {
            self.nameless.clear();
        }

        if path == self.store && self.journal == Journal::Placed {
            self.journal = Journal::Settled;
        }
    }

    fn rename(&mut self, id: &str, path: &Path) {
        let is_flushed = !self.unflushed.contains_key(id);
        if path == self.store.join("journal") {
            self.must(is_flushed, "the journal's content before its name");
            self.must(self.is_data_settled(), "data before the journal");
            self.journal = Journal::Placed;
        } else if path == self.store.join("format") {
            let is_whole = is_flushed && self.is_data_settled() && self.are_heads_settled();
            self.must(is_whole, "a new store before its format");
            self.has_format = true;
        } else {
            self.touch(path);
        }
    }

    fn delete(&mut self, path: &Path) {
        if path == self.store.join("journal") {
            self.must(self.are_heads_settled(), "the head before the journal goes");
        } else {
            self.touch(path);
        }
    }

    fn touch(&mut self, path: &Path) {
        if !path.starts_with(&self.root) || path.starts_with(&self.store) {
            return;
        }

        self.touched += 1;
        self.must(self.heads.is_empty(), "the folder before the head");
        if self.changes.makes_a_store() {
            self.must(!self.has_format, "the folder before the format");
        } else {
            let is_settled = self.journal == Journal::Settled;
            self.must(is_settled, "the journal before the folder");
        }
    }

    fn follow(&mut self, trace: &str) {
        for line in trace.lines() {
            let [deed, id, path] = line.splitn(3, ' ').collect::<Vec<_>>()[..] else {
                panic!("{line}");
            };
            let path = Path::new(path);
            match deed {
                "Write" => self.write(id, path),
                "Flush" => self.flush(id, path),
                "Rename" => self.rename(id, path),
                "Delete" => self.delete(path),
                _ => panic!("{line}"),
            }
        }
    }

    fn verdict(&self) -> Vec<&'static str> {
        let changes = self.changes;
        let has_journal = self.journal == Journal::Settled;
        let seen = [
            (self.heads.len() == 2, "both heads were seen"),
            (self.are_heads_settled(), "the heads were settled"),
            (
                self.has_format == changes.makes_a_store(),
                "the format was seen in a new store only",
            ),
            (
                has_journal == (changes == Changes::Folder),
                "the journal was seen when the folder changes",
            ),
            (
                (self.touched > 0) == changes.touches_the_folder(),
                "the files were seen when the folder changes",
            ),
        ];
        let unseen = seen.into_iter().filter(|(is_seen, _)| !is_seen);
        self.broken
            .iter()
            .copied()
            .chain(unseen.map(|(_, what)| what))
            .collect()
    }
}

struct Watch {
    project: Project,
    trace: PathBuf,
    failures: Vec<String>,
}

impl Watch {
    fn run_in(&mut self, root: &Path, typed: &[&str], changes: Changes) {
        let mut disk = Disk::before(root, changes);
        let _ = fs::remove_file(&self.trace);
        let mut command = sm(&self.project.root);
        command.env("SM_TRACE", &self.trace).args(typed);
        let said = Said::of(command.output().unwrap());
        assert!(said.err.is_empty(), "{typed:?} {said:?}");
        disk.follow(&fs::read_to_string(&self.trace).unwrap());
        let verdict = disk.verdict().into_iter();
        self.failures
            .extend(verdict.map(|rule| format!("{}: {rule}", typed.join(" "))));
    }

    fn run(&mut self, typed: &[&str], changes: Changes) {
        self.run_in(&self.project.root.clone(), typed, changes);
    }

    fn back_up_and_clone(&mut self, changes: Changes, clone: &str) {
        let copies = self.project.beside("copies");
        let copy = copies.join("project");
        let target = self.project.beside(clone);
        let [copies_text, copy_text, target_text] =
            [&copies, &copy, &target].map(|path| sourcemanager::win::show_path(path));
        self.run_in(&copy, &["backup", &copies_text], changes);
        self.run_in(
            &target,
            &["clone", &copy_text, &target_text],
            Changes::NewStoreAndFolder,
        );
    }
}

#[test]
fn every_command_is_on_the_disk_in_the_order_that_survives_a_power_cut() {
    use Changes::{Folder, NewStore, Record};

    let project = Project::empty("power-order");
    let mut watch = Watch {
        trace: project.beside("trace"),
        project,
        failures: Vec::new(),
    };
    watch.project.write("a.txt", "1\n".repeat(500));
    watch.project.write("b.txt", "1\n");
    watch.run(&["init"], NewStore);
    watch.run(&["commit", "-m", "1"], Record);
    watch.run(&["branch", "spare"], Record);
    watch.run(&["branch", "-D", "spare"], Record);
    watch.run(&["branch", "other"], Record);
    watch.project.write("a.txt", "2\n");
    watch.run(&["commit", "-m", "2"], Record);
    watch.project.write("b.txt", "not saved\n");
    watch.run(&["switch", "other"], Folder);
    watch.project.write("a.txt", "3\n");
    watch.run(&["commit", "-m", "3"], Record);
    watch.run(&["switch", "-c", "side"], Record);
    watch.run(&["switch", "main"], Folder);
    watch.run(&["restore", "b.txt"], Folder);
    watch.run(&["undo"], Folder);
    watch.run(&["redo"], Folder);
    watch.back_up_and_clone(NewStore, "cloned");

    watch.run(&["merge", "other"], Folder);
    watch.back_up_and_clone(Record, "cloned-while-merging");
    watch.run(&["resolve", "--theirs", "a.txt"], Folder);
    watch.run(&["commit", "-m", "merged"], Record);
    watch.run(&["ignore", "*.log"], Folder);

    watch.project.write("a.txt", "not saved\n");
    let mut command = sm(&watch.project.root);
    command.env("SM_FAILPOINT", "apply-placed");
    let killed = command.args(["switch", "side"]).output().unwrap();
    assert_eq!(killed.status.code(), Some(86));
    watch.run(&["undo"], Folder);
    assert_eq!(watch.project.read("a.txt"), "not saved\n");
    assert!(watch.failures.is_empty(), "{:#?}", watch.failures);
}
