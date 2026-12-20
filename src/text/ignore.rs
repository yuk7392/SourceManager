use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::decode::{Encoding, UTF8_BOM, decode, detect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    None,
    Ignored,
    Included,
}

#[derive(Clone, Default)]
pub struct IgnoreSet {
    folders: ByteMap<FolderRules>,
    rule_count: u32,
}

impl IgnoreSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_file(&mut self, dir: &[u8], content: &[u8]) {
        let dir = dir.strip_suffix(b"/").unwrap_or(dir);
        let content = match detect(content) {
            encoding @ (Encoding::Utf16Le | Encoding::Utf16Be) => {
                Cow::Owned(decode(content, encoding).into_bytes())
            }
            _ => Cow::Borrowed(content.strip_prefix(UTF8_BOM).unwrap_or(content)),
        };
        let mut added = Vec::new();

        for line in content.split(|&byte| byte == b'\n') {
            if let Some(rule) = parse_line(line) {
                added.push(rule);
            }
        }

        if added.is_empty() {
            return;
        }

        let folder = self.folders.entry(dir.to_ascii_lowercase()).or_default();

        for rule in added {
            self.rule_count += 1;
            folder.add(rule, self.rule_count);
        }
    }

    pub fn check(&self, path: &[u8], is_dir: bool) -> Verdict {
        if self.folders.is_empty() || path.is_empty() {
            return Verdict::None;
        }

        let folded = path.to_ascii_lowercase();
        let name_start = folded
            .iter()
            .rposition(|&byte| byte == b'/')
            .map_or(0, |slash| slash + 1);
        let mut strongest = None;

        if let Some(root) = self.folders.get(b"".as_slice()) {
            root.find_stronger(&folded, name_start, is_dir, &mut strongest);

            if self.folders.len() == 1 {
                return verdict_of(strongest);
            }
        }

        for slash in 0..name_start {
            if folded[slash] != b'/' {
                continue;
            }

            if let Some(folder) = self.folders.get(&folded[..slash]) {
                let inside = slash + 1;
                folder.find_stronger(
                    &folded[inside..],
                    name_start - inside,
                    is_dir,
                    &mut strongest,
                );
            }
        }

        verdict_of(strongest)
    }

    pub fn is_ignored(&self, path: &[u8], is_dir: bool) -> bool {
        let is_parent_ignored = path
            .iter()
            .enumerate()
            .filter(|&(_, &byte)| byte == b'/')
            .any(|(slash, _)| self.check(&path[..slash], true) == Verdict::Ignored);

        is_parent_ignored || self.check(path, is_dir) == Verdict::Ignored
    }
}

fn verdict_of(strongest: Option<Ranked>) -> Verdict {
    match strongest {
        None => Verdict::None,
        Some(rule) if rule.negated => Verdict::Included,
        Some(_) => Verdict::Ignored,
    }
}

#[derive(Clone, Copy)]
struct Ranked {
    order: u32,
    negated: bool,
}

fn keep_stronger(strongest: &mut Option<Ranked>, candidate: Option<Ranked>) {
    if let Some(candidate) = candidate
        && strongest.is_none_or(|current| current.order < candidate.order)
    {
        *strongest = Some(candidate);
    }
}

#[derive(Clone, Copy, Default)]
struct LiteralRules {
    any: Option<Ranked>,
    directory_only: Option<Ranked>,
}

impl LiteralRules {
    fn add(&mut self, directory_only: bool, ranked: Ranked) {
        if directory_only {
            self.directory_only = Some(ranked);
        } else {
            self.any = Some(ranked);
        }
    }

    fn find_stronger(&self, is_dir: bool, strongest: &mut Option<Ranked>) {
        keep_stronger(strongest, self.any);

        if is_dir {
            keep_stronger(strongest, self.directory_only);
        }
    }
}

#[derive(Clone)]
struct GlobRule {
    ranked: Ranked,
    directory_only: bool,
    whole_path: bool,
    glob: Glob,
}

#[derive(Clone, Default)]
struct FolderRules {
    names: ByteMap<LiteralRules>,
    paths: ByteMap<LiteralRules>,
    suffixes: ByteMap<LiteralRules>,
    suffix_lengths: Vec<usize>,
    globs: Vec<GlobRule>,
}

impl FolderRules {
    fn add(&mut self, rule: Rule, order: u32) {
        let ranked = Ranked {
            order,
            negated: rule.negated,
        };

        match rule.matcher {
            Matcher::Name(name) => self
                .names
                .entry(name)
                .or_default()
                .add(rule.directory_only, ranked),
            Matcher::Path(path) => self
                .paths
                .entry(path)
                .or_default()
                .add(rule.directory_only, ranked),
            Matcher::NameSuffix(suffix) => {
                if !self.suffix_lengths.contains(&suffix.len()) {
                    self.suffix_lengths.push(suffix.len());
                }

                self.suffixes
                    .entry(suffix)
                    .or_default()
                    .add(rule.directory_only, ranked);
            }
            Matcher::NameGlob(glob) => self.globs.push(GlobRule {
                ranked,
                directory_only: rule.directory_only,
                whole_path: false,
                glob,
            }),
            Matcher::PathGlob(glob) => self.globs.push(GlobRule {
                ranked,
                directory_only: rule.directory_only,
                whole_path: true,
                glob,
            }),
        }
    }

    fn find_stronger(
        &self,
        path: &[u8],
        name_start: usize,
        is_dir: bool,
        strongest: &mut Option<Ranked>,
    ) {
        let name = &path[name_start..];

        if let Some(rules) = self.names.get(name) {
            rules.find_stronger(is_dir, strongest);
        }

        if !self.paths.is_empty()
            && let Some(rules) = self.paths.get(path)
        {
            rules.find_stronger(is_dir, strongest);
        }

        for &length in &self.suffix_lengths {
            if length <= name.len()
                && let Some(rules) = self.suffixes.get(&name[name.len() - length..])
            {
                rules.find_stronger(is_dir, strongest);
            }
        }

        if self.globs.is_empty() {
            return;
        }

        let present = LetterMask::of(path.iter().copied());

        for rule in self.globs.iter().rev() {
            if strongest.is_some_and(|current| current.order > rule.ranked.order) {
                break;
            }

            if rule.directory_only && !is_dir || !present.covers(rule.glob.required) {
                continue;
            }

            let subject = if rule.whole_path { path } else { name };

            if rule.glob.matches(subject) {
                *strongest = Some(rule.ranked);
                break;
            }
        }
    }
}

struct Rule {
    negated: bool,
    directory_only: bool,
    matcher: Matcher,
}

enum Matcher {
    Name(Vec<u8>),
    NameSuffix(Vec<u8>),
    NameGlob(Glob),
    Path(Vec<u8>),
    PathGlob(Glob),
}

fn parse_line(line: &[u8]) -> Option<Rule> {
    if line.first() == Some(&b'#') {
        return None;
    }

    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line = line.split(|&byte| byte == 0).next().unwrap_or(line);
    let line = trim_unescaped_trailing_spaces(line);

    let (negated, pattern) = match line.strip_prefix(b"!") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (directory_only, pattern) = match pattern.strip_suffix(b"/") {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };

    if pattern.is_empty() {
        return None;
    }

    let matcher = if pattern.contains(&b'/') {
        path_matcher(pattern.strip_prefix(b"/").unwrap_or(pattern))?
    } else {
        name_matcher(pattern)?
    };

    Some(Rule {
        negated,
        directory_only,
        matcher,
    })
}

fn trim_unescaped_trailing_spaces(line: &[u8]) -> &[u8] {
    let mut kept = 0;
    let mut at = 0;

    while at < line.len() {
        match line[at] {
            b' ' => {}
            b'\\' => {
                at += 1;
                kept = at + 1;
            }
            _ => kept = at + 1,
        }

        at += 1;
    }

    &line[..kept.min(line.len())]
}

fn name_matcher(pattern: &[u8]) -> Option<Matcher> {
    if literal_length(pattern) == pattern.len() {
        return Some(Matcher::Name(pattern.to_ascii_lowercase()));
    }

    if let Some(suffix) = pattern.strip_prefix(b"*")
        && literal_length(suffix) == suffix.len()
    {
        return Some(Matcher::NameSuffix(suffix.to_ascii_lowercase()));
    }

    Glob::compile(pattern).map(Matcher::NameGlob)
}

fn path_matcher(pattern: &[u8]) -> Option<Matcher> {
    if literal_length(pattern) == pattern.len() {
        return Some(Matcher::Path(pattern.to_ascii_lowercase()));
    }

    Glob::compile(pattern).map(Matcher::PathGlob)
}

fn literal_length(pattern: &[u8]) -> usize {
    pattern
        .iter()
        .position(|byte| matches!(byte, b'*' | b'?' | b'[' | b'\\'))
        .unwrap_or(pattern.len())
}

#[derive(Clone, Debug)]
enum Token {
    Byte(u8),
    OneOf(Box<ByteSet>),
    WithinFolder,
    Everything,
    Folders,
}

#[derive(Clone, Debug)]
struct Glob {
    prefix: Vec<u8>,
    tokens: Vec<Token>,
    first: ByteSet,
    last: ByteSet,
    required: LetterMask,
}

impl Glob {
    fn compile(pattern: &[u8]) -> Option<Self> {
        let prefix_length = literal_length(pattern);
        let prefix = pattern[..prefix_length].to_ascii_lowercase();
        let tokens = parse_tokens(pattern, prefix_length)?;
        let first = match prefix.first() {
            Some(&byte) => ByteSet::single(byte),
            None => edge_set(tokens.first()),
        };
        let last = edge_set(tokens.last());
        let literals = tokens.iter().filter_map(|token| match token {
            Token::Byte(byte) => Some(*byte),
            _ => None,
        });
        let required = LetterMask::of(prefix.iter().copied().chain(literals));

        Some(Self {
            prefix,
            tokens,
            first,
            last,
            required,
        })
    }

    fn matches(&self, folded: &[u8]) -> bool {
        let (Some(&first), Some(&last)) = (folded.first(), folded.last()) else {
            return false;
        };

        if !self.first.contains(first) || !self.last.contains(last) {
            return false;
        }

        folded
            .strip_prefix(self.prefix.as_slice())
            .is_some_and(|rest| tokens_match(&self.tokens, rest))
    }
}

fn edge_set(token: Option<&Token>) -> ByteSet {
    match token {
        Some(Token::Byte(byte)) => ByteSet::single(*byte),
        Some(Token::OneOf(set)) => **set,
        _ => ByteSet::full(),
    }
}

fn parse_tokens(pattern: &[u8], start: usize) -> Option<Vec<Token>> {
    let mut tokens = Vec::with_capacity(pattern.len() - start);
    let mut at = start;

    while at < pattern.len() {
        match pattern[at] {
            b'*' => {
                let star_start = at;

                while pattern.get(at) == Some(&b'*') {
                    at += 1;
                }

                let opens_folder = star_start == 0 || pattern[star_start - 1] == b'/';
                let rest = &pattern[at..];

                if at - star_start < 2 || !opens_folder {
                    tokens.push(Token::WithinFolder);
                } else if rest.first() == Some(&b'/') {
                    tokens.push(Token::Folders);
                    at += 1;
                } else if rest.is_empty() || rest.starts_with(b"\\/") {
                    tokens.push(Token::Everything);
                } else {
                    tokens.push(Token::WithinFolder);
                }
            }
            b'?' => {
                let mut any = ByteSet::full();
                any.remove(b'/');
                tokens.push(Token::OneOf(Box::new(any)));
                at += 1;
            }
            b'[' => {
                let (set, after) = parse_set(pattern, at)?;
                tokens.push(Token::OneOf(Box::new(set)));
                at = after;
            }
            b'\\' => {
                tokens.push(Token::Byte(*pattern.get(at + 1)?));
                at += 2;
            }
            byte => {
                tokens.push(Token::Byte(byte.to_ascii_lowercase()));
                at += 1;
            }
        }
    }

    Some(tokens)
}

fn parse_set(pattern: &[u8], open: usize) -> Option<(ByteSet, usize)> {
    let mut set = ByteSet::default();
    let mut at = open + 1;
    let negated = matches!(pattern.get(at), Some(b'!' | b'^'));

    if negated {
        at += 1;
    }

    let mut range_start = None;

    loop {
        let byte = *pattern.get(at)?;
        let next = pattern.get(at + 1).copied();

        if byte == b'\\' {
            at += 1;
            let escaped = *pattern.get(at)?;
            set.insert(escaped);
            range_start = Some(escaped);
        } else if let (b'-', Some(start), Some(_)) =
            (byte, range_start, next.filter(|&end| end != b']'))
        {
            at += 1;

            if pattern[at] == b'\\' {
                at += 1;
            }

            set.insert_range(start, *pattern.get(at)?);
            range_start = None;
        } else if byte == b'[' && next == Some(b':') {
            let name_start = at + 2;
            let close = name_start + pattern[name_start..].iter().position(|&b| b == b']')?;

            match pattern[name_start..close].strip_suffix(b":") {
                Some(name) => {
                    set.insert_class(name)?;
                    at = close;
                    range_start = None;
                }
                None => {
                    set.insert(b'[');
                    range_start = Some(b'[');
                }
            }
        } else {
            set.insert(byte);
            range_start = Some(byte);
        }

        at += 1;

        if *pattern.get(at)? == b']' {
            break;
        }
    }

    if negated {
        set.invert();
    }

    set.remove(b'/');
    Some((set, at + 1))
}

fn tokens_match(tokens: &[Token], text: &[u8]) -> bool {
    struct Retry {
        token: usize,
        text: usize,
    }

    let mut token_at = 0;
    let mut text_at = 0;
    let mut within_folder: Option<Retry> = None;
    let mut across_folders: Option<(Retry, bool)> = None;

    loop {
        let accepted = match tokens.get(token_at) {
            None if text_at == text.len() => return true,
            None => false,
            Some(Token::WithinFolder) => {
                token_at += 1;
                within_folder = Some(Retry {
                    token: token_at,
                    text: text_at,
                });
                continue;
            }
            Some(deep @ (Token::Everything | Token::Folders)) => {
                token_at += 1;
                let whole_folders = matches!(deep, Token::Folders);

                if token_at == tokens.len() && !whole_folders {
                    return true;
                }

                within_folder = None;
                across_folders = Some((
                    Retry {
                        token: token_at,
                        text: text_at,
                    },
                    whole_folders,
                ));
                continue;
            }
            Some(_) if text_at == text.len() => return false,
            Some(Token::Byte(byte)) => *byte == text[text_at],
            Some(Token::OneOf(set)) => set.contains(text[text_at]),
        };

        if accepted {
            token_at += 1;
            text_at += 1;
            continue;
        }

        if let Some(retry) = &mut within_folder {
            if text.get(retry.text).is_some_and(|&byte| byte != b'/') {
                retry.text += 1;
                token_at = retry.token;
                text_at = retry.text;
                continue;
            }

            within_folder = None;
        }

        let Some((retry, whole_folders)) = &mut across_folders else {
            return false;
        };

        let skipped = if *whole_folders {
            text[retry.text..].iter().position(|&byte| byte == b'/')
        } else {
            (retry.text < text.len()).then_some(0)
        };

        let Some(skipped) = skipped else {
            return false;
        };

        retry.text += skipped + 1;
        token_at = retry.token;
        text_at = retry.text;
    }
}

#[derive(Clone, Copy, Debug)]
struct LetterMask(u64);

impl LetterMask {
    fn of(bytes: impl Iterator<Item = u8>) -> Self {
        Self(bytes.fold(0, |mask, byte| {
            let offset = if byte < b'`' { 0x20 } else { 0x40 };
            mask | 1 << (byte.wrapping_sub(offset) & 63)
        }))
    }

    fn covers(self, required: Self) -> bool {
        required.0 & !self.0 == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ByteSet([u64; 4]);

impl ByteSet {
    fn full() -> Self {
        Self([u64::MAX; 4])
    }

    fn single(byte: u8) -> Self {
        let mut set = Self::default();
        set.insert(byte);
        set
    }

    fn contains(&self, byte: u8) -> bool {
        self.0[usize::from(byte >> 6)] >> (byte & 63) & 1 == 1
    }

    fn insert(&mut self, byte: u8) {
        self.0[usize::from(byte >> 6)] |= 1 << (byte & 63);
    }

    fn remove(&mut self, byte: u8) {
        self.0[usize::from(byte >> 6)] &= !(1 << (byte & 63));
    }

    fn invert(&mut self) {
        for word in &mut self.0 {
            *word = !*word;
        }
    }

    fn insert_where(&mut self, accepts: impl Fn(u8) -> bool) {
        for byte in 0..=u8::MAX {
            if accepts(byte) {
                self.insert(byte);
            }
        }
    }

    fn insert_range(&mut self, start: u8, end: u8) {
        let range = start..=end;
        self.insert_where(|byte| {
            range.contains(&byte) || range.contains(&byte.to_ascii_uppercase())
        });
    }

    fn insert_class(&mut self, name: &[u8]) -> Option<()> {
        let accepts: fn(&u8) -> bool = match name {
            b"alnum" => u8::is_ascii_alphanumeric,
            b"alpha" | b"upper" => u8::is_ascii_alphabetic,
            b"blank" => |byte| matches!(byte, b' ' | b'\t'),
            b"cntrl" => u8::is_ascii_control,
            b"digit" => u8::is_ascii_digit,
            b"graph" => u8::is_ascii_graphic,
            b"lower" => u8::is_ascii_lowercase,
            b"print" => |byte| matches!(byte, b' '..=b'~'),
            b"punct" => u8::is_ascii_punctuation,
            b"space" => |byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'),
            b"xdigit" => u8::is_ascii_hexdigit,
            _ => return None,
        };

        self.insert_where(|byte| accepts(&byte));
        Some(())
    }
}

type ByteMap<Value> = HashMap<Vec<u8>, Value, BuildHasherDefault<ShortKeyHasher>>;

#[derive(Default)]
struct ShortKeyHasher(u64);

impl ShortKeyHasher {
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

impl Hasher for ShortKeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(word));
        }
    }

    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }

    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_match(tokens: &[Token], text: &[u8]) -> bool {
        let Some((token, rest)) = tokens.split_first() else {
            return text.is_empty();
        };

        match token {
            Token::Byte(byte) => text.first() == Some(byte) && reference_match(rest, &text[1..]),
            Token::OneOf(set) => {
                text.first().is_some_and(|&byte| set.contains(byte))
                    && reference_match(rest, &text[1..])
            }
            Token::WithinFolder => (0..=text.len())
                .take_while(|&taken| !text[..taken].contains(&b'/'))
                .any(|taken| reference_match(rest, &text[taken..])),
            Token::Everything => {
                (0..=text.len()).any(|taken| reference_match(rest, &text[taken..]))
            }
            Token::Folders => (0..=text.len())
                .filter(|&taken| taken == 0 || text[taken - 1] == b'/')
                .any(|taken| reference_match(rest, &text[taken..])),
        }
    }

    #[test]
    fn greedy_matching_equals_exhaustive_matching() {
        let mut state = 0x5EED_0001_u64;
        let mut next = move |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound) as usize
        };
        let pieces: [&[u8]; 12] = [
            b"a", b"b", b"/", b"*", b"**", b"/**/", b"?", b"[ab]", b"[!a]", b"**/", b"/**", b"\\/",
        ];
        let mut matched = 0;

        for _ in 0..60_000 {
            let mut pattern = Vec::new();

            for _ in 0..=next(6) {
                pattern.extend_from_slice(pieces[next(12)]);
            }

            let text: Vec<u8> = (0..next(9)).map(|_| b"aab/"[next(4)]).collect();
            let Some(tokens) = parse_tokens(&pattern, 0) else {
                continue;
            };
            let expected = reference_match(&tokens, &text);
            matched += usize::from(expected);

            assert_eq!(
                tokens_match(&tokens, &text),
                expected,
                "{:?} against {:?}",
                String::from_utf8_lossy(&pattern),
                String::from_utf8_lossy(&text)
            );
        }

        assert!(matched > 5_000, "only {matched} matches were exercised");
    }

    #[test]
    fn broken_patterns_never_match() {
        for pattern in [
            "[abc",
            "a[",
            "[[:nope:]]",
            "tail\\",
            "[a-",
            "[!",
            "[[:alpha:",
        ] {
            assert!(
                Glob::compile(pattern.as_bytes()).is_none(),
                "{pattern} compiled"
            );
        }
    }
}
