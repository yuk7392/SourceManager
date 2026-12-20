use sourcemanager::Result;
use sourcemanager::repo::CopyStep;
use sourcemanager::win::show_path;
use sourcemanager::wpath::quote_for_shell;

use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::{Screen, Style};
use crate::words;

pub const COMMAND: Command = Command {
    name: "backup",
    group: Group::Safety,
    summary: "기록을 다른 드라이브나 USB에 복사",
    usage: &["sm backup <폴더>"],
    takes: Takes::Words(1),
    options: &[],
    notes: "<폴더> 안에 프로젝트와 같은 이름의 폴더를 만들어 기록을 모두 복사하고, 사본 전체를 검사합니다.\n\
            같은 폴더에 다시 실행하면 새로 늘어난 기록만 복사합니다.\n\
            저장하지 않은 변경은 복사되지 않습니다.\n\
            \n\
            \x20 sm backup E:\\backup",
    run,
};

pub fn show_step(screen: &mut Screen, step: CopyStep, done: u64, total: u64) {
    let label = match step {
        CopyStep::Copying => "복사하는 중",
        CopyStep::Checking => "사본을 검사하는 중",
    };
    screen.progress(label, done, total);
}

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let paths = arguments.word_paths();
    let folder = paths
        .first()
        .filter(|folder| !folder.as_os_str().is_empty())
        .ok_or_else(|| misused("백업할 곳을 적으세요. 예: sm backup E:\\backup"))?;
    let repo = open_repo()?;
    let outcome = repo.backup(folder, &mut |step, done, total| {
        show_step(screen, step, done, total);
    })?;
    let place = show_path(&outcome.place);
    screen.line(format!("백업했습니다: {place}"));
    screen.line(if outcome.copied_bytes == 0 {
        "새로 늘어난 기록은 없습니다.".to_owned()
    } else if outcome.is_new {
        format!(
            "기록 {}를 모두 복사했습니다.",
            words::size(outcome.copied_bytes)
        )
    } else {
        format!(
            "새로 늘어난 기록 {}만 복사했습니다.",
            words::size(outcome.copied_bytes)
        )
    });
    screen.line("사본 전체를 검사했고, 온전합니다.");
    if outcome.check.has_only_traces() {
        screen.line(words::ONLY_TRACES);
    }

    if outcome.unsaved_changes > 0 {
        screen.blank();
        let text = format!(
            "저장하지 않은 변경 {}개는 사본에 없습니다.",
            outcome.unsaved_changes
        );
        screen.line(screen.paint(Style::Notice, &text));
        screen.line("함께 백업하려면 sm commit으로 저장한 뒤 다시 백업하세요.");
    }

    words::say_unreadable(screen, &repo, &outcome.unreadable);
    let clone = format!("sm clone {} <새 폴더>", quote_for_shell(place));
    screen.hints(&[("이 사본에서 되살리려면", &clone)]);
    Ok(Ending::Finished)
}
