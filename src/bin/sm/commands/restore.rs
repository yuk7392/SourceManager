use sourcemanager::Result;
use sourcemanager::repo::ChangeKind;

use crate::arguments::{Arguments, Opt};
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::Screen;
use crate::words;

const FROM: &str = "--from";

pub const COMMAND: Command = Command {
    name: "restore",
    group: Group::History,
    summary: "파일을 예전 내용으로 되돌리기",
    usage: &["sm restore <파일…> [--from <기록>]"],
    takes: Takes::Files,
    options: &[Opt {
        name: FROM,
        value: Some("<기록>"),
        summary: "마지막 commit 대신 이 기록의 내용으로 되돌립니다",
    }],
    notes: "파일이나 폴더를 마지막 commit의 내용으로 되돌립니다. *와 ?를 쓸 수 있습니다.\n\
            지금 폴더 전체를 되돌리려면 sm restore . 을 실행합니다.\n\
            한 번도 저장한 적이 없는 새 파일은 그대로 둡니다.\n\
            되돌리기 전의 내용은 sm undo로 돌아옵니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let from = arguments.value(FROM)?;
    let paths = repo.paths(&arguments.word_paths())?;
    let outcome = repo.restore(&paths, from.as_deref())?;
    let source = match &from {
        Some(name) => format!("{name}의 내용"),
        None => "마지막 commit의 내용".to_owned(),
    };
    if outcome.changes.is_empty() {
        screen.line(format!("이미 {source}과 같아 바뀐 파일이 없습니다."));
        return Ok(Ending::Finished);
    }

    screen.line(format!(
        "파일 {}개를 {source}으로 되돌렸습니다.",
        outcome.changes.len()
    ));
    for change in outcome.changes.iter().take(words::FEW) {
        let path = repo.show_path(&change.path);
        let note = match change.kind {
            ChangeKind::Deleted => "  (그때는 없던 파일이라 지웠습니다)",
            _ => "",
        };
        screen.line(format!("  {}{note}", screen.clean(&path)));
    }

    words::say_how_many_more(screen, outcome.changes.len(), words::FEW);
    screen.hints(&[("되돌리기 전의 내용을 다시 가져오려면", "sm undo")]);
    Ok(Ending::Finished)
}
