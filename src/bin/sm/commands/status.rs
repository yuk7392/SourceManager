use sourcemanager::Result;
use sourcemanager::repo::{
    Change, ChangeKind, ConflictStatus, Interrupted, MergeStatus, Repo, Status,
};
use sourcemanager::text::json::Json;
use sourcemanager::win::show_path;
use sourcemanager::wpath::quote_for_shell;

use crate::arguments::{Arguments, JSON};
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::{Screen, Style};
use crate::{conflicts, fields, time, words};

pub const COMMAND: Command = Command {
    name: "status",
    group: Group::Daily,
    summary: "저장하지 않은 변경 보기",
    usage: &["sm status [--json]"],
    takes: Takes::Words(0),
    options: &[JSON],
    notes: "지금 브랜치와, 마지막 commit 뒤에 만들거나 고치거나 지운 파일을 보여 줍니다.\n\
            충돌한 파일이나 도중에 끊긴 명령이 있으면 어떻게 해야 하는지도 알려 줍니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let status = repo.status()?;
    if arguments.has(JSON.name) {
        screen.json(&describe(&status));
    } else {
        show(screen, &repo, &status);
    }

    Ok(Ending::Finished)
}

fn show(screen: &mut Screen, repo: &Repo, status: &Status) {
    let branch = screen.paint(Style::Strong, &status.branch);
    let note = if status.head.is_none() {
        "  (아직 commit이 없습니다)"
    } else {
        ""
    };
    screen.line(format!("지금 브랜치: {branch}{note}"));
    screen.blank();
    if status.is_another_command_running {
        say_running(screen, "아래");
        screen.blank();
    }

    if let Some(interrupted) = &status.interrupted {
        say_interrupted(screen, interrupted);
        screen.blank();
    }

    if let Some(merge) = &status.merge {
        screen.line(format!("{} 브랜치를 병합하는 중입니다.", merge.branch));
        conflicts::list(screen, repo, merge);
        let others = without_conflicts(&status.changes, merge);
        if !others.is_empty() {
            screen.blank();
            screen.line(format!("함께 저장될 변경 {}개", others.len()));
            words::list_changes(screen, repo, &others, usize::MAX);
        }

        if status.interrupted.is_none() {
            conflicts::guide(screen, repo, merge);
        }
    } else {
        show_changes(screen, repo, status);
    }

    if !status.unreadable.is_empty() {
        screen.blank();
        screen.line(format!(
            "읽을 수 없는 파일 {}개 (바뀌었는지 알 수 없습니다)",
            status.unreadable.len()
        ));
        for unreadable in &status.unreadable {
            let path = repo.show_path(&unreadable.path);
            screen.line(format!("  {path}: {}", unreadable.reason));
        }
    }

    words::say_links(screen, repo, &status.links);
    say_shelved(screen, &status.branches_with_shelf);
    let is_anything_listed = !status.changes.is_empty()
        || status.merge.is_some()
        || !status.unreadable.is_empty()
        || !status.links.is_empty();
    if !is_anything_listed {
        return;
    }

    if status.is_another_command_running {
        screen.blank();
        say_running(screen, "위");
    }

    if let Some(interrupted) = &status.interrupted {
        screen.blank();
        say_interrupted(screen, interrupted);
    }
}

fn say_running(screen: &mut Screen, which: &str) {
    let text =
        format!("다른 sm 명령이 실행 중입니다. {which} 내용은 바뀌는 도중의 모습일 수 있습니다.");
    screen.line(screen.paint(Style::Bad, &text));
    screen.line("그 명령이 끝난 뒤 다시 확인하세요.");
}

fn say_shelved(screen: &mut Screen, branches: &[String]) {
    const MOST: usize = 3;
    if branches.is_empty() {
        return;
    }

    let few = &branches[..branches.len().min(MOST)];
    let names = match branches.len() - few.len() {
        0 => few.join(", "),
        more => format!("{} 외 {more}개", few.join(", ")),
    };
    screen.blank();
    screen.line(format!(
        "{names} 브랜치에 저장하지 않은 변경이 보관되어 있습니다. 그 브랜치로 옮기면 되살아납니다."
    ));
}

fn show_changes(screen: &mut Screen, repo: &Repo, status: &Status) {
    if status.changes.is_empty() {
        screen.line("저장하지 않은 변경이 없습니다.");
        return;
    }

    screen.line(format!("저장하지 않은 변경 {}개", status.changes.len()));
    words::list_changes(screen, repo, &status.changes, usize::MAX);
    if status.interrupted.is_some() {
        return;
    }

    if status.has_no_files {
        let root = quote_for_shell(show_path(repo.root()));
        screen.blank();
        screen.line("이 폴더에는 파일이 하나도 없습니다. 백업 사본이면 새 폴더에 되살려서 쓰세요.");
        screen.hints(&[
            ("사본에서 되살리려면", &format!("sm clone {root} <새 폴더>")),
            ("지운 파일을 모두 되돌리려면", "sm restore ."),
        ]);
        return;
    }

    let mut hints = vec![("모두 저장하려면", "sm commit -m \"설명\"")];
    hints.push(("바뀐 내용을 보려면", "sm diff"));
    let is_new = |change: &Change| change.kind == ChangeKind::Added;
    if !status.changes.iter().all(is_new) {
        hints.push(("마지막 commit의 내용으로 되돌리려면", "sm restore <파일>"));
    }

    screen.hints(&hints);
}

fn without_conflicts(changes: &[Change], merge: &MergeStatus) -> Vec<Change> {
    let is_conflict = |change: &&Change| {
        let mut conflicts = merge.conflicts.iter();
        conflicts.any(|conflict| conflict.path == change.path)
    };
    changes
        .iter()
        .filter(|change| !is_conflict(change))
        .cloned()
        .collect()
}

pub fn say_interrupted(screen: &mut Screen, interrupted: &Interrupted) {
    match interrupted {
        Interrupted::Command {
            command,
            message,
            time,
        } => {
            let text = format!(
                "지난 명령이 도중에 끊겼습니다: {}  {}",
                words::command_text(command, message),
                time::to_minute(time)
            );
            screen.line(screen.paint(Style::Bad, &text));
            screen.line("되돌리기 전에는 저장하거나 브랜치를 옮기는 명령이 멈춥니다.");
            screen.hints(&[("그 명령을 실행하기 전으로 되돌리려면", "sm undo")]);
        }
        Interrupted::Unknown => {
            let text = "지난 명령이 도중에 끊겼고, 어떤 명령인지 읽을 수 없습니다.";
            screen.line(screen.paint(Style::Bad, text));
            screen.line(
                "저장하지 않은 내용이 남아 있을 수 있으니 .sm 폴더를 지우거나 고치지 마세요.",
            );
            screen.hints(&[
                ("손상을 검사하려면", "sm verify"),
                ("백업에서 되살리려면", "sm clone <사본> <새 폴더>"),
            ]);
            words::say_way_without_copy(screen);
        }
    }
}

fn describe(status: &Status) -> Json {
    Json::Object(vec![
        ("branch", fields::text(&status.branch)),
        ("head", fields::id(&status.head)),
        ("changes", fields::list(&status.changes, fields::change)),
        ("links", fields::list(&status.links, fields::path)),
        (
            "unreadable",
            fields::list(&status.unreadable, |unreadable| {
                Json::Object(vec![
                    ("path", fields::path(&unreadable.path)),
                    ("reason", fields::text(&unreadable.reason)),
                ])
            }),
        ),
        (
            "merge",
            fields::optional(status.merge.as_ref(), describe_merge),
        ),
        (
            "interrupted",
            fields::optional(status.interrupted.as_ref(), describe_interrupted),
        ),
        (
            "is_another_command_running",
            Json::Bool(status.is_another_command_running),
        ),
    ])
}

fn describe_merge(merge: &MergeStatus) -> Json {
    let describe_conflict = |conflict: &ConflictStatus| {
        Json::Object(vec![
            ("path", fields::path(&conflict.path)),
            ("is_resolved", Json::Bool(conflict.is_resolved)),
            ("is_deleted_by_us", Json::Bool(conflict.is_deleted_by_us)),
            (
                "is_deleted_by_them",
                Json::Bool(conflict.is_deleted_by_them),
            ),
            ("has_marks", Json::Bool(conflict.has_marks)),
        ])
    };
    Json::Object(vec![
        ("branch", fields::text(&merge.branch)),
        ("commit", fields::id(&merge.commit)),
        (
            "conflicts",
            fields::list(&merge.conflicts, describe_conflict),
        ),
    ])
}

fn describe_interrupted(interrupted: &Interrupted) -> Json {
    let (command, message, time) = match interrupted {
        Interrupted::Command {
            command,
            message,
            time,
        } => (Some(command), Some(message), Some(time)),
        Interrupted::Unknown => (None, None, None),
    };
    Json::Object(vec![
        ("command", fields::optional(command, fields::text)),
        ("message", fields::optional(message, fields::text)),
        ("time", fields::optional(time, fields::time)),
    ])
}
