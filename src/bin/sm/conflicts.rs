use sourcemanager::repo::{ConflictStatus, MergeStatus, Repo};

use crate::screen::{Screen, Style};
use crate::words;

fn is_open(conflict: &&ConflictStatus) -> bool {
    !conflict.is_resolved
}

pub const ALL_RESOLVED: &str = "모두 해결했습니다. 이제 저장하면 병합이 끝납니다.";
pub const HOW_TO_FINISH: (&str, &str) = ("병합을 끝내려면", "sm commit -m \"설명\"");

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
        let note = describe(conflict, &merge.branch);
        screen.line(format!("  {word}  {path}{note}"));
    }
}

fn describe(conflict: &ConflictStatus, branch: &str) -> String {
    let reason = if conflict.is_deleted_by_us {
        "지금 브랜치에서는 지운 파일".to_owned()
    } else if conflict.is_deleted_by_them {
        format!("{branch} 쪽에서는 지운 파일")
    } else if conflict.has_marks || conflict.is_resolved {
        return String::new();
    } else {
        "줄 단위로 합칠 수 없는 파일".to_owned()
    };
    if conflict.is_resolved {
        return format!("  ({reason})");
    }

    let placed = if conflict.is_deleted_by_us {
        branch
    } else {
        "지금 브랜치"
    };
    format!("  ({reason}. {placed}의 내용을 넣어 두었습니다)")
}

pub fn guide(screen: &mut Screen, repo: &Repo, merge: &MergeStatus) {
    let mut open = merge.conflicts.iter().filter(is_open);
    let marked = open.clone().find(|conflict| conflict.has_marks);
    let unmarked = open.find(|conflict| !conflict.has_marks);
    if marked.is_none() && unmarked.is_none() {
        screen.blank();
        screen.line(ALL_RESOLVED);
        screen.hints(&[HOW_TO_FINISH]);
    } else {
        explain_steps(screen, repo, &merge.branch, marked, unmarked);
    }

    let label = match merge.undo_count {
        None | Some(1) => "병합을 그만두려면".to_owned(),
        Some(count) => format!("병합을 그만두려면 ({count}번 실행)"),
    };
    screen.hints(&[(&label, "sm undo")]);
}

fn show_command(screen: &mut Screen, command: &str, note: &str) {
    let command = screen.paint(Style::Place, command);
    screen.line(format!("       {command}{note}"));
}

fn show_sides(screen: &mut Screen, resolve: &str, conflict: &ConflictStatus, branch: &str) {
    const DELETED: &str = "지운 상태로 둠";
    let ours = if conflict.is_deleted_by_us {
        DELETED
    } else {
        "지금 브랜치의 내용"
    };
    let theirs = if conflict.is_deleted_by_them {
        DELETED.to_owned()
    } else {
        format!("{branch}의 내용")
    };
    show_command(
        screen,
        &format!("{resolve} --ours"),
        &format!("     {ours}"),
    );
    show_command(
        screen,
        &format!("{resolve} --theirs"),
        &format!("   {theirs}"),
    );
}

fn explain_steps(
    screen: &mut Screen,
    repo: &Repo,
    branch: &str,
    marked: Option<&ConflictStatus>,
    unmarked: Option<&ConflictStatus>,
) {
    let resolve = |conflict: &ConflictStatus| {
        let path = repo.show_path(&conflict.path);
        format!("sm resolve {path}")
    };
    let mut step = 1;
    screen.blank();
    screen.line("이렇게 끝냅니다.");
    if let Some(conflict) = marked {
        screen.line(
            "  1. 충돌한 파일을 열어 <<<<<<< 줄부터 >>>>>>> 줄까지를 맞는 내용으로 고칩니다.",
        );
        screen.line("  2. 다 고친 파일을 알립니다.");
        show_command(screen, &resolve(conflict), "");
        screen.line("     고치는 대신 한쪽 내용을 통째로 쓸 수도 있습니다.");
        show_sides(screen, &resolve(conflict), conflict, branch);
        step = 3;
    }

    if let Some(conflict) = unmarked {
        let which = if marked.is_some() {
            "충돌 표시가 없는 파일은 "
        } else {
            ""
        };
        screen.line(format!("  {step}. {which}어느 쪽 내용을 쓸지 고릅니다."));
        show_sides(screen, &resolve(conflict), conflict, branch);
        screen.line("     직접 고치거나 지웠으면 그렇게 했다고 알립니다.");
        show_command(screen, &resolve(conflict), "");
        step += 1;
    }

    screen.line(format!("  {step}. 모두 해결하면 저장합니다."));
    show_command(screen, "sm commit -m \"설명\"", "");
}
