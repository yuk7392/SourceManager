use sourcemanager::Result;
use sourcemanager::repo::CommitOptions;

use crate::arguments::{Arguments, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::{Screen, Style};
use crate::words;

const MESSAGE: &str = "-m";
pub const INCLUDE_LARGE: Opt = Opt {
    name: "--include-large",
    value: None,
    summary: "100MB 이상인 새 파일도 저장합니다",
};

pub const COMMAND: Command = Command {
    name: "commit",
    group: Group::Daily,
    summary: "바뀐 파일을 저장",
    usage: &["sm commit -m \"설명\" [파일…]"],
    takes: Takes::Files,
    options: &[
        Opt {
            name: MESSAGE,
            value: Some("\"설명\""),
            summary: "무엇을 바꿨는지 적습니다 (꼭 필요합니다)",
        },
        INCLUDE_LARGE,
    ],
    notes: "바뀐 파일을 모두 저장합니다. 파일이나 폴더를 적으면 그것만 저장하고, *와 ?를 쓸 수 있습니다.\n\
            처음 저장하는 100MB 이상인 파일이 있으면 아무것도 저장하지 않고 멈춥니다.\n\
            병합하는 중이면 충돌을 모두 해결한 뒤 이 명령으로 병합을 끝냅니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let message = arguments.value(MESSAGE)?.ok_or_else(|| {
        misused("설명이 빠졌습니다. -m 뒤에 무엇을 바꿨는지 큰따옴표로 묶어 적으세요.")
    })?;
    let repo = open_repo()?;
    let outcome = repo.commit(&CommitOptions {
        message,
        paths: repo.paths(&arguments.word_paths())?,
        include_large: arguments.has(INCLUDE_LARGE.name),
    })?;
    let id = screen.paint(Style::Notice, &outcome.id.short());
    let what = match outcome.parents.len() {
        0 | 1 => "저장했습니다",
        _ => "병합을 끝내고 저장했습니다",
    };
    screen.line(format!("{what}: {id}  ({} 브랜치)", outcome.branch));
    if !outcome.changes.is_empty() {
        screen.line(words::count_changes(&outcome.changes));
        words::list_changes(screen, &repo, &outcome.changes, words::FEW);
    }

    words::say_links(screen, &repo, &outcome.links);
    screen.hints(&[("이 저장을 취소하려면", "sm undo")]);
    Ok(Ending::Finished)
}
