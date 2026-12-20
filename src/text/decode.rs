const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
const UTF16_LE_BOM: &[u8] = b"\xFF\xFE";
const UTF16_BE_BOM: &[u8] = b"\xFE\xFF";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Cp949,
    Binary,
}

pub fn detect(data: &[u8]) -> Encoding {
    if data.starts_with(UTF16_LE_BOM) {
        Encoding::Utf16Le
    } else if data.starts_with(UTF16_BE_BOM) {
        Encoding::Utf16Be
    } else if data.contains(&0) {
        Encoding::Binary
    } else if data.starts_with(UTF8_BOM) {
        Encoding::Utf8Bom
    } else if std::str::from_utf8(data).is_ok() {
        Encoding::Utf8
    } else if cp949::is_valid(data) {
        Encoding::Cp949
    } else {
        Encoding::Binary
    }
}

pub fn decode(data: &[u8], encoding: Encoding) -> String {
    match encoding {
        Encoding::Utf8 | Encoding::Binary => lossy_utf8(data),
        Encoding::Utf8Bom => lossy_utf8(data.strip_prefix(UTF8_BOM).unwrap_or(data)),
        Encoding::Utf16Le => decode_utf16(
            data.strip_prefix(UTF16_LE_BOM).unwrap_or(data),
            u16::from_le_bytes,
        ),
        Encoding::Utf16Be => decode_utf16(
            data.strip_prefix(UTF16_BE_BOM).unwrap_or(data),
            u16::from_be_bytes,
        ),
        Encoding::Cp949 => cp949::decode(data).unwrap_or_else(|| lossy_utf8(data)),
    }
}

fn lossy_utf8(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

fn decode_utf16(data: &[u8], unit_from: fn([u8; 2]) -> u16) -> String {
    let (pairs, leftover) = data.as_chunks::<2>();
    let units = pairs.iter().map(|&pair| unit_from(pair));
    let mut text: String = char::decode_utf16(units)
        .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();

    if !leftover.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }

    text
}

mod cp949 {
    use std::ptr;

    const CODE_PAGE: u32 = 949;
    const FAIL_ON_INVALID: u32 = 0x8;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            input: *const u8,
            input_length: i32,
            output: *mut u16,
            output_capacity: i32,
        ) -> i32;
    }

    pub fn is_valid(data: &[u8]) -> bool {
        data.is_empty() || wide_length(data, FAIL_ON_INVALID).is_some()
    }

    pub fn decode(data: &[u8]) -> Option<String> {
        if data.is_empty() {
            return Some(String::new());
        }

        let length = wide_length(data, 0)?;
        let mut wide = vec![0_u16; usize::try_from(length).ok()?];
        let written = convert(data, 0, &mut wide)?;

        Some(String::from_utf16_lossy(
            &wide[..usize::try_from(written).ok()?],
        ))
    }

    fn wide_length(data: &[u8], flags: u32) -> Option<i32> {
        convert(data, flags, &mut [])
    }

    fn convert(data: &[u8], flags: u32, output: &mut [u16]) -> Option<i32> {
        let input_length = i32::try_from(data.len()).ok()?;
        let output_capacity = i32::try_from(output.len()).ok()?;
        let output_start = if output.is_empty() {
            ptr::null_mut()
        } else {
            output.as_mut_ptr()
        };
        let written = unsafe {
            MultiByteToWideChar(
                CODE_PAGE,
                flags,
                data.as_ptr(),
                input_length,
                output_start,
                output_capacity,
            )
        };

        (written > 0).then_some(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANGUL_CP949: &[u8] = b"\xC7\xD1\xB1\xDB 123\r\n";
    const EXTENDED_CP949: &[u8] = b"\x8C\x63\xB9\xE6\xB0\xA2\xC7\xCF";

    #[test]
    fn detects_in_the_agreed_order() {
        let cases: [(&[u8], Encoding); 15] = [
            (b"", Encoding::Utf8),
            (b"plain\r\n", Encoding::Utf8),
            ("한글".as_bytes(), Encoding::Utf8),
            (b"a\0b", Encoding::Binary),
            (b"\xEF\xBB\xBFabc", Encoding::Utf8Bom),
            (b"\xEF\xBB\xBFa\0", Encoding::Binary),
            (b"\xFF\xFEa\0", Encoding::Utf16Le),
            (b"\xFE\xFF\0a", Encoding::Utf16Be),
            (HANGUL_CP949, Encoding::Cp949),
            (EXTENDED_CP949, Encoding::Cp949),
            (b"\xC7\xD1\0", Encoding::Binary),
            (b"\xC7", Encoding::Binary),
            (b"\xC7\xD1\xB1", Encoding::Binary),
            (b"\xC7\x20", Encoding::Binary),
            (b"\x89PNG\r\n\x1A\n\0\0\0\rIHDR", Encoding::Binary),
        ];

        for (data, expected) in cases {
            assert_eq!(detect(data), expected, "{data:02X?}");
        }
    }

    #[test]
    fn decodes_each_encoding_to_readable_text() {
        assert_eq!(decode(HANGUL_CP949, Encoding::Cp949), "한글 123\r\n");
        assert_eq!(decode(EXTENDED_CP949, Encoding::Cp949), "똠방각하");
        assert_eq!(decode(b"\xEF\xBB\xBF\xED\x95\x9C", Encoding::Utf8Bom), "한");
        assert_eq!(decode(b"\xED\x95\x9C", Encoding::Utf8Bom), "한");
        assert_eq!(decode(b"\xFF\xFE\x5C\xD5\x0A\0", Encoding::Utf16Le), "한\n");
        assert_eq!(decode(b"\xFE\xFF\xD5\x5C\0\x0A", Encoding::Utf16Be), "한\n");
        assert_eq!(decode(b"", Encoding::Cp949), "");
    }

    #[test]
    fn broken_text_is_marked_instead_of_failing() {
        assert_eq!(decode(b"a\xFFb", Encoding::Utf8), "a\u{FFFD}b");
        assert_eq!(decode(b"a\xFFb", Encoding::Binary), "a\u{FFFD}b");
        assert_eq!(
            decode(b"\xFF\xFE\x00\xD8a\0z", Encoding::Utf16Le),
            "\u{FFFD}a\u{FFFD}"
        );
        assert!(decode(b"ok\xC7", Encoding::Cp949).starts_with("ok"));
    }
}
