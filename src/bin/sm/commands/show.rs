use sourcemanager::Result;
use sourcemanager::store::Id;
use sourcemanager::text::json::Json;

use crate::arguments::{Arguments, JSON};
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::{Screen, Style};
use crate::{compared, fields, words};

pub const COMMAND: Command = Command {
    name: "show",
    group: Group::History,
    summary: "commit 하나의 설명과 바뀐 내용 보기",
    usage: &["sm show [<기록>] [--json]"],
    takes: Takes::Words(1),
    options: &[JSON],
    notes: "<기록>을 적지 않으면 마지막 commit을 보여 줍니다.\n\
            병합으로 생긴 commit은 병합하기 전의 지금 브랜치와 비교해 보여 줍니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let entry = repo.find(arguments.word(0)?.as_deref())?;
    if arguments.has(JSON.name) {
        let mut files = Vec::new();
        repo.show(&entry.commit, &mut |file| {
            files.push(compared::fields(&file));
            Ok(true)
        })?;
        screen.json(&Json::Object(vec![
            ("commit", fields::commit(&entry)),
            ("files", Json::Array(files)),
        ]));
        return Ok(Ending::Finished);
    }

    screen.line(words::commit_row(screen, &entry));
    for line in entry.commit.message.trim().lines().skip(1) {
        screen.line(format!("    {}", screen.clean(line)));
    }

    if entry.commit.parents.len() > 1 {
        let parents: Vec<String> = entry.commit.parents.iter().map(Id::short).collect();
        let text = format!("병합한 commit: {}", parents.join(", "));
        screen.line(screen.paint(Style::Faint, &text));
    }

    let mut is_any_shown = false;
    repo.show(&entry.commit, &mut |file| {
        is_any_shown = true;
        screen.blank();
        compared::show(screen, &repo, &file);
        screen.flush_if_late();
        Ok(!screen.is_closed())
    })?;
    if !is_any_shown {
        screen.blank();
        screen.line("이 commit에서 바뀐 파일이 없습니다.");
    }

    Ok(Ending::Finished)
}
