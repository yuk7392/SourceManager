use sourcemanager::Result;
use sourcemanager::repo::{Change, MergeOutcome, Repo};
use sourcemanager::wpath::quote_for_shell;

use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::{Screen, Style};
use crate::{conflicts, words};

pub const COMMAND: Command = Command {
    name: "merge",
    group: Group::Branches,
    summary: "다른 브랜치를 지금 브랜치에 합치기",
    usage: &["sm merge <브랜치>"],
    takes: Takes::Words(1),
    options: &[],
    notes: "두 브랜치가 서로 다른 곳을 고쳤으면 자동으로 합치고 저장까지 끝냅니다.\n\
            같은 곳을 다르게 고쳤으면 충돌한 파일을 알려 줍니다. 고친 뒤 sm resolve와 sm commit으로 끝냅니다.\n\
            저장하지 않은 변경이 있으면 시작하지 않습니다. 잘못 합쳤으면 sm undo로 돌아갑니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let name = arguments
        .word(0)?
        .ok_or_else(|| misused("합칠 브랜치를 적으세요."))?;
    let repo = open_repo()?;
    match repo.merge(&name, None)? {
        MergeOutcome::AlreadyMerged => {
            screen.line(format!(
                "{name}의 내용은 이미 모두 들어 있습니다. 바뀐 것은 없습니다."
            ));
            say_kept_changes(screen, &repo, &name)?;
            Ok(Ending::Finished)
        }
        MergeOutcome::FastForward { to, changes, .. } => {
            let id = screen.paint(Style::Notice, &to.short());
            screen.line(format!("{name}의 내용을 합쳤습니다: {id}"));
            say_changes(screen, &repo, &changes);
            say_kept_changes(screen, &repo, &name)?;
            Ok(Ending::Finished)
        }
        MergeOutcome::Merged { commit, changes } => {
            let id = screen.paint(Style::Notice, &commit.short());
            screen.line(format!("{name}의 내용을 합치고 저장했습니다: {id}"));
            say_changes(screen, &repo, &changes);
            say_kept_changes(screen, &repo, &name)?;
            Ok(Ending::Finished)
        }
        MergeOutcome::Conflicted { .. } => {
            let text = "양쪽에서 같은 곳을 다르게 고쳐서 병합이 아직 끝나지 않았습니다.";
            screen.line(screen.paint(Style::Bad, text));
            screen.blank();
            if let Some(merge) = repo.status()?.merge {
                conflicts::list(screen, &repo, &merge);
                conflicts::guide(screen, &repo, &merge)?;
            }

            say_kept_changes(screen, &repo, &name)?;

            Ok(Ending::NeedsAttention)
        }
    }
}

fn say_kept_changes(screen: &mut Screen, repo: &Repo, name: &str) -> Result<()> {
    let count = repo.shelved_changes_of(name)?;
    if count > 0 {
        screen.blank();
        screen.line(format!(
            "{name} 브랜치에 보관된, 저장하지 않은 변경 {count}개는 합치지 않았습니다."
        ));
        screen.hints(&[(
            "그 변경을 보려면",
            &format!("sm switch {}", quote_for_shell(name.to_owned())),
        )]);
    }

    Ok(())
}

fn say_changes(screen: &mut Screen, repo: &Repo, changes: &[Change]) {
    if !changes.is_empty() {
        screen.line(words::count_changes(changes));
        words::list_changes(screen, repo, changes, words::FEW);
    }

    screen.hints(&[("병합하기 전으로 돌아가려면", "sm undo")]);
}
