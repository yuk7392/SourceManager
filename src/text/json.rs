#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Wtf8(Vec<u8>),
    Array(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

impl Json {
    pub fn write(&self) -> String {
        let mut output = String::new();
        self.write_to(&mut output);
        output
    }

    fn write_to(&self, output: &mut String) {
        match self {
            Json::Null => output.push_str("null"),
            Json::Bool(true) => output.push_str("true"),
            Json::Bool(false) => output.push_str("false"),
            Json::Int(number) => output.push_str(&number.to_string()),
            Json::Str(text) => write_wtf8(text.as_bytes(), output),
            Json::Wtf8(bytes) => write_wtf8(bytes, output),
            Json::Array(items) => {
                output.push('[');

                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }

                    item.write_to(output);
                }

                output.push(']');
            }
            Json::Object(fields) => {
                output.push('{');

                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }

                    write_wtf8(name.as_bytes(), output);
                    output.push(':');
                    value.write_to(output);
                }

                output.push('}');
            }
        }
    }
}

fn write_wtf8(bytes: &[u8], output: &mut String) {
    output.reserve(bytes.len() + 2);
    output.push('"');

    let mut rest = bytes;

    while let Some(chunk) = rest.utf8_chunks().next() {
        for character in chunk.valid().chars() {
            write_character(character, output);
        }

        rest = &rest[chunk.valid().len()..];

        if let Some(surrogate) = leading_surrogate(rest) {
            write_unit(surrogate, output);
            rest = &rest[3..];
        } else if !chunk.invalid().is_empty() {
            write_unit(0xFFFD, output);
            rest = &rest[chunk.invalid().len()..];
        }
    }

    output.push('"');
}

fn leading_surrogate(bytes: &[u8]) -> Option<u16> {
    match bytes {
        [0xED, second @ 0xA0..=0xBF, third @ 0x80..=0xBF, ..] => {
            Some(0xD000 | u16::from(second & 0x3F) << 6 | u16::from(third & 0x3F))
        }
        _ => None,
    }
}

fn write_character(character: char, output: &mut String) {
    match character {
        '"' => output.push_str("\\\""),
        '\\' => output.push_str("\\\\"),
        '\n' => output.push_str("\\n"),
        '\r' => output.push_str("\\r"),
        '\t' => output.push_str("\\t"),
        ' '..='~' => output.push(character),
        _ => {
            for unit in character.encode_utf16(&mut [0; 2]) {
                write_unit(*unit, output);
            }
        }
    }
}

fn write_unit(unit: u16, output: &mut String) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";

    output.push_str("\\u");

    for shift in [12, 8, 4, 0] {
        output.push(char::from(DIGITS[usize::from(unit >> shift & 0xF)]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_kind_of_value() {
        let value = Json::Object(vec![
            ("nothing", Json::Null),
            (
                "flags",
                Json::Array(vec![Json::Bool(true), Json::Bool(false)]),
            ),
            ("least", Json::Int(i64::MIN)),
            ("empty_list", Json::Array(Vec::new())),
            ("empty_object", Json::Object(Vec::new())),
            ("empty_text", Json::Str(String::new())),
        ]);

        assert_eq!(
            value.write(),
            "{\"nothing\":null,\"flags\":[true,false],\"least\":-9223372036854775808,\
             \"empty_list\":[],\"empty_object\":{},\"empty_text\":\"\"}"
        );
    }

    #[test]
    fn escapes_everything_outside_printable_ascii() {
        let text = Json::Str("한\"\\\n\r\t\u{0}\u{1f}\u{7f}\u{1F600} /".to_string());

        assert_eq!(
            text.write(),
            "\"\\uD55C\\\"\\\\\\n\\r\\t\\u0000\\u001F\\u007F\\uD83D\\uDE00 /\""
        );
    }

    #[test]
    fn keeps_unpaired_surrogates_and_marks_broken_bytes() {
        let cases: [(&[u8], &str); 6] = [
            (b"a\xED\xA0\x80b", "\"a\\uD800b\""),
            (b"\xED\xBF\xBF", "\"\\uDFFF\""),
            (b"\xED\xA0\xBD\xED\xB8\x80", "\"\\uD83D\\uDE00\""),
            (b"\xED\xA0", "\"\\uFFFD\\uFFFD\""),
            (b"x\xFFy", "\"x\\uFFFDy\""),
            (b"\xED\x95\x9C", "\"\\uD55C\""),
        ];

        for (bytes, expected) in cases {
            assert_eq!(Json::Wtf8(bytes.to_vec()).write(), expected);
        }
    }

    #[test]
    fn output_is_ascii_for_every_scalar_value() {
        for code in (0..=0x10_FFFF).step_by(7) {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let written = Json::Str(character.to_string()).write();

            assert!(written.bytes().all(|byte| (b' '..=b'~').contains(&byte)));
        }
    }
}
