use sourcemanager::Result;

use super::commit::INCLUDE_LARGE;
use crate::arguments::{Arguments, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::Screen;
use crate::words;

const CREATE: &str = "-c";

pub const COMMAND: Command = Command {
    name: "switch",
    group: Group::Branches,
    summary: "다른 브랜치로 옮기기",
    usage: &["sm switch <브랜치>", "sm switch -c <이름>"],
    takes: Takes::Words(1),
    options: &[
        Opt {
            name: CREATE,
            value: Some("<이름>"),
            summary: "새 브랜치를 만들며 옮깁니다",
        },
        Opt {
            name: INCLUDE_LARGE.name,
            value: None,
            summary: "100MB 이상인 새 파일도 보관하며 옮깁니다",
        },
    ],
    notes: "저장하지 않은 변경은 원래 브랜치에 보관하고, 그 브랜치로 돌아오면 되살립니다.\n\
            보관할 것에 100MB 이상인 새 파일이 있으면 옮기지 않고 멈춥니다.\n\
            -c로 새 브랜치를 만들며 옮길 때는 저장하지 않은 변경이 따라갑니다.\n\
            잘못 옮겼으면 sm undo로 돌아갑니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let name = arguments.word(0)?;
    let created = arguments.value(CREATE)?;
    match (name, created) {
        (None, None) => Err(misused("옮겨 갈 브랜치를 적으세요.")),
        (Some(surplus), Some(_)) => Err(misused(format!("너무 많이 적었습니다: {surplus}"))),
        (None, Some(name)) => create(&name, screen),
        (Some(name), None) => switch(&name, arguments.has(INCLUDE_LARGE.name), screen),
    }
}

fn create(name: &str, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    repo.switch_to_new(name)?;
    screen.line(format!("{name} 브랜치를 만들고 옮겼습니다."));
    screen.line("파일은 그대로이고, 저장하지 않은 변경도 따라왔습니다.");
    screen.hints(&[("원래 브랜치로 돌아가고 새 브랜치를 없애려면", "sm undo")]);
    Ok(Ending::Finished)
}

fn switch(name: &str, include_large: bool, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let outcome = repo.switch(name, include_large)?;
    screen.line(format!(
        "{} 브랜치로 옮겼습니다. (바뀐 파일 {}개)",
        outcome.to, outcome.files
    ));
    if outcome.shelved_changes > 0 {
        screen.line(format!(
            "저장하지 않은 변경 {}개를 {} 브랜치에 보관했습니다. 그 브랜치로 돌아가면 되살아납니다.",
            outcome.shelved_changes, outcome.from
        ));
    }

    if !outcome.shelved_new_files.is_empty() {
        screen.line(format!(
            "함께 보관해서 지금 폴더에는 없는 새 파일 {}개",
            outcome.shelved_new_files.len()
        ));
        words::list_paths(screen, &repo, outcome.shelved_new_files.iter(), words::FEW);
    }

    if outcome.restored_changes > 0 {
        screen.line(format!(
            "이 브랜치에 보관했던 변경 {}개를 되살렸습니다.",
            outcome.restored_changes
        ));
    }

    if !outcome.left_files.is_empty() {
        screen.line(format!(
            "{} 브랜치에서는 제외하는 새 파일 {}개를 폴더에 그대로 두었습니다.",
            outcome.to,
            outcome.left_files.len()
        ));
        words::list_paths(screen, &repo, outcome.left_files.iter(), words::FEW);
    }

    screen.hints(&[("옮기기 전으로 돌아가려면", "sm undo")]);
    Ok(Ending::Finished)
}
