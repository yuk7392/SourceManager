use sourcemanager::Result;
use sourcemanager::win::show_path;

use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::Screen;
use crate::words;

pub const COMMAND: Command = Command {
    name: "ignore",
    group: Group::Daily,
    summary: "저장하지 않을 파일 정하기",
    usage: &["sm ignore <패턴…>"],
    takes: Takes::Files,
    options: &[],
    notes: "프로젝트 폴더의 .smignore 파일에 제외 규칙을 더합니다. .gitignore와 같은 문법입니다.\n\
            \n\
            \x20 sm ignore *.log        이름이 .log로 끝나는 파일 모두\n\
            \x20 sm ignore build/       build라는 폴더와 그 안의 모든 파일\n\
            \x20 sm ignore data/a.bin   프로젝트 폴더에서 data/a.bin 하나\n\
            \n\
            /가 든 패턴은 지금 폴더가 아니라 프로젝트 폴더를 기준으로 찾습니다.\n\
            이미 저장된 적이 있는 파일은 규칙에 걸려도 계속 저장합니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let outcome = repo.ignore(&arguments.words()?)?;
    if !outcome.added.is_empty() {
        screen.line(".smignore에 제외 규칙을 더했습니다.");
        for pattern in &outcome.added {
            screen.line(format!("  {}", screen.clean(pattern)));
        }
    }

    if !outcome.already_present.is_empty() {
        screen.line("이미 있는 규칙이라 더하지 않았습니다.");
        for pattern in &outcome.already_present {
            screen.line(format!("  {}", screen.clean(pattern)));
        }
    }

    let is_about_place = outcome
        .added
        .iter()
        .any(|pattern| pattern.trim_end_matches('/').contains('/'));
    if is_about_place && !repo.here().is_root() {
        screen.blank();
        screen.line(format!(
            "/가 든 규칙은 지금 폴더가 아니라 프로젝트 폴더를 기준으로 찾습니다: {}",
            show_path(repo.root())
        ));
    }

    if !outcome.still_saved.is_empty() {
        screen.blank();
        screen.line(format!(
            "이미 저장된 적이 있어 앞으로도 계속 저장되는 파일 {}개",
            outcome.still_saved.len()
        ));
        words::list_paths(screen, &repo, outcome.still_saved.iter(), words::FEW);
        screen.line("빼려면 파일을 프로젝트 밖으로 옮기고 commit한 뒤 다시 가져다 놓으세요.");
    }

    if !outcome.added.is_empty() {
        screen.hints(&[
            ("저장될 파일을 확인하려면", "sm status"),
            ("더한 규칙을 취소하려면", "sm undo"),
        ]);
    }

    Ok(Ending::Finished)
}
