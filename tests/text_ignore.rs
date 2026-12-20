use sourcemanager::text::ignore::{IgnoreSet, Verdict};

pub struct Case {
    pub rules: &'static [u8],
    pub path: &'static [u8],
    pub is_dir: bool,
    pub expected: Verdict,
}

const fn ignored(rules: &'static [u8], path: &'static [u8]) -> Case {
    Case {
        rules,
        path,
        is_dir: false,
        expected: Verdict::Ignored,
    }
}

const fn ignored_folder(rules: &'static [u8], path: &'static [u8]) -> Case {
    Case {
        rules,
        path,
        is_dir: true,
        expected: Verdict::Ignored,
    }
}

const fn included(rules: &'static [u8], path: &'static [u8]) -> Case {
    Case {
        rules,
        path,
        is_dir: false,
        expected: Verdict::Included,
    }
}

const fn untouched(rules: &'static [u8], path: &'static [u8]) -> Case {
    Case {
        rules,
        path,
        is_dir: false,
        expected: Verdict::None,
    }
}

const fn untouched_folder(rules: &'static [u8], path: &'static [u8]) -> Case {
    Case {
        rules,
        path,
        is_dir: true,
        expected: Verdict::None,
    }
}

pub const CASES: &[Case] = &[
    untouched(b"", b"a"),
    untouched(b"\n\r\n   \n", b"a"),
    untouched(b"# note", b"# note"),
    ignored(b"\\# note", b"# note"),
    untouched(b" # note", b"# note"),
    ignored(b"\\!keep", b"!keep"),
    ignored(b"a", b"a"),
    ignored(b"a", b"x/y/a"),
    ignored(b"a\r\n", b"a"),
    ignored(b"a\r", b"a"),
    ignored(b"\xEF\xBB\xBFa\n", b"a"),
    untouched(b"b\n\xEF\xBB\xBFa\n", b"a"),
    ignored(b"a   ", b"a"),
    untouched(b"a\\ ", b"a"),
    ignored(b"a\\ ", b"a "),
    ignored(b"a\\   ", b"a "),
    ignored(b"a b", b"a b"),
    untouched(b"a\t", b"a"),
    ignored(b"  a", b"  a"),
    untouched(b"!", b"a"),
    untouched(b"/", b"a"),
    untouched(b"//", b"a"),
    untouched(b"!/", b"a"),
    included(b"a\n!a", b"a"),
    ignored(b"!a\na", b"a"),
    included(b"*.o\n!keep.o", b"keep.o"),
    included(b"!a", b"a"),
    untouched(b"a/", b"a"),
    ignored_folder(b"a/", b"a"),
    ignored_folder(b"a/", b"x/a"),
    included(b"!a\na/", b"a"),
    ignored_folder(b"*/", b"q"),
    untouched(b"*/", b"q"),
    ignored(b"/a", b"a"),
    untouched(b"/a", b"x/a"),
    ignored(b"x/a", b"x/a"),
    untouched(b"x/a", b"y/x/a"),
    ignored(b"/x/a", b"x/a"),
    untouched(b"//a", b"a"),
    untouched(b"x//a", b"x/a"),
    ignored(b"*", b"x/a"),
    ignored(b"*.o", b"x/a.o"),
    ignored(b"*.o", b".o"),
    untouched(b"*.o", b"a.oo"),
    ignored(b"a*", b"a"),
    ignored(b"a*c", b"abbc"),
    untouched(b"a*c", b"abbcd"),
    ignored(b"*a*b*", b"xaxbx"),
    untouched(b"x/*.o", b"x/y/a.o"),
    ignored(b"x/*.o", b"x/a.o"),
    ignored(b"/*", b"a"),
    ignored(b"x/*/z", b"x/y/z"),
    untouched(b"x/*/z", b"x/z"),
    untouched(b"x/*/z", b"x/y/y/z"),
    ignored(b"?", b"a"),
    untouched(b"?", b"ab"),
    untouched(b"x?a", b"x/a"),
    untouched(b"/x?a", b"x/a"),
    ignored(b"[ab]c", b"ac"),
    untouched(b"[ab]c", b"cc"),
    ignored(b"[a-c]c", b"bc"),
    ignored(b"[!ab]c", b"cc"),
    ignored(b"[^ab]c", b"cc"),
    untouched(b"[!ab]c", b"ac"),
    untouched(b"/x[!a]a", b"x/a"),
    ignored(b"[]]c", b"]c"),
    ignored(b"[]-a]c", b"^c"),
    ignored(b"[!]a]c", b"bc"),
    ignored(b"[a-]c", b"-c"),
    ignored(b"[-a]c", b"-c"),
    ignored(b"[a-c-e]c", b"-c"),
    untouched(b"[a-c-e]c", b"dc"),
    ignored(b"[\\]]c", b"]c"),
    ignored(b"[a\\-c]c", b"-c"),
    untouched(b"[a\\-c]c", b"bc"),
    untouched(b"[c-a]c", b"bc"),
    untouched(b"[a", b"[a"),
    untouched(b"a[", b"a["),
    ignored(b"a\\[", b"a["),
    untouched(b"a\\", b"a"),
    ignored(b"\\a", b"a"),
    ignored(b"[[:digit:]]c", b"1c"),
    untouched(b"[[:digit:]]c", b"ac"),
    ignored(b"[![:digit:]]c", b"ac"),
    ignored(b"[[:alpha:][:digit:]_]c", b"_c"),
    ignored(b"[[:upper:]]c", b"ac"),
    ignored(b"[[:lower:]]c", b"AC"),
    ignored(b"[[:space:]]c", b" c"),
    ignored(b"[[:punct:]]c", b"-c"),
    ignored(b"[[:xdigit:]]c", b"fc"),
    untouched(b"[[:xdigit:]]c", b"gc"),
    untouched(b"[[:nope:]]c", b"nc"),
    ignored(b"[[:]c", b"[c"),
    ignored(b"[[:a]c", b"x/:c"),
    untouched(b"[[:digit:c", b"1c"),
    ignored(b"**/a", b"a"),
    ignored(b"**/a", b"x/y/a"),
    untouched(b"**/a", b"x/ba"),
    ignored(b"**/x/a", b"y/x/a"),
    ignored(b"x/**", b"x/y/a"),
    untouched_folder(b"x/**", b"x"),
    ignored(b"x/**/a", b"x/a"),
    ignored(b"x/**/a", b"x/y/z/a"),
    untouched(b"x/**/a", b"x/ya"),
    ignored(b"x/***/a", b"x/y/z/a"),
    untouched(b"x/y**/a", b"x/z/a"),
    ignored(b"x/*y**/a", b"x/ay/a"),
    untouched(b"x/*y**/a", b"x/ay/z/a"),
    untouched(b"x/y**/a", b"x/yy/z/a"),
    ignored(b"x/y**/a", b"x/yy/a"),
    ignored(b"**/**/a", b"a"),
    ignored(b"x/**/*.o", b"x/y/z/a.o"),
    ignored(b"**", b"x/a"),
    ignored(b"a**", b"abc"),
    ignored(b"**a", b"cba"),
    untouched(b"**\\/a", b"a"),
    ignored(b"**\\/a", b"x/a"),
    ignored_folder(b"**/q/", b"x/q"),
    ignored(b"FOO", b"foo"),
    ignored(b"foo", b"FOO"),
    ignored(b"*.TXT", b"a.txt"),
    ignored(b"/X/A*", b"x/abc"),
    ignored(b"[A-C]c", b"bc"),
    ignored(b"[a-c]c", b"BC"),
    ignored(b"[Bb]in", b"bin"),
    ignored(b"[Bb]in", b"BIN"),
    untouched(b"[B]in", b"bin"),
    untouched(b"[B]in", b"Bin"),
    untouched(b"\\A", b"A"),
    ignored("한글.txt".as_bytes(), "한글.txt".as_bytes()),
    ignored("한*".as_bytes(), "x/한글".as_bytes()),
    untouched(b"?", "한".as_bytes()),
    ignored(b"???", "한".as_bytes()),
    untouched("É".as_bytes(), "é".as_bytes()),
    untouched(b"a\0b", b"b"),
    ignored(b"a\0b", b"a"),
    ignored(b"*.py[cod]", b"x/a.pyc"),
    untouched(b"*.py[cod]", b"x/a.py"),
    ignored(b"a/b/c", b"a/b/c"),
    untouched(b"a/b/c", b"a/b/c/d"),
];

#[test]
fn hand_picked_cases_behave_like_git() {
    for case in CASES {
        let mut rules = IgnoreSet::new();
        rules.push_file(b"", case.rules);

        assert_eq!(
            rules.check(case.path, case.is_dir),
            case.expected,
            "{} against {}",
            case.rules.escape_ascii(),
            case.path.escape_ascii()
        );
    }
}

#[test]
fn rules_apply_only_below_their_folder_and_later_files_win() {
    let mut rules = IgnoreSet::new();
    rules.push_file(b"", b"*.log\n/top\n");
    rules.push_file(b"Sub", b"!keep.log\n/only\ndeep/x\n");
    rules.push_file(b"sub/deep", b"keep.log\n");

    let cases: [(&[u8], Verdict); 12] = [
        (b"a.log", Verdict::Ignored),
        (b"keep.log", Verdict::Ignored),
        (b"sub/a.log", Verdict::Ignored),
        (b"sub/keep.log", Verdict::Included),
        (b"SUB/other/KEEP.log", Verdict::Included),
        (b"sub/deep/keep.log", Verdict::Ignored),
        (b"sub/only", Verdict::Ignored),
        (b"only", Verdict::None),
        (b"sub/other/only", Verdict::None),
        (b"sub/deep/x", Verdict::Ignored),
        (b"subway/only", Verdict::None),
        (b"top", Verdict::Ignored),
    ];

    for (path, expected) in cases {
        assert_eq!(
            rules.check(path, false),
            expected,
            "{}",
            path.escape_ascii()
        );
    }
}

#[test]
fn second_file_of_the_same_folder_overrides_the_first() {
    let mut rules = IgnoreSet::new();
    rules.push_file(b"", b"*.tmp\n!a.tmp\n");
    rules.push_file(b"", b"a.tmp\n!b.tmp\n");

    assert_eq!(rules.check(b"a.tmp", false), Verdict::Ignored);
    assert_eq!(rules.check(b"b.tmp", false), Verdict::Included);
    assert_eq!(rules.check(b"c.tmp", false), Verdict::Ignored);
}

#[test]
fn nothing_inside_an_ignored_folder_comes_back() {
    let mut rules = IgnoreSet::new();
    rules.push_file(
        b"",
        b"build/\n!build/keep.txt\n*.log\n!src/*.log\n/a/*\n!/a/b/\n",
    );
    rules.push_file(b"build", b"!*\n");

    let cases: [(&[u8], bool, bool); 13] = [
        (b"build", true, true),
        (b"build", false, false),
        (b"build/keep.txt", false, true),
        (b"build/x/y/z", false, true),
        (b"x/build/deep", true, true),
        (b"a.log", false, true),
        (b"src/a.log", false, false),
        (b"a.log/inside", false, true),
        (b"a", true, false),
        (b"a/c", false, true),
        (b"a/c/d", false, true),
        (b"a/b/c", false, false),
        (b"", true, false),
    ];
    for (path, is_dir, expected) in cases {
        assert_eq!(
            rules.is_ignored(path, is_dir),
            expected,
            "{}",
            path.escape_ascii()
        );
    }
}

#[test]
fn rule_files_written_as_utf16_are_read() {
    let text = "*.log\r\n!남김.log\r\n빌드/\r\n";
    let encoded = |bom: [u8; 2], bytes_of: fn(u16) -> [u8; 2]| -> Vec<u8> {
        bom.into_iter()
            .chain(text.encode_utf16().flat_map(bytes_of))
            .collect()
    };

    for content in [
        encoded([0xFF, 0xFE], u16::to_le_bytes),
        encoded([0xFE, 0xFF], u16::to_be_bytes),
    ] {
        let mut rules = IgnoreSet::new();
        rules.push_file(b"", &content);
        assert_eq!(rules.check(b"a.log", false), Verdict::Ignored);
        assert_eq!(rules.check("남김.log".as_bytes(), false), Verdict::Included);
        assert_eq!(rules.check("x/빌드".as_bytes(), true), Verdict::Ignored);
        assert_eq!(rules.check(b"a.txt", false), Verdict::None);
    }
}

#[test]
fn hostile_patterns_finish_quickly() {
    let started = std::time::Instant::now();
    let stars = "a*".repeat(200) + "b";
    let folders = "**/a/".repeat(100) + "b";
    let mixed = "**/*a*a*a*a*a/".repeat(30) + "b";
    let mut rules = IgnoreSet::new();
    rules.push_file(
        b"",
        format!("{stars}\n/{stars}\n{folders}\n{mixed}\n").as_bytes(),
    );

    let long_name = "a".repeat(4_000);
    let deep_path = "a/".repeat(2_000) + "a";
    let wide_path = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/".repeat(80) + "ab";

    for path in [&long_name, &deep_path, &wide_path] {
        rules.check(path.as_bytes(), false);
        rules.check(format!("{path}b").as_bytes(), false);
        rules.check(format!("{path}/b").as_bytes(), false);
    }

    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}
