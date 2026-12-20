use std::path::PathBuf;

use sourcemanager::Result;
use sourcemanager::repo::Repo;
use sourcemanager::win::show_path;

use super::backup::show_step;
use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes, misused};
use crate::screen::Screen;
use crate::words;

pub const COMMAND: Command = Command {
    name: "clone",
    group: Group::Safety,
    summary: "백업 사본에서 프로젝트 되살리기",
    usage: &["sm clone <사본> <새 폴더>"],
    takes: Takes::Words(2),
    options: &[],
    notes: "<사본>에는 sm backup이 만든 폴더를 적습니다. <새 폴더>는 없거나 비어 있어야 합니다.\n\
            기록을 모두 복사해 검사한 뒤, 지금 브랜치의 마지막 commit에 있는 파일을 되살립니다.\n\
            \n\
            \x20 sm clone E:\\backup\\my-project D:\\restored",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let paths = arguments.word_paths();
    let is_address = |path: &PathBuf| {
        let text = path.to_string_lossy();
        text.contains("://") || text.starts_with("git@")
    };
    if paths.first().is_some_and(is_address) {
        return Err(misused(
            "인터넷 주소에서는 받을 수 없습니다. sm clone은 sm backup으로 만든 사본을 되살립니다.",
        ));
    }

    let [copy, target] = paths.as_slice() else {
        return Err(misused("백업 사본과 새 폴더를 차례로 적으세요."));
    };
    if copy.as_os_str().is_empty() || target.as_os_str().is_empty() {
        return Err(misused(
            "비어 있는 경로입니다. 백업 사본과 새 폴더를 차례로 적으세요.",
        ));
    }

    let outcome = Repo::clone(copy, target, &mut |step, done, total| {
        show_step(screen, step, done, total);
    })?;
    screen.line(format!("되살렸습니다: {}", show_path(&outcome.root)));
    screen.line(format!(
        "{} 브랜치의 파일 {}개, 기록 {}. 사본에 손상은 없습니다.",
        outcome.branch,
        outcome.files,
        words::size(outcome.copied_bytes)
    ));
    if outcome.was_merging {
        screen.line("백업할 때 하던 병합은 그만둔 상태로 되살렸습니다. 필요하면 다시 병합하세요.");
    }

    screen.hints(&[("새 폴더로 옮겨 가서 기록을 보려면", "sm log")]);
    Ok(Ending::Finished)
}
