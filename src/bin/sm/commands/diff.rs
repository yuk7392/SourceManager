use sourcemanager::Result;
use sourcemanager::repo::DiffOptions;
use sourcemanager::text::json::Json;

use crate::arguments::{Arguments, JSON};
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::compared;
use crate::records::explain_unknown_record;
use crate::screen::Screen;

pub const COMMAND: Command = Command {
    name: "diff",
    group: Group::Daily,
    summary: "바뀐 내용을 줄 단위로 보기",
    usage: &["sm diff [<기록> [<기록>]] [-- 파일…]"],
    takes: Takes::RecordsThenFiles(2),
    options: &[JSON],
    notes: "아무것도 적지 않으면 마지막 commit과 지금 폴더를 비교합니다.\n\
            <기록>을 하나 적으면 그 기록과 지금 폴더를, 둘 적으면 앞의 것에서 뒤의 것으로 바뀐 내용을 보여 줍니다.\n\
            앞에 -가 붙은 줄은 없어진 줄, +가 붙은 줄은 새로 생긴 줄입니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let options = DiffOptions {
        from: arguments.word(0)?,
        to: arguments.word(1)?,
        paths: repo.paths(&arguments.files())?,
    };
    let names = arguments.words()?;
    if arguments.has(JSON.name) {
        let mut files = Vec::new();
        repo.diff(&options, &mut |file| {
            files.push(compared::fields(&file));
            Ok(true)
        })
        .map_err(|error| explain_unknown_record(error, COMMAND.name, &names))?;
        screen.json(&Json::Object(vec![("files", Json::Array(files))]));
        return Ok(Ending::Finished);
    }

    let mut count = 0;
    repo.diff(&options, &mut |file| {
        if count > 0 {
            screen.blank();
        }

        count += 1;
        compared::show(screen, &repo, &file);
        screen.flush_if_late();
        Ok(!screen.is_closed())
    })
    .map_err(|error| explain_unknown_record(error, COMMAND.name, &names))?;
    if count == 0 {
        screen.line(if names.is_empty() {
            "저장하지 않은 변경이 없습니다."
        } else {
            "다른 점이 없습니다."
        });
    }

    Ok(Ending::Finished)
}
