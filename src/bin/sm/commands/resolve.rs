use sourcemanager::Result;
use sourcemanager::repo::Resolution;

use crate::arguments::{Arguments, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::conflicts;
use crate::screen::Screen;
use crate::words;

const OURS: &str = "--ours";
const THEIRS: &str = "--theirs";

pub const COMMAND: Command = Command {
    name: "resolve",
    group: Group::Branches,
    summary: "충돌한 파일을 해결됨으로 표시",
    usage: &["sm resolve <파일…> [--ours|--theirs]"],
    takes: Takes::Files,
    options: &[
        Opt {
            name: OURS,
            value: None,
            summary: "지금 브랜치의 내용을 통째로 씁니다",
        },
        Opt {
            name: THEIRS,
            value: None,
            summary: "합치는 브랜치의 내용을 통째로 씁니다",
        },
    ],
    notes: "충돌한 파일을 고친 뒤에 실행합니다. 충돌 표시(<<<<<<<, >>>>>>>)가 남아 있으면 멈춥니다.\n\
            한쪽에서 지운 파일이나 이진 파일처럼 표시가 없는 파일은 --ours나 --theirs로 고릅니다.\n\
            지금 폴더의 모든 파일을 한 번에 표시하려면 sm resolve . 을 실행합니다.\n\
            모두 해결하면 sm commit -m \"설명\"으로 병합을 끝냅니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let resolution = match (arguments.has(OURS), arguments.has(THEIRS)) {
        (true, true) => return Err(misused("--ours와 --theirs는 함께 쓸 수 없습니다.")),
        (true, false) => Resolution::Ours,
        (false, true) => Resolution::Theirs,
        (false, false) => Resolution::AsIs,
    };
    let repo = open_repo()?;
    let outcome = repo.resolve(&repo.paths(&arguments.word_paths())?, resolution)?;
    let how = match resolution {
        Resolution::AsIs => "해결됨으로 표시했습니다",
        Resolution::Ours => "지금 브랜치의 내용으로 해결했습니다",
        Resolution::Theirs => "합치는 브랜치의 내용으로 해결했습니다",
    };
    screen.line(format!("{how}: 파일 {}개", outcome.resolved.len()));
    words::list_paths(screen, &repo, outcome.resolved.iter(), words::FEW);
    screen.blank();
    if outcome.unresolved.is_empty() {
        screen.line(conflicts::ALL_RESOLVED);
        screen.hints(&[
            conflicts::HOW_TO_FINISH,
            ("방금 한 표시를 취소하려면", "sm undo"),
        ]);
    } else {
        screen.line(format!("아직 남은 충돌 {}개", outcome.unresolved.len()));
        words::list_paths(screen, &repo, outcome.unresolved.iter(), words::FEW);
        screen.hints(&[
            ("끝내는 방법을 보려면", "sm status"),
            ("방금 한 표시를 취소하려면", "sm undo"),
        ]);
    }

    Ok(Ending::Finished)
}
