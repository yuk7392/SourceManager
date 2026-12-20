use std::borrow::Cow;
use std::ops::Range;

use super::decode::{Encoding, UTF8_BOM, detect};
use super::diff::{Change, Goal, find_changes, has_words, split_lines};
use crate::win::{self, CODE_PAGE_KOREAN};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    pub content: Vec<u8>,
    pub conflicts: usize,
}

pub fn merge_lines(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    our_label: &str,
    their_label: &str,
) -> Merged {
    let versions = Versions {
        base: split_lines(base),
        ours: split_lines(ours),
        theirs: split_lines(theirs),
    };
    let labels = Labels::for_file(ours, theirs, our_label, their_label);
    let segments = join_close_conflicts(align(&versions), &versions);
    let mut content = Vec::with_capacity(ours.len().max(theirs.len()));
    let mut conflicts = 0;

    for segment in &segments {
        match segment.kind {
            Kind::Agreed | Kind::OursChanged => {
                append(&mut content, &versions.ours[segment.ours.clone()]);
            }
            Kind::TheirsChanged => {
                append(&mut content, &versions.theirs[segment.theirs.clone()]);
            }
            Kind::Conflict => {
                conflicts += 1;
                append_conflict(&mut content, &versions, segment, &labels);
            }
        }
    }

    Merged { content, conflicts }
}

pub fn conflict_marker_lines(data: &[u8]) -> Vec<usize> {
    let text = data.strip_prefix(UTF8_BOM).unwrap_or(data);
    let mut found = Vec::new();
    let mut is_open = false;
    let mut last_rule = None;

    for (index, line) in split_lines(text).into_iter().enumerate() {
        let number = index + 1;

        if is_marker(line, OURS_FOLLOW) {
            found.push(number);
            is_open = true;
            last_rule = None;
        } else if is_marker(line, THEIRS_FOLLOW) {
            if is_open {
                found.push(number);
            } else {
                last_rule = Some(number);
            }
        } else if is_marker(line, CONFLICT_ENDS) {
            found.extend(last_rule.take());
            found.push(number);
            is_open = false;
        }
    }

    found
}

struct Labels<'a> {
    ours: Cow<'a, [u8]>,
    theirs: Cow<'a, [u8]>,
}

impl<'a> Labels<'a> {
    fn for_file(ours: &[u8], theirs: &[u8], our_label: &'a str, their_label: &'a str) -> Self {
        let is_plain = our_label.is_ascii() && their_label.is_ascii();
        let sides = if is_plain {
            [Encoding::Utf8; 2]
        } else {
            [detect(ours), detect(theirs)]
        };
        let written = |label: &'a str, substitute: &'static str| -> Cow<'a, [u8]> {
            if label.is_ascii() {
                label.as_bytes().into()
            } else if sides.contains(&Encoding::Unknown) {
                substitute.as_bytes().into()
            } else if sides.contains(&Encoding::Cp949) {
                win::encode_code_page(CODE_PAGE_KOREAN, label)
                    .map_or(substitute.as_bytes().into(), Cow::Owned)
            } else {
                label.as_bytes().into()
            }
        };

        Self {
            ours: written(our_label, "ours"),
            theirs: written(their_label, "theirs"),
        }
    }
}

struct Versions<'a> {
    base: Vec<&'a [u8]>,
    ours: Vec<&'a [u8]>,
    theirs: Vec<&'a [u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Agreed,
    OursChanged,
    TheirsChanged,
    Conflict,
}

#[derive(Clone, Debug)]
struct Segment {
    kind: Kind,
    ours: Range<usize>,
    theirs: Range<usize>,
}

fn align(versions: &Versions) -> Vec<Segment> {
    let our_changes = find_changes(&versions.base, &versions.ours, Goal::SafeMerge);
    let their_changes = find_changes(&versions.base, &versions.theirs, Goal::SafeMerge);
    let mut our_side = Side::new(&our_changes);
    let mut their_side = Side::new(&their_changes);
    let mut segments = Vec::new();

    while let Some(start) = [our_side.next_start(), their_side.next_start()]
        .into_iter()
        .flatten()
        .min()
    {
        push_segment(
            &mut segments,
            Kind::Agreed,
            our_side.skip_to(start),
            their_side.skip_to(start),
        );

        let mut end = start;

        while our_side.absorb(&mut end) || their_side.absorb(&mut end) {}

        let (our_changed, ours) = our_side.finish_at(end);
        let (their_changed, theirs) = their_side.finish_at(end);

        match (our_changed, their_changed) {
            (true, true) => settle_overlap(&mut segments, versions, ours, theirs),
            (true, false) => push_segment(&mut segments, Kind::OursChanged, ours, theirs),
            _ => push_segment(&mut segments, Kind::TheirsChanged, ours, theirs),
        }
    }

    push_segment(
        &mut segments,
        Kind::Agreed,
        our_side.position..versions.ours.len(),
        their_side.position..versions.theirs.len(),
    );
    segments
}

fn push_segment(segments: &mut Vec<Segment>, kind: Kind, ours: Range<usize>, theirs: Range<usize>) {
    if !ours.is_empty() || !theirs.is_empty() {
        segments.push(Segment { kind, ours, theirs });
    }
}

struct Side<'a> {
    changes: &'a [Change],
    base_position: usize,
    position: usize,
    absorbed: usize,
}

impl<'a> Side<'a> {
    fn new(changes: &'a [Change]) -> Self {
        Self {
            changes,
            base_position: 0,
            position: 0,
            absorbed: 0,
        }
    }

    fn next_start(&self) -> Option<usize> {
        self.changes.first().map(|change| change.old.start)
    }

    fn skip_to(&mut self, base_position: usize) -> Range<usize> {
        let start = self.position;
        self.position += base_position - self.base_position;
        self.base_position = base_position;
        start..self.position
    }

    fn absorb(&mut self, end: &mut usize) -> bool {
        match self.changes.get(self.absorbed) {
            Some(change) if change.old.start <= *end => {
                *end = change.old.end.max(*end);
                self.absorbed += 1;
                true
            }
            _ => false,
        }
    }

    fn finish_at(&mut self, base_end: usize) -> (bool, Range<usize>) {
        let (absorbed, remaining) = self.changes.split_at(self.absorbed);
        let start = self.position;

        if let Some(last) = absorbed.last() {
            self.position = last.new.end;
            self.base_position = last.old.end;
        }

        self.skip_to(base_end);
        self.changes = remaining;
        self.absorbed = 0;
        (!absorbed.is_empty(), start..self.position)
    }
}

fn settle_overlap(
    segments: &mut Vec<Segment>,
    versions: &Versions,
    ours: Range<usize>,
    theirs: Range<usize>,
) {
    let differences = find_changes(
        &versions.ours[ours.clone()],
        &versions.theirs[theirs.clone()],
        Goal::SafeMerge,
    );
    let mut our_position = ours.start;
    let mut their_position = theirs.start;

    for difference in differences {
        let our_part = ours.start + difference.old.start..ours.start + difference.old.end;
        let their_part = theirs.start + difference.new.start..theirs.start + difference.new.end;

        push_segment(
            segments,
            Kind::Agreed,
            our_position..our_part.start,
            their_position..their_part.start,
        );
        our_position = our_part.end;
        their_position = their_part.end;
        push_segment(segments, Kind::Conflict, our_part, their_part);
    }

    push_segment(
        segments,
        Kind::Agreed,
        our_position..ours.end,
        their_position..theirs.end,
    );
}

const MAX_JOINED_GAP: usize = 3;

fn join_close_conflicts(segments: Vec<Segment>, versions: &Versions) -> Vec<Segment> {
    let mut joined: Vec<Segment> = Vec::with_capacity(segments.len());
    let mut last_conflict: Option<usize> = None;

    for segment in segments {
        match segment.kind {
            Kind::Agreed => joined.push(segment),
            Kind::OursChanged | Kind::TheirsChanged => {
                last_conflict = None;
                joined.push(segment);
            }
            Kind::Conflict => {
                if let Some(index) = last_conflict {
                    let gap = &versions.ours[joined[index].ours.end..segment.ours.start];

                    if gap.len() <= MAX_JOINED_GAP || !gap.iter().any(|line| has_words(line)) {
                        joined.truncate(index + 1);
                        joined[index].ours.end = segment.ours.end;
                        joined[index].theirs.end = segment.theirs.end;
                        continue;
                    }
                }

                last_conflict = Some(joined.len());
                joined.push(segment);
            }
        }
    }

    for segment in &mut joined {
        if versions.ours[segment.ours.clone()] == versions.theirs[segment.theirs.clone()] {
            segment.kind = Kind::Agreed;
        }
    }

    joined
}

fn append(content: &mut Vec<u8>, lines: &[&[u8]]) {
    for line in lines {
        content.extend_from_slice(line);
    }
}

fn append_conflict(content: &mut Vec<u8>, versions: &Versions, segment: &Segment, labels: &Labels) {
    let newline = marker_newline(versions, segment);

    append_marker(content, OURS_FOLLOW, &labels.ours, newline);
    append_side(content, &versions.ours[segment.ours.clone()], newline);
    append_marker(content, THEIRS_FOLLOW, b"", newline);
    append_side(content, &versions.theirs[segment.theirs.clone()], newline);
    append_marker(content, CONFLICT_ENDS, &labels.theirs, newline);
}

const OURS_FOLLOW: &[u8] = b"<<<<<<<";
const THEIRS_FOLLOW: &[u8] = b"=======";
const CONFLICT_ENDS: &[u8] = b">>>>>>>";

fn append_marker(content: &mut Vec<u8>, marker: &[u8], label: &[u8], newline: &[u8]) {
    content.extend_from_slice(marker);

    if !label.is_empty() {
        content.push(b' ');
        content.extend_from_slice(label);
    }

    content.extend_from_slice(newline);
}

fn is_marker(line: &[u8], marker: &[u8]) -> bool {
    line.strip_prefix(marker)
        .is_some_and(|rest| matches!(rest, [] | [b' ' | b'\n', ..] | [b'\r', b'\n', ..]))
}

fn append_side(content: &mut Vec<u8>, lines: &[&[u8]], newline: &[u8]) {
    append(content, lines);

    if lines.last().is_some_and(|line| !line.ends_with(b"\n")) {
        content.extend_from_slice(newline);
    }
}

fn marker_newline(versions: &Versions, segment: &Segment) -> &'static [u8] {
    let nearest = [
        (&versions.ours, segment.ours.start),
        (&versions.theirs, segment.theirs.start),
        (&versions.base, 0),
    ]
    .into_iter()
    .find_map(|(lines, at)| {
        let (before, after) = lines.split_at(at);
        before
            .last()
            .into_iter()
            .chain(after)
            .find(|line| line.ends_with(b"\n"))
    });

    match nearest {
        Some(line) if line.ends_with(b"\r\n") => b"\r\n",
        _ => b"\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::decode::decode;

    fn merge(base: &str, ours: &str, theirs: &str) -> (String, usize) {
        let merged = merge_lines(
            base.as_bytes(),
            ours.as_bytes(),
            theirs.as_bytes(),
            "main",
            "topic",
        );

        (
            String::from_utf8(merged.content).expect("merged text stays valid"),
            merged.conflicts,
        )
    }

    fn assert_clean(base: &str, ours: &str, theirs: &str, expected: &str) {
        assert_eq!(merge(base, ours, theirs), (expected.to_string(), 0));
        assert_eq!(merge(base, theirs, ours), (expected.to_string(), 0));
    }

    #[test]
    fn takes_the_side_that_changed() {
        assert_clean(
            "a\nb\nc\nd\n",
            "a\nB\nc\nd\n",
            "a\nb\nc\nD\n",
            "a\nB\nc\nD\n",
        );
        assert_clean("a\nb\nc\n", "a\nb\nc\n", "b\nc\nd\n", "b\nc\nd\n");
        assert_clean("a\nb\nc\n", "", "a\nb\nc\n", "");
        assert_clean("", "", "new\n", "new\n");
        assert_clean("a\nb", "a\nb\nc", "a\nb", "a\nb\nc");
        assert_clean("a\r\nb\r\n", "a\nb\n", "a\r\nb\r\n", "a\nb\n");
    }

    #[test]
    fn takes_an_identical_change_once() {
        assert_clean("a\nb\nc\n", "a\nX\nc\n", "a\nX\nc\n", "a\nX\nc\n");
        assert_clean("a\n", "a\nnew\n", "a\nnew\n", "a\nnew\n");
        assert_clean("a\nb\nc\nd\n", "a\nd\n", "a\nd\n", "a\nd\n");
        assert_clean("a\nb", "a\nb\n", "a\nb\n", "a\nb\n");
    }

    #[test]
    fn marks_both_sides_where_changes_overlap_or_touch() {
        assert_eq!(
            merge("a\nb\nc\n", "a\nX\nc\n", "a\nY\nc\n"),
            (
                "a\n<<<<<<< main\nX\n=======\nY\n>>>>>>> topic\nc\n".to_string(),
                1
            )
        );
        assert_eq!(
            merge("a\nb\nc\n", "a\nc\n", "a\nY\nc\n"),
            (
                "a\n<<<<<<< main\n=======\nY\n>>>>>>> topic\nc\n".to_string(),
                1
            )
        );
        assert_eq!(
            merge("a\nb\n", "A\nb\n", "a\nB\n"),
            (
                "<<<<<<< main\nA\nb\n=======\na\nB\n>>>>>>> topic\n".to_string(),
                1
            )
        );
    }

    #[test]
    fn keeps_shared_lines_outside_distant_conflicts() {
        let ours = "1\np\nq\nr\ns\n2\n";
        let theirs = "3\np\nq\nr\ns\n4\n";

        assert_eq!(
            merge("", ours, theirs),
            (
                "<<<<<<< main\n1\n=======\n3\n>>>>>>> topic\np\nq\nr\ns\n\
                 <<<<<<< main\n2\n=======\n4\n>>>>>>> topic\n"
                    .to_string(),
                2
            )
        );
    }

    #[test]
    fn joins_conflicts_separated_by_a_few_lines() {
        assert_eq!(
            merge("", "1\np\nq\nr\n2\n", "3\np\nq\nr\n4\n"),
            (
                "<<<<<<< main\n1\np\nq\nr\n2\n=======\n3\np\nq\nr\n4\n>>>>>>> topic\n".to_string(),
                1
            )
        );
    }

    #[test]
    fn markers_follow_the_line_endings_of_the_file() {
        assert_eq!(
            merge("a\r\nb\r\n", "a\r\nX\r\n", "a\r\nY\r\n").0,
            "a\r\n<<<<<<< main\r\nX\r\n=======\r\nY\r\n>>>>>>> topic\r\n"
        );
    }

    #[test]
    fn a_missing_final_newline_never_glues_lines_to_markers() {
        assert_eq!(
            merge("a\nb", "a\nX", "a\nY").0,
            "a\n<<<<<<< main\nX\n=======\nY\n>>>>>>> topic\n"
        );
        assert_eq!(
            merge("a\r\nb", "a\r\nX", "a\r\nY").0,
            "a\r\n<<<<<<< main\r\nX\r\n=======\r\nY\r\n>>>>>>> topic\r\n"
        );
        assert_eq!(
            merge("b", "X", "Y").0,
            "<<<<<<< main\nX\n=======\nY\n>>>>>>> topic\n"
        );
    }

    #[test]
    fn markers_left_in_a_file_are_found() {
        let merged = merge_lines(
            b"a\nb\nc\n1\n2\n3\n4\n5\nd\n",
            b"a\nX\nc\n1\n2\n3\n4\n5\nD\n",
            b"a\nY\nc\n1\n2\n3\n4\n5\nE\n",
            "main",
            "새기능",
        );
        assert_eq!(merged.conflicts, 2);
        assert_eq!(
            conflict_marker_lines(&merged.content),
            [2, 4, 6, 13, 15, 17]
        );

        let cases: [(&str, &[usize]); 14] = [
            ("", &[]),
            ("<<<<<<<\r\na\r\n=======\r\nb\r\n>>>>>>>", &[1, 3, 5]),
            ("\u{feff}<<<<<<< main\n", &[1]),
            ("a\n>>>>>>> topic\n", &[2]),
            ("a\n=======\nb\n>>>>>>> topic\n", &[2, 4]),
            ("<<<<<<< main\na\n=======\nb\n", &[1, 3]),
            (
                "title\n=======\n\n<<<<<<< main\n=======\n>>>>>>> x\n\nnext\n=======\n",
                &[4, 5, 6],
            ),
            ("title\n=======\n\na\n=======\nb\n>>>>>>> x\n", &[5, 7]),
            ("title\n=======\n", &[]),
            ("a\n=======\nb\n=======\n", &[]),
            ("<<<<<<<< eight\n>>>>>>>>\n>>>>>> six\n", &[]),
            (" <<<<<<< indented\ntext >>>>>>> inside\n", &[]),
            ("<<<<<<<main\n>>>>>>>\ttab\n", &[]),
            (">>> quoted\n> > > > > > > mail\n", &[]),
        ];
        for (text, expected) in cases {
            assert_eq!(conflict_marker_lines(text.as_bytes()), expected, "{text:?}");
        }
    }

    const HANGUL: &[u8] = b"\xC7\xD1\xB1\xDB\n";

    fn merge_cp949(our_label: &str, their_label: &str) -> Vec<u8> {
        let side = |line: &[u8]| [HANGUL, line].concat();
        let (base, ours, theirs) = (side(b"a\n"), side(b"b\n"), side(b"c\n"));
        let merged = merge_lines(&base, &ours, &theirs, our_label, their_label);
        assert_eq!(merged.conflicts, 1);
        merged.content
    }

    #[test]
    fn hangul_labels_keep_a_cp949_file_readable() {
        for label in ["새기능", "로그인", "기능추가"] {
            let content = merge_cp949("main", label);
            assert_eq!(detect(&content), Encoding::Cp949, "{label}");
            assert_eq!(
                decode(&content, Encoding::Cp949),
                format!("한글\n<<<<<<< main\nb\n=======\nc\n>>>>>>> {label}\n")
            );
        }
    }

    #[test]
    fn labels_that_cp949_cannot_hold_become_plain_words() {
        let content = merge_cp949("日本語😀", "기능-é");
        assert_eq!(
            decode(&content, Encoding::Cp949),
            "한글\n<<<<<<< ours\nb\n=======\nc\n>>>>>>> theirs\n"
        );
    }

    #[test]
    fn a_broken_byte_keeps_the_merge_and_plain_labels() {
        let file = |first: &[u8], last: &[u8]| -> Vec<u8> {
            let lines = HANGUL.repeat(20);
            [first, &lines, b"\xFF\n", &lines, last].concat()
        };
        let base = file(b"a\n", b"z\n");
        assert!(detect(&base).splits_into_lines());
        let ours = file(b"A\n", b"z\n");
        let theirs = file(b"a\n", b"Z\n");
        let merged = merge_lines(&base, &ours, &theirs, "로그인", "기능추가");
        assert_eq!(merged.conflicts, 0);
        assert_eq!(merged.content, file(b"A\n", b"Z\n"));

        let theirs = file(b"B\n", b"z\n");
        let merged = merge_lines(&base, &ours, &theirs, "로그인", "topic");
        assert!(
            merged
                .content
                .starts_with(b"<<<<<<< ours\nA\n=======\nB\n>>>>>>> topic\n")
        );

        let merged = merge_lines(b"", HANGUL, b"\xFF\n", "로그인", "기능추가");
        assert!(merged.content.starts_with(b"<<<<<<< ours\n"));
        assert!(merged.content.ends_with(b">>>>>>> theirs\n"));
    }

    #[test]
    fn labels_follow_the_side_that_has_hangul() {
        let merged = merge_lines(b"", b"plain\n", HANGUL, "로그인", "기능추가");
        assert_eq!(detect(&merged.content), Encoding::Cp949);
        let merged = merge_lines(b"", b"plain\n", "한글\n".as_bytes(), "로그인", "기능추가");
        assert_eq!(
            merged.content,
            "<<<<<<< 로그인\nplain\n=======\n한글\n>>>>>>> 기능추가\n".as_bytes()
        );
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound as u64) as usize
        }

        fn text(&mut self, longest: usize, alphabet: usize) -> Vec<u8> {
            let mut text = Vec::new();

            for _ in 0..self.below(longest + 1) {
                self.add_line(&mut text, alphabet);
            }

            self.maybe_drop_final_newline(&mut text);
            text
        }

        fn add_line(&mut self, text: &mut Vec<u8>, alphabet: usize) {
            text.push(b'a' + self.below(alphabet) as u8);
            let newline: &[u8] = if self.below(8) == 0 { b"\r\n" } else { b"\n" };
            text.extend_from_slice(newline);
        }

        fn maybe_drop_final_newline(&mut self, text: &mut Vec<u8>) {
            if self.below(4) == 0 && text.last() == Some(&b'\n') {
                text.pop();
            }
        }

        fn edited(&mut self, text: &[u8], alphabet: usize) -> Vec<u8> {
            let mut output = Vec::new();

            for line in split_lines(text) {
                match self.below(10) {
                    0 => {}
                    1 => self.add_line(&mut output, alphabet),
                    2 => {
                        self.add_line(&mut output, alphabet);
                        output.extend_from_slice(line);
                    }
                    _ => output.extend_from_slice(line),
                }

                if !line.ends_with(b"\n") && output.last().is_some_and(|&byte| byte != b'\n') {
                    output.extend_from_slice(b"\n");
                }
            }

            self.maybe_drop_final_newline(&mut output);
            output
        }
    }

    fn assert_sides_are_covered(versions: &Versions, segments: &[Segment]) {
        let mut our_position = 0;
        let mut their_position = 0;

        for segment in segments {
            assert_eq!(segment.ours.start, our_position);
            assert_eq!(segment.theirs.start, their_position);
            our_position = segment.ours.end;
            their_position = segment.theirs.end;

            let our_lines = &versions.ours[segment.ours.clone()];
            let their_lines = &versions.theirs[segment.theirs.clone()];
            assert_eq!(segment.kind == Kind::Agreed, our_lines == their_lines);
        }

        assert_eq!(our_position, versions.ours.len());
        assert_eq!(their_position, versions.theirs.len());
    }

    fn apply_both_when_apart(versions: &Versions) -> Option<Vec<u8>> {
        let ours = find_changes(&versions.base, &versions.ours, Goal::SafeMerge);
        let theirs = find_changes(&versions.base, &versions.theirs, Goal::SafeMerge);
        let mut edits: Vec<(Range<usize>, &[&[u8]])> = Vec::new();

        for change in &ours {
            edits.push((change.old.clone(), &versions.ours[change.new.clone()]));
        }

        for change in &theirs {
            edits.push((change.old.clone(), &versions.theirs[change.new.clone()]));
        }

        edits.sort_by_key(|(range, _)| (range.start, range.end));

        if edits
            .windows(2)
            .any(|pair| pair[0].0.end >= pair[1].0.start)
        {
            return None;
        }

        let mut content = Vec::new();
        let mut position = 0;

        for (range, lines) in edits {
            append(&mut content, &versions.base[position..range.start]);
            append(&mut content, lines);
            position = range.end;
        }

        append(&mut content, &versions.base[position..]);
        Some(content)
    }

    #[test]
    fn random_merges_lose_nothing() {
        let mut random = Random(0x5EED_0002);
        let mut conflicted = 0;
        let mut applied = 0;

        for round in 0..10_000 {
            let alphabet = 2 + round % 12;
            let base = random.text(14, alphabet);
            let ours = random.edited(&base, alphabet);
            let theirs = random.edited(&base, alphabet);
            let versions = Versions {
                base: split_lines(&base),
                ours: split_lines(&ours),
                theirs: split_lines(&theirs),
            };
            let aligned = align(&versions);
            assert_sides_are_covered(&versions, &aligned);

            for segment in &aligned {
                if segment.kind == Kind::OursChanged || segment.kind == Kind::TheirsChanged {
                    assert_unchanged_side_equals_base(&versions, segment);
                }
            }

            let joined = join_close_conflicts(aligned, &versions);
            assert_sides_are_covered(&versions, &joined);

            let merged = merge_lines(&base, &ours, &theirs, "main", "topic");
            conflicted += usize::from(merged.conflicts > 0);

            if let Some(expected) = apply_both_when_apart(&versions) {
                applied += 1;
                assert_eq!(
                    merged,
                    Merged {
                        content: expected,
                        conflicts: 0
                    }
                );
            }

            assert_eq!(
                merged.conflicts,
                joined
                    .iter()
                    .filter(|part| part.kind == Kind::Conflict)
                    .count()
            );

            assert_eq!(
                merge_lines(&base, &ours, &base, "", ""),
                Merged {
                    content: ours.clone(),
                    conflicts: 0
                }
            );
            assert_eq!(
                merge_lines(&base, &base, &theirs, "", ""),
                Merged {
                    content: theirs.clone(),
                    conflicts: 0
                }
            );
            assert_eq!(
                merge_lines(&base, &ours, &ours, "", ""),
                Merged {
                    content: ours.clone(),
                    conflicts: 0
                }
            );
        }

        assert!((2_000..8_000).contains(&conflicted), "{conflicted}");
        assert!(applied > 1_500, "{applied}");
    }

    fn assert_unchanged_side_equals_base(versions: &Versions, segment: &Segment) {
        let (unchanged, side) = match segment.kind {
            Kind::OursChanged => (&versions.theirs[segment.theirs.clone()], &versions.theirs),
            _ => (&versions.ours[segment.ours.clone()], &versions.ours),
        };
        let changes = find_changes(&versions.base, side, Goal::SafeMerge);
        let range = match segment.kind {
            Kind::OursChanged => segment.theirs.clone(),
            _ => segment.ours.clone(),
        };
        let offset: isize = changes
            .iter()
            .filter(|change| change.new.end <= range.start)
            .map(|change| change.old.len() as isize - change.new.len() as isize)
            .sum();
        let base_start = (range.start as isize + offset) as usize;

        assert_eq!(
            unchanged,
            &versions.base[base_start..base_start + range.len()]
        );
        assert!(
            changes
                .iter()
                .all(|change| change.new.end <= range.start || change.new.start >= range.end)
        );
    }
}
