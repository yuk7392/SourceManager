use sourcemanager::repo::{Change, ChangeKind, LogEntry};
use sourcemanager::store::{Id, Timestamp};
use sourcemanager::text::json::Json;
use sourcemanager::wpath::WPath;
use sourcemanager::{Error, ErrorKind};

use crate::time;

pub fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

pub fn count(value: impl TryInto<i64>) -> Json {
    Json::Int(value.try_into().unwrap_or(i64::MAX))
}

pub fn path(value: &WPath) -> Json {
    Json::Wtf8(value.as_bytes().to_vec())
}

pub fn list<T>(values: impl IntoIterator<Item = T>, describe: impl Fn(T) -> Json) -> Json {
    Json::Array(values.into_iter().map(describe).collect())
}

pub fn optional<T>(value: Option<T>, describe: impl FnOnce(T) -> Json) -> Json {
    value.map_or(Json::Null, describe)
}

pub fn id(value: &Id) -> Json {
    optional(Some(value).filter(|id| !id.is_none()), |id| {
        text(id.to_string())
    })
}

pub fn time(value: &Timestamp) -> Json {
    Json::Object(vec![
        ("unix_ms", Json::Int(value.unix_ms)),
        ("iso_8601", text(time::iso_8601(value))),
    ])
}

pub fn kind(value: ChangeKind) -> Json {
    text(match value {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
    })
}

pub fn change(value: &Change) -> Json {
    Json::Object(vec![
        ("path", path(&value.path)),
        ("kind", kind(value.kind)),
    ])
}

pub fn commit(value: &LogEntry) -> Json {
    Json::Object(vec![
        ("id", id(&value.id)),
        ("time", time(&value.commit.time)),
        ("message", text(&value.commit.message)),
        ("parents", list(&value.commit.parents, id)),
        ("branches", list(&value.branches, text)),
        ("is_head", Json::Bool(value.is_head)),
    ])
}

pub fn error(value: &Error) -> Json {
    let kind = match value.kind {
        ErrorKind::Stopped => "stopped",
        ErrorKind::Usage => "usage",
        ErrorKind::Io => "io",
        ErrorKind::Damaged => "damaged",
        ErrorKind::Unsettled => "unsettled",
    };
    Json::Object(vec![
        ("kind", text(kind)),
        ("message", text(&value.message)),
    ])
}
