use sourcemanager::text::diff::{Hunk, LineKind, diff_lines, diff_lines_with_context};

struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % bound as u64) as usize
    }

    fn text(&mut self, longest: usize, alphabet: usize) -> Vec<u8> {
        let mut text = Vec::new();

        for _ in 0..self.below(longest + 1) {
            text.extend(std::iter::repeat_n(b' ', self.below(3) * 2));

            if self.below(6) > 0 {
                text.push(b'A' + self.below(alphabet) as u8);
            }

            let newline: &[u8] = if self.below(8) == 0 { b"\r\n" } else { b"\n" };
            text.extend_from_slice(newline);
        }

        if self.below(4) == 0 {
            text.pop();
        }

        text
    }

    fn edited(&mut self, text: &[u8], alphabet: usize) -> Vec<u8> {
        let mut output = Vec::new();

        for line in text.split_inclusive(|&byte| byte == b'\n') {
            match self.below(8) {
                0 => {}
                1 => output.extend(self.text(3, alphabet)),
                _ => output.extend_from_slice(line),
            }
        }

        output
    }
}

fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    text.split_inclusive(|&byte| byte == b'\n').collect()
}

fn apply(old: &[u8], hunks: &[Hunk]) -> Vec<u8> {
    let old_lines = lines_of(old);
    let mut output: Vec<&[u8]> = Vec::new();
    let mut old_at = 0;

    for hunk in hunks {
        let old_start = if hunk.old_count == 0 {
            hunk.old_start
        } else {
            hunk.old_start - 1
        };
        output.extend(&old_lines[old_at..old_start]);
        old_at = old_start;
        let new_start = output.len();

        assert_eq!(
            hunk.new_start,
            new_start + usize::from(hunk.new_count > 0),
            "{hunk:?}"
        );

        for line in &hunk.lines {
            if line.kind != LineKind::Added {
                assert_eq!(line.old_number, Some(old_at + 1));
                assert_eq!(line.bytes, old_lines[old_at]);
                old_at += 1;
            } else {
                assert_eq!(line.old_number, None);
            }

            if line.kind != LineKind::Removed {
                output.push(line.bytes);
                assert_eq!(line.new_number, Some(output.len()));
            } else {
                assert_eq!(line.new_number, None);
            }
        }

        assert_eq!(old_at - old_start, hunk.old_count);
        assert_eq!(output.len() - new_start, hunk.new_count);
    }

    output.extend(&old_lines[old_at..]);
    output.concat()
}

fn changed_line_count(hunks: &[Hunk]) -> usize {
    hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind != LineKind::Context)
        .count()
}

fn fewest_changed_lines(old: &[u8], new: &[u8]) -> usize {
    let old = lines_of(old);
    let new = lines_of(new);
    let mut row: Vec<usize> = (0..=new.len()).collect();

    for (old_index, old_line) in old.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = old_index + 1;

        for (new_index, new_line) in new.iter().enumerate() {
            let above = row[new_index + 1];
            row[new_index + 1] = if old_line == new_line {
                diagonal
            } else {
                1 + above.min(row[new_index])
            };
            diagonal = above;
        }
    }

    row[new.len()]
}

fn rendered(hunks: &[Hunk]) -> String {
    hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| {
            let sign = match line.kind {
                LineKind::Context => ' ',
                LineKind::Removed => '-',
                LineKind::Added => '+',
            };
            format!("{sign}{}\n", String::from_utf8_lossy(line.text()))
        })
        .collect()
}

#[test]
fn applying_the_hunks_rebuilds_the_new_text_with_the_fewest_changes() {
    let mut random = Random(0x5EED_0004);

    for round in 0..6_000 {
        let alphabet = 2 + round % 15;
        let old = random.text(40, alphabet);
        let new = if random.below(5) == 0 {
            random.text(40, alphabet)
        } else {
            random.edited(&old, alphabet)
        };
        let hunks = diff_lines_with_context(&old, &new, round % 5);

        assert_eq!(apply(&old, &hunks), new);
        assert_eq!(changed_line_count(&hunks), fewest_changed_lines(&old, &new));
        assert_eq!(hunks.is_empty(), old == new);
    }
}

#[test]
fn hunks_carry_context_and_line_numbers() {
    let old = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
    let new = b"1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n11\n12\n13\n";
    let hunks = diff_lines(old, new);

    assert_eq!(hunks.len(), 2);
    assert_eq!(
        (
            hunks[0].old_start,
            hunks[0].old_count,
            hunks[0].new_start,
            hunks[0].new_count
        ),
        (2, 7, 2, 7)
    );
    assert_eq!(rendered(&hunks[..1]), " 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n");
    assert_eq!(
        (hunks[1].old_start, hunks[1].old_count, hunks[1].new_count),
        (10, 3, 4)
    );

    assert_eq!(diff_lines_with_context(old, new, 4).len(), 1);
    assert_eq!(diff_lines_with_context(old, new, usize::MAX).len(), 1);
}

#[test]
fn creation_and_deletion_start_at_line_zero() {
    let created = diff_lines(b"", b"a\nb\n");
    assert_eq!(created.len(), 1);
    assert_eq!(
        (
            created[0].old_start,
            created[0].old_count,
            created[0].new_start,
            created[0].new_count
        ),
        (0, 0, 1, 2)
    );

    let deleted = diff_lines(b"a\n", b"");
    assert_eq!((deleted[0].new_start, deleted[0].new_count), (0, 0));
    assert!(diff_lines(b"", b"").is_empty());
}

#[test]
fn line_endings_alone_make_lines_different() {
    let crlf = diff_lines(b"a\r\nb\r\n", b"a\nb\r\n");
    let removed = &crlf[0].lines[0];
    let added = &crlf[0].lines[1];
    assert_eq!((removed.bytes, added.bytes), (&b"a\r\n"[..], &b"a\n"[..]));
    assert_eq!((removed.text(), added.text()), (&b"a"[..], &b"a"[..]));
    assert!(removed.has_crlf() && !added.has_crlf());

    let unfinished = diff_lines(b"a\nb", b"a\nb\n");
    let kinds: Vec<_> = unfinished[0]
        .lines
        .iter()
        .map(|line| (line.kind, line.has_newline()))
        .collect();
    assert_eq!(
        kinds,
        [
            (LineKind::Context, true),
            (LineKind::Removed, false),
            (LineKind::Added, true)
        ]
    );
}

#[test]
fn an_added_block_is_shown_whole() {
    let functions = "fn a() {\n    one();\n}\n\nfn c() {\n    one();\n}\n";
    let with_new =
        "fn a() {\n    one();\n}\n\nfn b() {\n    one();\n}\n\nfn c() {\n    one();\n}\n";
    assert_eq!(
        rendered(&diff_lines_with_context(
            functions.as_bytes(),
            with_new.as_bytes(),
            0
        )),
        "+fn b() {\n+    one();\n+}\n+\n"
    );

    let loops = "for a {\n  x\n}\nrest\n";
    let more_loops = "for a {\n  x\n}\nfor b {\n  x\n}\nrest\n";
    assert_eq!(
        rendered(&diff_lines_with_context(
            loops.as_bytes(),
            more_loops.as_bytes(),
            0
        )),
        "+for b {\n+  x\n+}\n"
    );
}

#[test]
fn huge_inputs_stay_bounded() {
    let started = std::time::Instant::now();
    let count = 100_000;
    let text = |line: &dyn Fn(usize) -> String| -> Vec<u8> {
        (0..count)
            .flat_map(|index| line(index).into_bytes())
            .collect()
    };
    let numbered = text(&|index| format!("line {index}\n"));
    let different = text(&|index| format!("other {index}\n"));
    let reversed = text(&|index| format!("line {}\n", count - index));
    let scattered = text(&|index| format!("line {}\n", index * 7_919 % count));
    let repeating = text(&|index| format!("{}\n", index * index % 97 % 5));
    let repeating_too = text(&|index| format!("{}\n", index * index % 89 % 5));

    for (old, new) in [
        (&numbered, &different),
        (&numbered, &reversed),
        (&numbered, &scattered),
        (&repeating, &repeating_too),
    ] {
        let hunks = diff_lines(old, new);
        assert!(apply(old, &hunks) == *new);
    }

    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
}
