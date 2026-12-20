use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use sourcemanager::Result;
use sourcemanager::suggest::closest;

use crate::command::{Command, Takes, misused};

pub const SEPARATOR: &str = "--";
pub const HELP_NAMES: [&str; 2] = ["--help", "-h"];
pub const JSON: Opt = Opt {
    name: "--json",
    value: None,
    summary: "결과를 JSON으로 냅니다",
};

pub struct Opt {
    pub name: &'static str,
    pub value: Option<&'static str>,
    pub summary: &'static str,
}

#[derive(Default)]
pub struct Arguments {
    options: Vec<(&'static str, OsString)>,
    words: Vec<OsString>,
    files: Vec<OsString>,
}

const ONE_STEP: &str = "\n저장할 파일을 따로 고르는 단계가 없습니다.";
const ALL_CHANGES: &str = "\n바뀐 파일은 모두 저장되므로 -a 없이 실행하세요: sm commit -m \"설명\"";
const HABITS_FROM_GIT: &[(&str, &str, &str)] = &[
    ("commit", "-a", ALL_CHANGES),
    ("commit", "--all", ALL_CHANGES),
    (
        "commit",
        "--amend",
        "\n방금 한 저장을 고치려면 sm undo로 취소한 뒤 다시 저장하세요.",
    ),
    ("diff", "--staged", ONE_STEP),
    ("diff", "--cached", ONE_STEP),
    ("restore", "--staged", ONE_STEP),
    ("restore", "--source", "\n혹시 이것인가요?  --from"),
    (
        "merge",
        "--abort",
        "\n병합을 그만두려면 sm undo를 실행하세요. 몇 번 실행할지는 sm status에 나옵니다.",
    ),
];

enum Typed {
    Option(&'static Opt, Option<OsString>),
    Word,
}

impl Arguments {
    pub fn mention(options: &[Opt], typed: &[OsString], names: &[&str]) -> bool {
        let mut is_value = false;
        for one in typed.iter().take_while(|one| *one != SEPARATOR) {
            let option = options.iter().find(|option| one == option.name);
            let is_option = option.is_some() || !is_value;
            if is_option && names.iter().any(|name| one == name) {
                return true;
            }

            is_value = option.is_some_and(|option| option.value.is_some());
        }

        false
    }

    pub fn parse(command: &Command, typed: &[OsString]) -> Result<Self> {
        let mut arguments = Self::default();
        let mut rest = typed.iter();
        while let Some(one) = rest.next() {
            if one == SEPARATOR {
                match command.takes {
                    Takes::RecordsThenFiles(_) => arguments.files.extend(rest.cloned()),
                    _ => arguments.words.extend(rest.cloned()),
                }

                break;
            }

            let Typed::Option(option, attached) = recognize(command, one)? else {
                arguments.words.push(one.clone());
                continue;
            };
            let value = match (option.value, attached) {
                (None, None) => OsString::new(),
                (None, Some(_)) => {
                    return Err(misused(format!(
                        "{} 옵션에는 값을 적지 않습니다.",
                        option.name
                    )));
                }
                (Some(_), Some(value)) => value,
                (Some(wanted), None) => rest
                    .next()
                    .filter(|next| command.options.iter().all(|option| *next != option.name))
                    .cloned()
                    .ok_or_else(|| {
                        misused(format!(
                            "{} 뒤에 적을 것이 빠졌습니다: {wanted}",
                            option.name
                        ))
                    })?,
            };
            if option.value.is_some() && arguments.has(option.name) {
                return Err(misused(format!("{} 옵션을 두 번 적었습니다.", option.name)));
            }

            arguments.options.push((option.name, value));
        }

        arguments.refuse_surplus(command)?;
        Ok(arguments)
    }

    fn refuse_surplus(&self, command: &Command) -> Result<()> {
        let most = match command.takes {
            Takes::Words(most) | Takes::RecordsThenFiles(most) => most,
            Takes::Files => return Ok(()),
        };
        let Some(surplus) = self.words.get(most) else {
            return Ok(());
        };
        let surplus = surplus.to_string_lossy();
        Err(misused(match command.takes {
            Takes::RecordsThenFiles(_) => {
                format!("너무 많이 적었습니다: {surplus}\n파일은 -- 뒤에 적으세요.")
            }
            _ => format!("너무 많이 적었습니다: {surplus}"),
        }))
    }

    pub fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(known, _)| *known == name)
    }

    pub fn value(&self, name: &str) -> Result<Option<String>> {
        let found = self.options.iter().find(|(known, _)| *known == name);
        found.map(|(_, value)| as_text(value)).transpose()
    }

    pub fn word(&self, index: usize) -> Result<Option<String>> {
        self.words.get(index).map(|word| as_text(word)).transpose()
    }

    pub fn words(&self) -> Result<Vec<String>> {
        self.words.iter().map(|word| as_text(word)).collect()
    }

    pub fn patterns(&self) -> Result<Vec<String>> {
        let as_pattern = |mut word: String| {
            if word.ends_with('"') {
                word.pop();
                word.push('\\');
            }

            word
        };
        Ok(self.words()?.into_iter().map(as_pattern).collect())
    }

    pub fn word_paths(&self) -> Vec<PathBuf> {
        self.words.iter().map(|word| as_path(word)).collect()
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.iter().map(|file| as_path(file)).collect()
    }
}

fn as_text(typed: &OsStr) -> Result<String> {
    typed.to_str().map(str::to_owned).ok_or_else(|| {
        misused(format!(
            "읽을 수 없는 글자가 들어 있습니다: {}",
            typed.to_string_lossy()
        ))
    })
}

fn as_path(typed: &OsStr) -> PathBuf {
    const QUOTE: u16 = b'"' as u16;
    let units: Vec<u16> = typed.encode_wide().collect();
    let without_quote = units.strip_suffix(&[QUOTE]).unwrap_or(&units);
    PathBuf::from(OsString::from_wide(without_quote))
}

fn recognize(command: &Command, typed: &OsStr) -> Result<Typed> {
    const DASH: u16 = b'-' as u16;
    const EQUALS: u16 = b'=' as u16;
    let units: Vec<u16> = typed.encode_wide().collect();
    if units.first() != Some(&DASH) || units.len() == 1 {
        return Ok(Typed::Word);
    }

    let is_long = units[1] == DASH;
    let name_length = if is_long {
        units.iter().position(|unit| *unit == EQUALS)
    } else {
        Some(2)
    };
    let (name, rest) = units.split_at(name_length.unwrap_or(units.len()));
    let name = String::from_utf16_lossy(name);
    let attached = if is_long {
        rest.get(1..)
    } else {
        Some(rest).filter(|rest| !rest.is_empty())
    };
    let known = command.options.iter().find(|option| option.name == name);
    if let Some(option) = known
        && (is_long || attached.is_none() || option.value.is_some())
    {
        return Ok(Typed::Option(option, attached.map(OsString::from_wide)));
    }

    let typed = typed.to_string_lossy();
    let digits = &typed[1..];
    let is_count = digits.bytes().all(|byte| byte.is_ascii_digit());
    let names = command.options.iter().map(|option| option.name);
    let habit = HABITS_FROM_GIT
        .iter()
        .find(|(where_typed, option, _)| *where_typed == command.name && *option == name);
    let hint = if let Some((_, _, answer)) = habit {
        (*answer).to_owned()
    } else if is_count && command.options.iter().any(|option| option.name == "-n") {
        format!("\n혹시 이것인가요?  -n {digits}")
    } else if let Some(similar) = closest(&name, names) {
        format!("\n혹시 이것인가요?  {similar}")
    } else if command.takes == Takes::Files {
        format!("\n-로 시작하는 파일 이름이면 앞에 ./를 붙이세요: ./{typed}")
    } else {
        String::new()
    };
    Err(misused(format!(
        "sm {}에 없는 옵션입니다: {typed}{hint}",
        command.name
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands;

    fn parse(name: &str, typed: &[&str]) -> Result<Arguments> {
        let typed: Vec<OsString> = typed.iter().map(OsString::from).collect();
        Arguments::parse(commands::find(OsStr::new(name)).unwrap(), &typed)
    }

    fn refusal(name: &str, typed: &[&str]) -> String {
        parse(name, typed).err().unwrap().message
    }

    #[test]
    fn options_and_words_may_come_in_any_order() {
        let parsed = parse("restore", &["a.txt", "--from=HEAD~1", "b c.txt"]).unwrap();
        assert_eq!(parsed.value("--from").unwrap().unwrap(), "HEAD~1");
        assert_eq!(parsed.words().unwrap(), ["a.txt", "b c.txt"]);
        let parsed = parse("restore", &["--from", "HEAD", "--", "--from", "-x"]).unwrap();
        assert_eq!(parsed.words().unwrap(), ["--from", "-x"]);
        let parsed = parse("log", &["-n20", "dev", "--", "가.txt"]).unwrap();
        assert_eq!(parsed.value("-n").unwrap().unwrap(), "20");
        assert_eq!(parsed.words().unwrap(), ["dev"]);
        assert_eq!(parsed.files(), [PathBuf::from("가.txt")]);
        let parsed = parse("commit", &["-m", "- 목록", "-"]).unwrap();
        assert_eq!(parsed.value("-m").unwrap().unwrap(), "- 목록");
        assert_eq!(parsed.words().unwrap(), ["-"]);
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(refusal("commit", &["-m"]).contains("설명"));
        assert!(refusal("commit", &["-m", "--include-large"]).contains("빠졌습니다"));
        assert!(refusal("commit", &["-m", "a", "-m", "b"]).contains("두 번"));
        assert!(refusal("status", &["--jsno"]).contains("--json"));
        assert!(refusal("status", &["--json=1"]).contains("값을 적지"));
        assert!(refusal("status", &["a"]).contains("너무 많이"));
        assert!(refusal("log", &["-20"]).contains("-n 20"));
        assert!(refusal("log", &["a", "b"]).contains("--"));
        assert!(refusal("restore", &["-가.txt"]).contains("./-가.txt"));
    }

    #[test]
    fn a_quote_left_by_a_trailing_backslash_is_dropped() {
        assert_eq!(
            as_path(OsStr::new("E:\\내 사본\"")),
            PathBuf::from("E:\\내 사본")
        );
    }
}
