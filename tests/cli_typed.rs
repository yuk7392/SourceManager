mod cli_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cli_support::{Project, has};
use sourcemanager::win::show_path;

#[test]
fn an_empty_path_is_a_mistake_and_changes_nothing() {
    let project = Project::with_commit("cli-empty-path");
    project.write("a.txt", "not saved\n");
    project.write("b.txt", "new\n");
    let before = project.picture();
    for typed in [
        ["restore", ""].as_slice(),
        &["restore", "\""],
        &["restore", "a.txt", ""],
        &["commit", "-m", "x", ""],
        &["diff", "--", ""],
        &["log", "--", ""],
        &["resolve", ""],
    ] {
        has(&project.misused(typed), &["빈 경로", "."]);
        assert!(project.picture() == before, "{typed:?}");
    }

    let copy = project.beside_text("usb");
    for typed in [
        ["backup", ""].as_slice(),
        &["clone", "", &copy],
        &["clone", &copy, ""],
    ] {
        has(&project.misused(typed), &["적으세요"]);
    }

    assert!(project.picture() == before);
    assert!(!project.beside("usb").exists());
    project.ok(&["restore", "."]);
    assert_eq!(project.status(), ["+b.txt"]);
}
