use std::collections::HashMap;
use std::ops::Range;

pub const DEFAULT_CONTEXT: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk<'a> {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<HunkLine<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkLine<'a> {
    pub kind: LineKind,
    pub old_number: Option<usize>,
    pub new_number: Option<usize>,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Removed,
    Added,
}

impl<'a> HunkLine<'a> {
    pub fn has_newline(&self) -> bool {
        self.bytes.ends_with(b"\n")
    }

    pub fn has_crlf(&self) -> bool {
        self.bytes.ends_with(b"\r\n")
    }

    pub fn text(&self) -> &'a [u8] {
        let bytes = self.bytes;

        bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .unwrap_or(bytes)
    }
}

pub fn diff_lines<'a>(old: &'a [u8], new: &'a [u8]) -> Vec<Hunk<'a>> {
    diff_lines_with_context(old, new, DEFAULT_CONTEXT)
}

pub fn diff_lines_with_context<'a>(old: &'a [u8], new: &'a [u8], context: usize) -> Vec<Hunk<'a>> {
    let old = split_lines(old);
    let new = split_lines(new);
    let changes = find_changes(&old, &new, Goal::ShortDisplay);

    changes
        .chunk_by(|before, after| after.old.start - before.old.end <= context.saturating_mul(2))
        .map(|group| build_hunk(&old, &new, group, context))
        .collect()
}

fn build_hunk<'a>(
    old: &[&'a [u8]],
    new: &[&'a [u8]],
    group: &[Change],
    context: usize,
) -> Hunk<'a> {
    let first = &group[0];
    let last = &group[group.len() - 1];
    let lead = context.min(first.old.start);
    let trail = context.min(old.len() - last.old.end);
    let old_range = first.old.start - lead..last.old.end + trail;
    let new_range = first.new.start - lead..last.new.end + trail;
    let mut lines = Vec::with_capacity(old_range.len() + new_range.len());
    let mut old_at = old_range.start;
    let mut new_at = new_range.start;

    let push_context = |lines: &mut Vec<HunkLine<'a>>, old_at: usize, new_at: usize| {
        lines.push(HunkLine {
            kind: LineKind::Context,
            old_number: Some(old_at + 1),
            new_number: Some(new_at + 1),
            bytes: old[old_at],
        });
    };

    for change in group {
        while old_at < change.old.start {
            push_context(&mut lines, old_at, new_at);
            old_at += 1;
            new_at += 1;
        }

        lines.extend(change.old.clone().map(|index| HunkLine {
            kind: LineKind::Removed,
            old_number: Some(index + 1),
            new_number: None,
            bytes: old[index],
        }));
        lines.extend(change.new.clone().map(|index| HunkLine {
            kind: LineKind::Added,
            old_number: None,
            new_number: Some(index + 1),
            bytes: new[index],
        }));
        old_at = change.old.end;
        new_at = change.new.end;
    }

    while old_at < old_range.end {
        push_context(&mut lines, old_at, new_at);
        old_at += 1;
        new_at += 1;
    }

    Hunk {
        old_start: unified_start(&old_range),
        old_count: old_range.len(),
        new_start: unified_start(&new_range),
        new_count: new_range.len(),
        lines,
    }
}

fn unified_start(range: &Range<usize>) -> usize {
    if range.is_empty() {
        range.start
    } else {
        range.start + 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

impl Change {
    fn is_one_sided(&self) -> bool {
        self.old.is_empty() || self.new.is_empty()
    }

    fn moved_up(&self, distance: usize) -> Self {
        Self {
            old: self.old.start - distance..self.old.end - distance,
            new: self.new.start - distance..self.new.end - distance,
        }
    }

    fn moved_down(&self, distance: usize) -> Self {
        Self {
            old: self.old.start + distance..self.old.end + distance,
            new: self.new.start + distance..self.new.end + distance,
        }
    }

    fn joined_with(&self, following: &Self) -> Self {
        Self {
            old: self.old.start..following.old.end,
            new: self.new.start..following.new.end,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Goal {
    ShortDisplay,
    SafeMerge,
}

pub(crate) fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|&byte| byte == b'\n').collect()
}

pub(crate) fn find_changes(old: &[&[u8]], new: &[&[u8]], goal: Goal) -> Vec<Change> {
    if old == new {
        return Vec::new();
    }

    let mut numbers = HashMap::new();
    let mut number_of = |line| {
        let next = u32::try_from(numbers.len()).expect("fewer than 2^32 distinct lines");
        *numbers.entry(line).or_insert(next)
    };
    let old_ids: Vec<u32> = old.iter().map(|&line| number_of(line)).collect();
    let new_ids: Vec<u32> = new.iter().map(|&line| number_of(line)).collect();
    let distinct = numbers.len();
    let sides = Sides {
        old_ids: &old_ids,
        new_ids: &new_ids,
        old_lines: old,
        new_lines: new,
    };
    let flags = compare(sides, distinct, goal);

    settle(collect_changes(&flags), sides, goal)
}

pub(crate) fn has_words(line: &[u8]) -> bool {
    line.iter()
        .any(|byte| byte.is_ascii_alphanumeric() || !byte.is_ascii())
}

fn common_prefix<Line: PartialEq>(old: &[Line], new: &[Line]) -> usize {
    old.iter()
        .zip(new)
        .take_while(|(left, right)| left == right)
        .count()
}

fn common_suffix<Line: PartialEq>(old: &[Line], new: &[Line]) -> usize {
    old.iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(left, right)| left == right)
        .count()
}

struct Flags {
    old: Vec<bool>,
    new: Vec<bool>,
}

fn collect_changes(flags: &Flags) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut old_at = 0;
    let mut new_at = 0;

    while old_at < flags.old.len() || new_at < flags.new.len() {
        let old_start = old_at;
        let new_start = new_at;

        while flags.old.get(old_at) == Some(&true) {
            old_at += 1;
        }

        while flags.new.get(new_at) == Some(&true) {
            new_at += 1;
        }

        if old_at > old_start || new_at > new_start {
            changes.push(Change {
                old: old_start..old_at,
                new: new_start..new_at,
            });
        } else {
            old_at += 1;
            new_at += 1;
        }
    }

    changes
}

fn compare(sides: Sides, distinct: usize, goal: Goal) -> Flags {
    let (old, new) = (sides.old_ids, sides.new_ids);
    let mut flags = Flags {
        old: vec![false; old.len()],
        new: vec![false; new.len()],
    };
    let old_shared = keep_shared(old, new, distinct, &mut flags.old);
    let new_shared = keep_shared(new, old, distinct, &mut flags.new);
    let old_kept: Vec<u32> = old_shared.iter().map(|&index| old[index]).collect();
    let new_kept: Vec<u32> = new_shared.iter().map(|&index| new[index]).collect();
    let mut search = Search::new(distinct);
    let whole = Region {
        old: 0..old_kept.len(),
        new: 0..new_kept.len(),
        anchor_rounds: MAX_ANCHOR_ROUNDS,
    };
    let mut pending = match goal {
        Goal::ShortDisplay => vec![whole],
        Goal::SafeMerge => {
            let is_telling = |at: usize| has_words(sides.old_lines[old_shared[at]]);
            whole.split(&search.unique_anchors(&old_kept, &new_kept, is_telling))
        }
    };

    while let Some(region) = pending.pop() {
        let Region {
            mut old,
            mut new,
            anchor_rounds,
        } = region;
        let prefix = common_prefix(&old_kept[old.clone()], &new_kept[new.clone()]);
        old.start += prefix;
        new.start += prefix;
        let suffix = common_suffix(&old_kept[old.clone()], &new_kept[new.clone()]);
        old.end -= suffix;
        new.end -= suffix;

        if old.is_empty() || new.is_empty() {
            for index in old {
                flags.old[old_shared[index]] = true;
            }

            for index in new {
                flags.new[new_shared[index]] = true;
            }

            continue;
        }

        let old_part = &old_kept[old.clone()];
        let new_part = &new_kept[new.clone()];
        let mut trimmed = Region {
            old: old.clone(),
            new: new.clone(),
            anchor_rounds,
        };
        let middle = match goal {
            Goal::ShortDisplay => Some(search.middle(old_part, new_part)),
            Goal::SafeMerge => None,
        };

        if let Some(Middle::Shortest(cut)) = middle {
            pending.extend(trimmed.split(&[cut]));
            continue;
        }

        if anchor_rounds > 0 {
            let anchors = search.unique_anchors(old_part, new_part, |_| true);

            if !anchors.is_empty() {
                trimmed.anchor_rounds -= 1;
                pending.extend(trimmed.split(&anchors));
                continue;
            }
        }

        let (Middle::Shortest(cut) | Middle::GaveUp(cut)) =
            middle.unwrap_or_else(|| search.middle(old_part, new_part));
        pending.extend(trimmed.split(&[cut]));
    }

    flags
}

fn keep_shared(ids: &[u32], others: &[u32], distinct: usize, changed: &mut [bool]) -> Vec<usize> {
    let mut present = vec![false; distinct];

    for &id in others {
        present[id as usize] = true;
    }

    let mut kept = Vec::new();

    for (index, &id) in ids.iter().enumerate() {
        if present[id as usize] {
            kept.push(index);
        } else {
            changed[index] = true;
        }
    }

    kept
}

const MAX_SEARCH_DEPTH: usize = 1024;
const MAX_ANCHOR_ROUNDS: usize = 8;
const UNREACHED: isize = isize::MIN / 2;

struct Region {
    old: Range<usize>,
    new: Range<usize>,
    anchor_rounds: usize,
}

impl Region {
    fn split(&self, cuts: &[(usize, usize)]) -> Vec<Self> {
        let mut parts = Vec::with_capacity(cuts.len() + 1);
        let mut old_from = self.old.start;
        let mut new_from = self.new.start;
        let end = (self.old.len(), self.new.len());

        for &(old_cut, new_cut) in cuts.iter().chain([&end]) {
            let old_to = self.old.start + old_cut;
            let new_to = self.new.start + new_cut;
            parts.push(Self {
                old: old_from..old_to,
                new: new_from..new_to,
                anchor_rounds: self.anchor_rounds,
            });
            old_from = old_to;
            new_from = new_to;
        }

        parts
    }
}

enum Middle {
    Shortest((usize, usize)),
    GaveUp((usize, usize)),
}

struct Search {
    forward: Vec<isize>,
    backward: Vec<isize>,
    sightings: Vec<Sighting>,
}

#[derive(Clone, Copy, Default)]
struct Sighting {
    old_count: u32,
    new_count: u32,
    new_position: usize,
}

impl Search {
    fn new(distinct: usize) -> Self {
        Self {
            forward: vec![UNREACHED; 2 * MAX_SEARCH_DEPTH + 3],
            backward: vec![UNREACHED; 2 * MAX_SEARCH_DEPTH + 3],
            sightings: vec![Sighting::default(); distinct],
        }
    }

    fn middle(&mut self, old: &[u32], new: &[u32]) -> Middle {
        let old_length = old.len() as isize;
        let new_length = new.len() as isize;
        let center = MAX_SEARCH_DEPTH as isize + 1;
        let delta = old_length - new_length;
        let odd = delta % 2 != 0;
        let slot = |diagonal: isize| (center + diagonal) as usize;

        self.forward[slot(1)] = 0;
        self.backward[slot(1)] = 0;

        for depth in 0..=MAX_SEARCH_DEPTH as isize {
            for frontier in [&mut self.forward, &mut self.backward] {
                if depth > 0 {
                    frontier[slot(depth + 1)] = UNREACHED;
                }

                frontier[slot(-depth - 1)] = UNREACHED;
            }

            for diagonal in diagonals(depth, old_length, new_length) {
                let reached = advance(
                    &self.forward,
                    slot(diagonal),
                    diagonal,
                    (old_length, new_length),
                    |old_at, new_at| old[old_at] == new[new_at],
                );
                self.forward[slot(diagonal)] = reached;
                let opposite = delta - diagonal;

                if odd
                    && reached >= 0
                    && opposite.abs() < depth
                    && reached + self.backward[slot(opposite)] >= old_length
                {
                    return Middle::Shortest((reached as usize, (reached - diagonal) as usize));
                }
            }

            for diagonal in diagonals(depth, old_length, new_length) {
                let reached = advance(
                    &self.backward,
                    slot(diagonal),
                    diagonal,
                    (old_length, new_length),
                    |old_at, new_at| old[old.len() - 1 - old_at] == new[new.len() - 1 - new_at],
                );
                self.backward[slot(diagonal)] = reached;
                let opposite = delta - diagonal;

                if !odd
                    && reached >= 0
                    && opposite.abs() <= depth
                    && reached + self.forward[slot(opposite)] >= old_length
                {
                    return Middle::Shortest((
                        (old_length - reached) as usize,
                        (new_length - reached + diagonal) as usize,
                    ));
                }
            }
        }

        let furthest = |frontier: &[isize]| {
            diagonals(MAX_SEARCH_DEPTH as isize, old_length, new_length)
                .map(|diagonal| (frontier[slot(diagonal)], diagonal))
                .filter(|&(reached, _)| reached >= 0)
                .map(|(reached, diagonal)| (reached, reached - diagonal))
                .max_by_key(|&(old_at, new_at)| old_at + new_at)
                .unwrap_or((0, 0))
        };
        let from_start = furthest(&self.forward);
        let from_end = furthest(&self.backward);

        if from_start.0 + from_start.1 >= from_end.0 + from_end.1 {
            Middle::GaveUp((from_start.0 as usize, from_start.1 as usize))
        } else {
            Middle::GaveUp((
                (old_length - from_end.0) as usize,
                (new_length - from_end.1) as usize,
            ))
        }
    }

    fn unique_anchors(
        &mut self,
        old: &[u32],
        new: &[u32],
        accepts: impl Fn(usize) -> bool,
    ) -> Vec<(usize, usize)> {
        for &id in old {
            self.sightings[id as usize].old_count += 1;
        }

        for (position, &id) in new.iter().enumerate() {
            let sighting = &mut self.sightings[id as usize];
            sighting.new_count += 1;
            sighting.new_position = position;
        }

        let pairs: Vec<(usize, usize)> = old
            .iter()
            .enumerate()
            .filter_map(|(old_position, &id)| {
                let sighting = self.sightings[id as usize];
                (sighting.old_count == 1 && sighting.new_count == 1 && accepts(old_position))
                    .then_some((old_position, sighting.new_position))
            })
            .collect();

        for &id in old.iter().chain(new) {
            self.sightings[id as usize] = Sighting::default();
        }

        longest_increasing(&pairs)
    }
}

fn diagonals(depth: isize, old_length: isize, new_length: isize) -> impl Iterator<Item = isize> {
    let clamp = |length: isize| {
        if depth <= length {
            depth
        } else {
            length - (depth - length) % 2
        }
    };
    let lowest = -clamp(new_length);
    let highest = clamp(old_length);

    (lowest..=highest).step_by(2)
}

fn advance(
    frontier: &[isize],
    slot: usize,
    diagonal: isize,
    (old_length, new_length): (isize, isize),
    same: impl Fn(usize, usize) -> bool,
) -> isize {
    let after_removal = frontier[slot - 1] + 1;
    let after_addition = frontier[slot + 1];
    let mut reached = UNREACHED;

    if after_removal <= old_length {
        reached = after_removal;
    }

    if after_addition - diagonal <= new_length {
        reached = reached.max(after_addition);
    }

    if reached < 0 {
        return UNREACHED;
    }

    while reached < old_length
        && reached - diagonal < new_length
        && same(reached as usize, (reached - diagonal) as usize)
    {
        reached += 1;
    }

    reached
}

fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; pairs.len()];

    for (index, &(_, new_position)) in pairs.iter().enumerate() {
        let length = tails.partition_point(|&tail| pairs[tail].1 < new_position);
        previous[index] = length.checked_sub(1).map(|before| tails[before]);

        if length == tails.len() {
            tails.push(index);
        } else {
            tails[length] = index;
        }
    }

    let mut chain = Vec::with_capacity(tails.len());
    let mut current = tails.last().copied();

    while let Some(index) = current {
        chain.push(pairs[index]);
        current = previous[index];
    }

    chain.reverse();
    chain
}

#[derive(Clone, Copy)]
struct Sides<'a> {
    old_ids: &'a [u32],
    new_ids: &'a [u32],
    old_lines: &'a [&'a [u8]],
    new_lines: &'a [&'a [u8]],
}

fn settle(changes: Vec<Change>, sides: Sides, goal: Goal) -> Vec<Change> {
    let mut settled: Vec<Change> = Vec::with_capacity(changes.len());
    let mut upcoming = changes.into_iter().peekable();

    while let Some(mut change) = upcoming.next() {
        loop {
            if !change.is_one_sided() {
                settled.push(change);
                break;
            }

            let (ids, range) = if change.old.is_empty() {
                (sides.new_ids, change.new.clone())
            } else {
                (sides.old_ids, change.old.clone())
            };
            let room_above = change.old.start - settled.last().map_or(0, |last| last.old.end);
            let room_below = upcoming
                .peek()
                .map_or(sides.old_ids.len(), |next| next.old.start)
                - change.old.end;
            let above = (1..=room_above)
                .take_while(|distance| ids[range.start - distance] == ids[range.end - distance])
                .count();

            if above == room_above
                && let Some(last) = settled.pop()
            {
                change = last.joined_with(&change.moved_up(above));
                continue;
            }

            let below = (0..room_below)
                .take_while(|distance| ids[range.start + distance] == ids[range.end + distance])
                .count();

            if below == room_below
                && let Some(next) = upcoming.next()
            {
                change = change.moved_down(below).joined_with(&next);
                continue;
            }

            let lowest = change.moved_down(below);
            settled.push(match goal {
                Goal::SafeMerge => lowest,
                Goal::ShortDisplay => most_readable(&lowest, above + below, sides),
            });
            break;
        }
    }

    settled
}

const MAX_PLACEMENTS: usize = 100;

fn most_readable(lowest: &Change, room: usize, sides: Sides) -> Change {
    let (lines, range) = if lowest.old.is_empty() {
        (sides.new_lines, &lowest.new)
    } else {
        (sides.old_lines, &lowest.old)
    };
    let best = (0..=room.min(MAX_PLACEMENTS))
        .min_by_key(|distance| {
            boundary_cost(lines, range.start - distance)
                + boundary_cost(lines, range.end - distance)
        })
        .unwrap_or(0);

    lowest.moved_up(best)
}

const MAX_BLANK_RUN: usize = 20;

fn boundary_cost(lines: &[&[u8]], at: usize) -> usize {
    const PER_INDENT: usize = 4;
    const AFTER_TEXT: usize = 3;
    const BEFORE_BLANK: usize = 2;
    const CLOSES_BLOCK: usize = 3;

    if at == lines.len() {
        return 0;
    }

    let above = &lines[..at];
    let indent = lines[at..]
        .iter()
        .take(MAX_BLANK_RUN)
        .find_map(|line| indentation(line))
        .unwrap_or(0);
    let mut cost = indent * PER_INDENT;

    if indentation(lines[at]).is_none() {
        cost += BEFORE_BLANK;
    }

    if let Some(indent_above) = above.last().and_then(|line| indentation(line)) {
        cost += AFTER_TEXT;

        if indent < indent_above {
            cost += CLOSES_BLOCK;
        }
    }

    cost
}

fn indentation(line: &[u8]) -> Option<usize> {
    const TAB_WIDTH: usize = 8;
    let mut width = 0;

    for byte in line {
        match byte {
            b' ' => width += 1,
            b'\t' => width += TAB_WIDTH - width % TAB_WIDTH,
            b'\r' | b'\n' => return None,
            _ => return Some(width),
        }
    }

    None
}
