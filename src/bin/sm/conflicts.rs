use sourcemanager::Result;
use sourcemanager::repo::{ConflictStatus, MergeStatus, Repo};

use crate::screen::{Screen, Style};
use crate::words;

fn is_open(conflict: &&ConflictStatus) -> bool {
    !conflict.is_resolved
}

pub fn list(screen: &mut Screen, repo: &Repo, merge: &MergeStatus) {
    let open = merge.conflicts.iter().filter(is_open).count();
    screen.line(format!(
        "충돌한 파일 {}개 (남은 것 {open}개)",
        merge.conflicts.len()
    ));
    for conflict in &merge.conflicts {
        let (word, style) = if conflict.is_resolved {
            ("해결됨", Style::Good)
        } else {
            ("충돌", Style::Bad)
        };
        let word = screen.paint(style, &words::pad(word, 7));
        let path = repo.show_path(&conflict.path);
        let path = screen.clean(&path);
        let deleted = if conflict.is_deleted_by_us {
            "  (지금 브랜치에서는 지운 파일)".to_owned()
        } else if conflict.is_deleted_by_them {
            format!("  ({} 쪽에서는 지운 파일)", merge.branch)
        } else {
            String::new()
        };
        screen.line(format!("  {word}  {path}{deleted}"));
    }
}

pub fn guide(screen: &mut Screen, repo: &Repo, merge: &MergeStatus) -> Result<()> {
    match merge.conflicts.iter().find(is_open) {
        Some(conflict) => {
            let path = repo.show_path(&conflict.path);
            explain_steps(screen, &path, &merge.branch);
        }
        None => {
            screen.blank();
            screen.line("모두 해결했습니다. 이제 저장하면 병합이 끝납니다.");
            screen.hints(&[("병합을 끝내려면", "sm commit -m \"설명\"")]);
        }
    }

    say_how_to_give_up(screen, repo)
}

fn explain_steps(screen: &mut Screen, path: &str, branch: &str) {
    screen.blank();
    screen.line("이렇게 끝냅니다.");
    screen.line("  1. 충돌한 파일을 열어 <<<<<<< 줄부터 >>>>>>> 줄까지를 맞는 내용으로 고칩니다.");
    screen.line("  2. 다 고친 파일을 알립니다.");
    let resolve = format!("sm resolve {path}");
    let command = |screen: &mut Screen, text: &str, note: &str| {
        let text = screen.paint(Style::Place, text);
        screen.line(format!("       {text}{note}"));
    };
    command(screen, &resolve, "");
    screen.line("     고치는 대신 한쪽 내용을 통째로 쓸 수도 있습니다.");
    command(
        screen,
        &format!("{resolve} --ours"),
        "     지금 브랜치의 내용",
    );
    command(
        screen,
        &format!("{resolve} --theirs"),
        &format!("   {branch}의 내용"),
    );
    screen.line("  3. 모두 해결하면 저장합니다.");
    command(screen, "sm commit -m \"설명\"", "");
}

fn say_how_to_give_up(screen: &mut Screen, repo: &Repo) -> Result<()> {
    let commands = repo.undo_list(usize::MAX)?;
    let since_merge = commands.iter().position(|entry| entry.command == "merge");
    let label = match since_merge {
        None | Some(0) => "병합을 그만두려면".to_owned(),
        Some(later) => format!("병합을 그만두려면 ({}번 실행)", later + 1),
    };
    screen.hints(&[(&label, "sm undo")]);
    Ok(())
}
