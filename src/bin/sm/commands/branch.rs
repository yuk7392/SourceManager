use sourcemanager::Result;
use sourcemanager::repo::BranchInfo;
use sourcemanager::text::json::Json;
use sourcemanager::wpath::quote_for_shell;

use crate::arguments::{Arguments, JSON, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::{Screen, Style};
use crate::{fields, words};

const DELETE: &str = "-d";
const DELETE_ANYWAY: &str = "-D";

pub const COMMAND: Command = Command {
    name: "branch",
    group: Group::Branches,
    summary: "브랜치 목록 보기, 만들기, 지우기",
    usage: &[
        "sm branch [<이름> [<기록>]]",
        "sm branch -d <이름>",
        "sm branch [--json]",
    ],
    takes: Takes::Words(2),
    options: &[
        Opt {
            name: DELETE,
            value: Some("<이름>"),
            summary: "브랜치를 지웁니다. 합치지 않은 commit이나 보관된 변경이 있으면 멈춥니다",
        },
        Opt {
            name: DELETE_ANYWAY,
            value: Some("<이름>"),
            summary: "합치지 않은 commit이나 보관된 변경이 있어도 지웁니다",
        },
        JSON,
    ],
    notes: "이름을 적지 않으면 목록을 보여 줍니다. 이름을 적으면 브랜치를 만들고, 옮겨 가지는 않습니다.\n\
            <기록>을 함께 적으면 마지막 commit 대신 거기서 갈라집니다.\n\
            만들거나 지운 것은 sm undo로 취소할 수 있습니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    if arguments.has(DELETE) && arguments.has(DELETE_ANYWAY) {
        return Err(misused("-d와 -D는 함께 쓸 수 없습니다."));
    }

    let name = arguments.word(0)?;
    let is_force = arguments.has(DELETE_ANYWAY);
    let deleted = arguments.value(if is_force { DELETE_ANYWAY } else { DELETE })?;
    let wants_json = arguments.has(JSON.name);
    if wants_json && (name.is_some() || deleted.is_some()) {
        return Err(misused("--json은 브랜치 목록을 볼 때만 쓸 수 있습니다."));
    }

    match (name, deleted) {
        (None, None) => list(wants_json, screen),
        (Some(name), None) => create(&name, arguments.word(1)?.as_deref(), screen),
        (None, Some(name)) => delete(&name, is_force, screen),
        (Some(surplus), Some(_)) => Err(misused(format!(
            "브랜치는 한 번에 하나만 지울 수 있습니다: {surplus}"
        ))),
    }
}

fn create(name: &str, at: Option<&str>, screen: &mut Screen) -> Result<Ending> {
    let commit = open_repo()?.create_branch(name, at)?;
    let id = screen.paint(Style::Notice, &commit.short());
    screen.line(format!("{name} 브랜치를 만들었습니다. ({id}에서 갈라짐)"));
    let switch = format!("sm switch {}", quote_for_shell(name.to_owned()));
    screen.hints(&[("이 브랜치로 옮기려면", &switch)]);
    Ok(Ending::Finished)
}

fn delete(name: &str, is_force: bool, screen: &mut Screen) -> Result<Ending> {
    open_repo()?.delete_branch(name, is_force)?;
    screen.line(format!("{name} 브랜치를 지웠습니다."));
    screen.hints(&[("지운 브랜치를 되살리려면", "sm undo")]);
    Ok(Ending::Finished)
}

fn list(wants_json: bool, screen: &mut Screen) -> Result<Ending> {
    let branches = open_repo()?.branches()?;
    if wants_json {
        let branches = fields::list(&branches, describe);
        screen.json(&Json::Object(vec![("branches", branches)]));
        return Ok(Ending::Finished);
    }

    let longest = branches.iter().map(|branch| words::width(&branch.name));
    let longest = longest.max().unwrap_or_default();
    for branch in &branches {
        show(screen, branch, longest);
    }

    screen.blank();
    screen.line("* 표시가 지금 브랜치입니다.");
    Ok(Ending::Finished)
}

fn show(screen: &mut Screen, branch: &BranchInfo, longest: usize) {
    let mark = if branch.is_current { '*' } else { ' ' };
    let name = words::pad(&branch.name, longest);
    let name = if branch.is_current {
        screen.paint(Style::Good, &name)
    } else {
        name
    };
    let last = match &branch.commit {
        Some(commit) => format!(
            "{}  {}  {}",
            screen.paint(Style::Notice, &branch.id.short()),
            words::when(screen, &commit.time),
            words::first_line(&commit.message)
        ),
        None => "(아직 commit이 없습니다)".to_owned(),
    };
    let shelved = if branch.shelved_changes > 0 {
        let text = format!("  [보관된 변경 {}개]", branch.shelved_changes);
        screen.paint(Style::Place, &text)
    } else {
        String::new()
    };
    screen.line(format!("{mark} {name}  {last}{shelved}"));
}

fn describe(branch: &BranchInfo) -> Json {
    let commit = branch.commit.as_ref();
    Json::Object(vec![
        ("name", fields::text(&branch.name)),
        ("is_current", Json::Bool(branch.is_current)),
        ("commit", fields::id(&branch.id)),
        (
            "time",
            fields::optional(commit, |commit| fields::time(&commit.time)),
        ),
        (
            "message",
            fields::optional(commit, |commit| fields::text(&commit.message)),
        ),
        ("shelved_changes", fields::count(branch.shelved_changes)),
    ])
}
