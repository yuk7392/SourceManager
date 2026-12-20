use std::collections::HashSet;

use sourcemanager::Result;
use sourcemanager::repo::{Affected, Owner, Repo, VerifyReport};
use sourcemanager::store::{Cause, Damage, Id, Kind};
use sourcemanager::text::json::Json;

use crate::arguments::{Arguments, JSON};
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::{Screen, Style};
use crate::{fields, words};

pub const COMMAND: Command = Command {
    name: "verify",
    group: Group::Safety,
    summary: "기록이 온전한지 검사",
    usage: &["sm verify [--json]"],
    takes: Takes::Words(0),
    options: &[JSON],
    notes: "저장된 기록을 모두 읽어 손상이 없는지 검사합니다. 기록이 크면 시간이 걸립니다.\n\
            손상이 있으면 영향받은 commit과 파일을 알려 줍니다. 기록을 고치거나 지우지는 않습니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let wants_json = arguments.has(JSON.name);
    let report = repo.verify(&mut |done, total| {
        if !wants_json {
            screen.progress("검사하는 중", done, total);
        }
    })?;
    if wants_json {
        screen.json(&describe(&report));
    } else {
        show(screen, &repo, &report);
    }

    Ok(if report.is_sound {
        Ending::Finished
    } else {
        Ending::NeedsAttention
    })
}

fn show(screen: &mut Screen, repo: &Repo, report: &VerifyReport) {
    if report.is_sound {
        screen.line(screen.paint(Style::Good, "기록이 온전합니다."));
    } else {
        screen.line(screen.paint(Style::Bad, "기록이 손상되었습니다."));
    }

    if report.is_present_state_lost {
        let text = "지금 상태를 읽을 수 없어 이 프로젝트에서는 다른 sm 명령을 쓸 수 없습니다.";
        screen.line(screen.paint(Style::Bad, text));
    }

    screen.line(format!(
        "검사한 것: commit {}개, 명령 기록 {}개, 모두 {}",
        report.commits,
        report.commands,
        words::size(report.check.bytes)
    ));
    if report.is_sound {
        if report.check.has_only_traces() {
            screen.blank();
            screen.line(format!(
                "{} 이 드라이브가 고장 나기 시작했을 수 있습니다.",
                words::ONLY_TRACES
            ));
            screen.hints(&[("다른 드라이브에 백업해 두려면", "sm backup <폴더>")]);
        }

        return;
    }

    let is_anything_lost = report.check.damages.iter().any(|damage| damage.is_lost);
    let is_journal_damaged = report.check.is_journal_damaged;
    if is_journal_damaged {
        screen.blank();
        screen.line("도중에 끊긴 명령을 되돌리는 데 쓰는 기록이 손상되었습니다.");
        screen.line("그 명령이 지금 폴더의 파일을 어디까지 바꿨는지는 알 수 없습니다.");
    }

    if is_anything_lost || !report.affected.is_empty() {
        show_affected(screen, repo, &report.affected);
    } else {
        screen.line("저장한 commit의 내용은 모두 온전합니다.");
    }

    screen.blank();
    let advice = "먼저 지금 폴더의 파일을 다른 드라이브에 복사해 두세요.";
    if is_journal_damaged {
        screen.line(advice);
    } else {
        screen.line(format!("{advice} 폴더의 파일은 이 손상과 무관합니다."));
    }

    screen.hints(&[("백업에서 되살리려면", "sm clone <사본> <새 폴더>")]);
    words::say_way_without_copy(screen);
}

fn show_affected(screen: &mut Screen, repo: &Repo, affected: &[Affected]) {
    screen.blank();
    if affected.is_empty() {
        screen.line("어느 commit의 내용인지 알 수 없는 손상이 있습니다.");
        return;
    }

    screen.line("영향받은 commit과 파일");
    let mut last_owner = None;
    let mut commands = HashSet::new();
    for one in affected {
        let owner = match &one.owner {
            Owner::Command { id, .. } => {
                commands.insert(*id);
                continue;
            }
            Owner::Commit { id, message } => {
                let message = match words::first_line(message) {
                    "" => "(설명을 읽을 수 없습니다)",
                    message => message,
                };
                let id = screen.paint(Style::Notice, &id.short());
                format!("{id}  {message}")
            }
            Owner::Shelf { branch } => format!("{branch} 브랜치에 보관된 변경"),
        };
        if last_owner != Some(&one.owner) {
            screen.line(format!("  {owner}"));
            last_owner = Some(&one.owner);
        }

        if let Some(path) = &one.path {
            let path = repo.show_path(path);
            screen.line(format!("    {path}"));
        }
    }

    if !commands.is_empty() {
        screen.line(format!(
            "  명령 기록 {}개 (sm undo로 그 명령을 취소하지 못할 수 있습니다)",
            commands.len()
        ));
    }
}

fn describe(report: &VerifyReport) -> Json {
    let check = &report.check;
    Json::Object(vec![
        ("is_sound", Json::Bool(report.is_sound)),
        ("has_only_traces", Json::Bool(check.has_only_traces())),
        ("commits", fields::count(report.commits)),
        ("commands", fields::count(report.commands)),
        ("records", fields::count(check.records)),
        ("bytes", fields::count(check.bytes)),
        (
            "affected",
            fields::list(&report.affected, describe_affected),
        ),
        ("damages", fields::list(&check.damages, describe_damage)),
        (
            "damaged_heads",
            fields::list(&check.damaged_heads, |name| fields::text(*name)),
        ),
        ("is_journal_damaged", Json::Bool(check.is_journal_damaged)),
    ])
}

fn describe_affected(affected: &Affected) -> Json {
    let (owner, id, branch, message): (_, Option<&Id>, _, _) = match &affected.owner {
        Owner::Commit { id, message } => ("commit", Some(id), None, Some(message)),
        Owner::Shelf { branch } => ("shelf", None, Some(branch), None),
        Owner::Command { id, message } => ("command", Some(id), None, Some(message)),
    };
    Json::Object(vec![
        ("owner", fields::text(owner)),
        ("id", fields::optional(id, fields::id)),
        ("branch", fields::optional(branch, fields::text)),
        ("message", fields::optional(message, fields::text)),
        (
            "path",
            fields::optional(affected.path.as_ref(), fields::path),
        ),
    ])
}

fn describe_damage(damage: &Damage) -> Json {
    let cause = match damage.cause {
        Cause::FileMissing => "file_missing",
        Cause::FileHeader => "file_header",
        Cause::FileLength => "file_length",
        Cause::RecordHeader => "record_header",
        Cause::Content => "content",
        Cause::Checksum => "checksum",
        Cause::Unreadable => "unreadable",
    };
    let kind = damage.kind.map(|kind| match kind {
        Kind::Blob => "blob",
        Kind::Chunks => "chunks",
        Kind::Tree => "tree",
        Kind::Commit => "commit",
        Kind::State => "state",
        Kind::Op => "op",
    });
    Json::Object(vec![
        ("file", fields::count(damage.position.file)),
        ("offset", fields::count(damage.position.offset)),
        ("length", fields::count(damage.length)),
        ("cause", fields::text(cause)),
        ("id", fields::optional(damage.id.as_ref(), fields::id)),
        ("kind", fields::optional(kind, fields::text)),
        ("is_lost", Json::Bool(damage.is_lost)),
    ])
}
