use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::win::{self, show_path};
use crate::wpath::{self, WPath};
use crate::{Error, ErrorKind, Result};

#[derive(Clone)]
struct Parts {
    volume: Vec<u16>,
    names: Vec<Vec<u8>>,
}

fn encode(text: &OsStr) -> Vec<u8> {
    wpath::from_wide(&text.encode_wide().collect::<Vec<_>>())
}

fn volume_of(prefix: Prefix) -> Vec<u16> {
    let text = match prefix {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            vec![letter.to_ascii_uppercase(), b':']
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            [b"//", encode(server).as_slice(), b"/", &encode(share)].concat()
        }
        Prefix::Verbatim(name) | Prefix::DeviceNS(name) => encode(name),
    };
    wpath::fold(&text)
}

fn walk(mut parts: Parts, path: &Path) -> Option<Parts> {
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let volume = volume_of(prefix.kind());
                if volume != parts.volume {
                    parts.names.clear();
                }

                parts.volume = volume;
            }
            Component::RootDir => parts.names.clear(),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.names.pop()?;
            }
            Component::Normal(name) => parts.names.push(encode(name)),
        }
    }

    Some(parts)
}

pub fn inside(roots: &[&Path], start: &Path, typed: &Path) -> Result<WPath> {
    if typed.as_os_str().is_empty() {
        return Err(Error::new(
            ErrorKind::Usage,
            "빈 경로는 쓸 수 없습니다. 지금 폴더 전체를 뜻하면 . 을 적으세요.",
        ));
    }

    let nowhere = Parts {
        volume: Vec::new(),
        names: Vec::new(),
    };
    let outside = || {
        Error::new(
            ErrorKind::Usage,
            format!("프로젝트 폴더 안의 경로가 아닙니다: {}", show_path(typed)),
        )
    };
    let as_typed = walk(nowhere.clone(), start).and_then(|start| walk(start, typed));
    let names_inside = |target: &Parts| {
        roots.iter().find_map(|root| {
            let root = walk(nowhere.clone(), root)?;
            let is_inside =
                root.volume == target.volume
                    && target.names.len() >= root.names.len()
                    && root.names.iter().zip(&target.names).all(|(left, right)| {
                        left == right || wpath::fold(left) == wpath::fold(right)
                    });
            is_inside.then(|| target.names[root.names.len()..].to_vec())
        })
    };
    let names = as_typed
        .and_then(|target| names_inside(&target))
        .or_else(|| {
            let actual = with_real_folder(&start.join(typed))?;
            names_inside(&walk(nowhere.clone(), &actual)?)
        })
        .ok_or_else(outside)?;
    let mut path = WPath::root();
    for name in names {
        path = path.join(&name).ok_or_else(|| {
            Error::new(
                ErrorKind::Usage,
                format!("파일 이름으로 쓸 수 없는 경로입니다: {}", show_path(typed)),
            )
        })?;
    }

    Ok(path)
}

fn with_real_folder(path: &Path) -> Option<PathBuf> {
    let whole = std::path::absolute(path).ok()?;
    let folder = whole.ancestors().find(|dir| dir.is_dir())?;
    let rest = whole.strip_prefix(folder).ok()?;
    Some(win::resolve_root(folder).ok()?.join(rest))
}

pub fn with_long_names(root: &Path, path: WPath) -> WPath {
    const MARK: u8 = b'~';
    if !path.as_bytes().contains(&MARK) {
        return path;
    }

    let mut long = WPath::root();
    for name in path.components() {
        let as_typed = long.join(name).unwrap_or_default();
        let found = Some(name)
            .filter(|name| name.contains(&MARK))
            .and_then(|_| long_name_of_dir(root, &long, &as_typed));
        long = found.unwrap_or(as_typed);
    }

    long
}

fn long_name_of_dir(root: &Path, parent: &WPath, dir: &WPath) -> Option<WPath> {
    let place = dir.under(root);
    if !place.is_dir() {
        return None;
    }

    let actual = win::resolve_root(&place).ok()?;
    let is_beside = actual.parent()? == win::resolve_root(&parent.under(root)).ok()?;
    if !is_beside {
        return None;
    }

    parent.join(&encode(actual.file_name()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(start: &str, typed: &str) -> Option<String> {
        let roots = [Path::new(r"C:\Work\Pro"), Path::new(r"\\?\D:\real.")];
        inside(&roots, Path::new(start), Path::new(typed))
            .ok()
            .map(|path| path.to_string())
    }

    #[test]
    fn typed_paths_become_project_paths() {
        let start = r"c:\work\pro\src";
        assert_eq!(resolve(start, "a.txt").unwrap(), "src/a.txt");
        assert_eq!(resolve(start, r".\x\..\b.").unwrap(), "src/b.");
        assert_eq!(resolve(start, "..").unwrap(), "");
        assert_eq!(resolve(start, r"C:\WORK\PRO\가\나").unwrap(), "가/나");
        assert_eq!(resolve(start, r"D:\real.\q").unwrap(), "q");
        assert_eq!(resolve(start, r"\work\pro\q").unwrap(), "q");
        assert_eq!(resolve(start, r"..\..\other"), None);
        assert_eq!(resolve(start, r"C:\Work\Project"), None);
        assert_eq!(resolve(start, "a:b"), None);
        assert_eq!(resolve(start, ""), None);
        assert_eq!(resolve(start, r"..\..\..\..\.."), None);
    }
}
