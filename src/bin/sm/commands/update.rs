use sourcemanager::text::json::Json;
use sourcemanager::update::{self, Check, Outcome, Version};
use sourcemanager::win::show_path;
use sourcemanager::{Result, wpath};

use crate::arguments::{Arguments, JSON, Opt};
use crate::command::{Command, Ending, Group, Takes, misused};
use crate::fields;
use crate::screen::Screen;

const CHECK: &str = "--check";

pub const COMMAND: Command = Command {
    name: "update",
    group: Group::Program,
    summary: "새 버전의 sm.exe 받기",
    usage: &["sm update", "sm update --check [--json]"],
    takes: Takes::Words(0),
    options: &[
        Opt {
            name: CHECK,
            value: None,
            summary: "받지 않고, 새 버전이 있는지만 확인합니다",
        },
        JSON,
    ],
    notes: "GitHub에서 최신 sm.exe를 받아 온전한지 확인한 뒤 지금 쓰는 sm.exe와 바꿉니다.\n\
            프로젝트의 파일과 기록은 건드리지 않습니다.\n\
            인터넷에는 이 명령을 실행할 때만 접속합니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let wants_json = arguments.has(JSON.name);
    if arguments.has(CHECK) {
        let check = update::check()?;
        if wants_json {
            screen.json(&describe(&check));
        } else {
            show_check(screen, &check);
        }

        return Ok(Ending::Finished);
    }

    if wants_json {
        return Err(misused("--json은 --check와 함께만 쓸 수 있습니다."));
    }

    let outcome = update::update(&mut |done, total| screen.progress("받는 중", done, total))?;
    match outcome {
        Outcome::NothingNewer(check) => show_check(screen, &check),
        Outcome::Updated { from, to, old_file } => {
            screen.line(format!("업데이트했습니다: {from} → {to}"));
            if let Some(old_file) = old_file {
                let old_file = wpath::quote_for_shell(show_path(&old_file));
                screen.line(format!(
                    "쓰던 프로그램 파일은 아직 남아 있고, 다음 sm update 때 지워집니다: {old_file}"
                ));
            }
        }
    }

    Ok(Ending::Finished)
}

fn show_check(screen: &mut Screen, check: &Check) {
    let current = check.current;
    match (check.newer(), check.latest) {
        (Some(newer), _) => {
            screen.line(format!("새 버전이 있습니다: {newer}  (지금 {current})"));
            screen.hints(&[("새 버전을 받으려면", "sm update")]);
        }
        (None, Some(_)) => screen.line(format!("이미 최신 버전입니다: {current}")),
        (None, None) => screen.line(format!("아직 공개된 버전이 없습니다. (지금 {current})")),
    }
}

fn describe(check: &Check) -> Json {
    let version = |version: Version| fields::text(version.to_string());
    Json::Object(vec![
        ("current", version(check.current)),
        ("latest", fields::optional(check.latest, version)),
        ("is_newer_available", Json::Bool(check.newer().is_some())),
    ])
}
