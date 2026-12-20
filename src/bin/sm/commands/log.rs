use sourcemanager::Result;
use sourcemanager::repo::LogOptions;
use sourcemanager::text::json::Json;

use crate::arguments::{Arguments, JSON, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::records::explain_unknown_record;
use crate::screen::Screen;
use crate::{fields, words};

const COUNT: &str = "-n";

pub const COMMAND: Command = Command {
    name: "log",
    group: Group::History,
    summary: "commit 목록 보기",
    usage: &["sm log [-n 개수] [<기록>] [--json] [-- 파일…]"],
    takes: Takes::RecordsThenFiles(1),
    options: &[
        Opt {
            name: COUNT,
            value: Some("개수"),
            summary: "최근 것부터 그만큼만 보여 줍니다",
        },
        JSON,
    ],
    notes: "최근 commit부터 번호, 시각, 설명을 한 줄씩 보여 줍니다.\n\
            <기록>을 적으면 거기서부터, -- 뒤에 파일을 적으면 그 파일을 바꾼 commit만 보여 줍니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let typed_count = arguments.value(COUNT)?;
    let limit = typed_count.as_deref().map(parse_count).transpose()?;
    let from = arguments.word(0)?;
    let options = LogOptions {
        paths: repo.paths(&arguments.files())?,
        limit,
        from,
    };
    let names = options.from.as_slice();
    if arguments.has(JSON.name) {
        let mut commits = Vec::new();
        repo.log(&options, &mut |entry| {
            commits.push(fields::commit(&entry));
            Ok(true)
        })
        .map_err(|error| explain_unknown_record(error, COMMAND.name, names))?;
        screen.json(&Json::Object(vec![("commits", Json::Array(commits))]));
        return Ok(Ending::Finished);
    }

    let is_filtered = !options.paths.is_empty();
    let mut is_any_shown = false;
    repo.log(&options, &mut |entry| {
        is_any_shown = true;
        screen.line(words::commit_row(screen, &entry));
        if is_filtered {
            screen.flush();
        } else {
            screen.flush_if_late();
        }

        Ok(!screen.is_closed())
    })
    .map_err(|error| explain_unknown_record(error, COMMAND.name, names))?;
    if !is_any_shown && is_filtered {
        screen.line("그 파일을 바꾼 commit이 없습니다. 이름이 맞는지 확인하세요.");
    } else if !is_any_shown {
        screen.line("아직 commit이 없습니다.");
        screen.hints(&[("첫 저장을 하려면", "sm commit -m \"첫 저장\"")]);
    }

    Ok(Ending::Finished)
}

fn parse_count(typed: &str) -> Result<usize> {
    typed
        .parse()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| {
            misused(format!(
                "-n 뒤에는 1 이상의 수를 적으세요: {typed}\n예: sm log -n 20"
            ))
        })
}
