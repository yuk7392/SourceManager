use std::io;

use super::layout::{Layout, show};
use crate::error::describe_io;
use crate::{Error, ErrorKind, wpath};

pub fn damaged_record() -> Error {
    Error::damaged(
        "저장된 기록이 손상되었습니다. `sm verify`로 영향받은 commit과 파일을 확인하세요.",
    )
}

pub fn damaged_store(layout: &Layout) -> Error {
    Error::damaged(format!(
        "기록이 손상되어 열 수 없습니다. 백업 사본이 있으면 `sm clone <사본> <새 폴더>`로 되살리세요: {}",
        show(layout.root())
    ))
}

pub fn damaged_journal(layout: &Layout) -> Error {
    Error::damaged(format!(
        "끊긴 명령의 정보가 손상되어 되돌릴 수 없습니다. 저장하지 않은 내용이 남아 있을 수 있으니 `.sm` 폴더를 지우거나 고치지 마세요. 백업 사본이 있으면 `sm clone <사본> <새 폴더>`로 되살리세요: {}",
        show(layout.root())
    ))
}

pub fn damaged_copy(copy: &Layout) -> Error {
    Error::damaged(format!(
        "사본이 손상되어 이어서 백업할 수 없습니다. 다른 폴더에 새로 백업하세요: {}",
        show(copy.root())
    ))
}

pub fn unsettled(error: &io::Error) -> Error {
    Error::new(
        ErrorKind::Unsettled,
        format!(
            "명령이 저장되었는지 확인하지 못했습니다. 드라이브를 확인한 뒤 `sm status`로 지금 상태를 확인하세요. ({})",
            describe_io(error)
        ),
    )
}

pub fn internal(what: &str) -> Error {
    Error::stopped(format!("프로그램 안에서 문제가 생겨 멈췄습니다 ({what})"))
}

pub fn name_too_long(name: &[u8]) -> Error {
    Error::stopped(format!(
        "이름이 너무 길어 저장할 수 없습니다: {}",
        wpath::to_display(name)
    ))
}

pub fn too_many_files() -> Error {
    Error::stopped("파일이 너무 많아 저장할 수 없습니다.")
}
