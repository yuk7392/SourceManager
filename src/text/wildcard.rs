const ANY_LETTERS: u16 = b'*' as u16;
const ONE_LETTER: u16 = b'?' as u16;

pub fn is_wildcard(units: &[u16]) -> bool {
    units.contains(&ANY_LETTERS) || units.contains(&ONE_LETTER)
}

pub fn matches(pattern: &[u16], name: &[u16]) -> bool {
    let mut at_pattern = 0;
    let mut at_name = 0;
    let mut retry = None;
    while at_name < name.len() {
        match pattern.get(at_pattern) {
            Some(&ANY_LETTERS) => {
                at_pattern += 1;
                retry = Some((at_pattern, at_name));
                continue;
            }
            Some(&ONE_LETTER) => {
                at_pattern += 1;
                at_name += letter_length(&name[at_name..]);
                continue;
            }
            Some(unit) if *unit == name[at_name] => {
                at_pattern += 1;
                at_name += 1;
                continue;
            }
            _ => {}
        }

        let Some((after_star, skipped_to)) = retry else {
            return false;
        };
        at_pattern = after_star;
        at_name = skipped_to + 1;
        retry = Some((after_star, at_name));
    }

    pattern[at_pattern..]
        .iter()
        .all(|unit| *unit == ANY_LETTERS)
}

fn letter_length(units: &[u16]) -> usize {
    match units {
        [0xD800..=0xDBFF, 0xDC00..=0xDFFF, ..] => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_as_people_expect() {
        let cases = [
            ("*", "", true),
            ("*", "아무거나.txt", true),
            ("*.txt", "a.txt", true),
            ("*.txt", "a.txt.bak", false),
            ("*.txt", ".txt", true),
            ("a*b*c", "aXbXbc", true),
            ("a*b*c", "aXbX", false),
            ("?.txt", "한.txt", true),
            ("?.txt", "😀.txt", true),
            ("?.txt", ".txt", false),
            ("??", "한", false),
            ("a", "a", true),
            ("a", "ab", false),
            ("", "", true),
            ("*a", "aaab", false),
        ];
        for (pattern, name, expected) in cases {
            let units = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
            assert_eq!(
                matches(&units(pattern), &units(name)),
                expected,
                "{pattern} {name}"
            );
        }
    }
}
