use std::env;

use sourcemanager::repo::Repo;
use sourcemanager::win::show_path;
use sourcemanager::{Error, Result};

use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes};
use crate::screen::Screen;

pub const COMMAND: Command = Command {
    name: "init",
    group: Group::Daily,
    summary: "지금 폴더의 버전 관리를 시작",
    usage: &["sm init"],
    takes: Takes::Words(0),
    options: &[],
    notes: "지금 폴더에 .sm 폴더를 만들고, 앞으로의 기록을 모두 그 안에 쌓습니다.\n\
            그만두려면 .sm 폴더를 지우면 됩니다. 그때 기록도 함께 없어집니다.",
    run,
};

fn run(_: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let dir = env::current_dir()?;
    let found = Repo::open(&dir).ok();
    let is_here = found.as_ref().is_some_and(|repo| repo.here().is_root());
    if is_here && found.as_ref().is_some_and(|repo| repo.read().is_ok()) {
        return Err(Error::stopped(format!(
            "이미 버전 관리를 시작한 폴더입니다: {}\n지금 상태를 보려면 `sm status`를 실행하세요.",
            show_path(&dir)
        )));
    }

    Repo::init(&dir)?;
    let outer = if is_here {
        dir.parent().and_then(|parent| Repo::open(parent).ok())
    } else {
        found
    };
    screen.line(format!("버전 관리를 시작했습니다: {}", show_path(&dir)));
    if let Some(outer) = outer {
        screen.line(format!(
            "이 폴더는 다른 프로젝트의 안에 있습니다: {}\n\
             여기서 실행하는 sm 명령은 새로 만든 프로젝트에만 쓰입니다.",
            show_path(outer.root())
        ));
    }

    screen.hints(&[
        ("저장될 파일을 보려면", "sm status"),
        ("저장하지 않을 파일이 있으면", "sm ignore <파일이나 패턴>"),
        ("첫 저장을 하려면", "sm commit -m \"첫 저장\""),
    ]);
    Ok(Ending::Finished)
}
