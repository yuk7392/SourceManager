use std::collections::HashMap;

use sourcemanager::text::merge::merge_lines;

struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % bound as u64) as usize
    }

    fn filler(&mut self) -> String {
        ["}", "", "    }", "{"][self.below(4)].to_string()
    }
}

struct Edited {
    lines: Vec<String>,
    added: Vec<String>,
    removed: Vec<String>,
}

fn edit(random: &mut Random, base: &[String], side: &str, calm: usize) -> Edited {
    let mut edited = Edited {
        lines: Vec::new(),
        added: Vec::new(),
        removed: Vec::new(),
    };

    for line in base {
        let action = random.below(calm);
        let adds = matches!(action, 0 | 1);
        let removes = matches!(action, 1 | 2);

        if adds {
            for _ in 0..=random.below(3) {
                let new_line = format!("{side} {}", edited.added.len());
                edited.lines.push(new_line.clone());
                edited.added.push(new_line);

                if random.below(4) == 0 {
                    edited.lines.push(random.filler());
                }
            }
        }

        if removes {
            edited.removed.push(line.clone());
        } else {
            edited.lines.push(line.clone());
        }
    }

    edited
}

#[derive(Default)]
struct Places {
    outside: usize,
    ours: usize,
    theirs: usize,
}

fn locate(merged: &str) -> HashMap<&str, Places> {
    let mut places: HashMap<&str, Places> = HashMap::new();
    let mut region = 0;

    for line in merged.lines() {
        match line {
            "<<<<<<< main" => region = 1,
            "=======" => region = 2,
            ">>>>>>> topic" => region = 0,
            _ => {
                let place = places.entry(line).or_default();

                match region {
                    0 => place.outside += 1,
                    1 => place.ours += 1,
                    _ => place.theirs += 1,
                }
            }
        }
    }

    places
}

pub fn check_traceable_merges(seed: u64, rounds: usize) -> (usize, usize) {
    let mut random = Random(seed);
    let mut clean = 0;
    let mut conflicted = 0;

    for round in 0..rounds {
        let length = random.below(60);
        let base: Vec<String> = (0..length)
            .map(|index| match random.below(5) {
                0 => random.filler(),
                _ => format!("base {index}"),
            })
            .collect();
        let calm = 5 + random.below(40);
        let ours = edit(&mut random, &base, "ours", calm);
        let theirs = edit(&mut random, &base, "theirs", calm);
        let newline = if random.below(4) == 0 { "\r\n" } else { "\n" };
        let text = |lines: &[String]| -> String {
            lines.iter().flat_map(|line| [line, newline]).collect()
        };
        let (base_text, our_text, their_text) =
            (text(&base), text(&ours.lines), text(&theirs.lines));
        let result = merge_lines(
            base_text.as_bytes(),
            our_text.as_bytes(),
            their_text.as_bytes(),
            "main",
            "topic",
        );
        let merged = String::from_utf8(result.content).expect("merged text stays valid");
        let places = locate(&merged);
        let nowhere = Places::default();
        let place_of = |line: &str| places.get(line).unwrap_or(&nowhere);
        let context = || {
            format!(
                "round {round}\n--base\n{base_text}\n--ours\n{our_text}\n--theirs\n{their_text}\n--merged\n{merged}"
            )
        };

        for line in &ours.added {
            let place = place_of(line);
            assert_eq!(
                (place.outside + place.ours, place.theirs),
                (1, 0),
                "our added line {line}: {}",
                context()
            );
        }

        for line in &theirs.added {
            let place = place_of(line);
            assert_eq!(
                (place.outside + place.theirs, place.ours),
                (1, 0),
                "their added line {line}: {}",
                context()
            );
        }

        for line in base.iter().filter(|line| line.starts_with("base")) {
            let place = place_of(line);
            let found = (place.outside, place.ours, place.theirs);
            let acceptable = match (ours.removed.contains(line), theirs.removed.contains(line)) {
                (false, false) => matches!(found, (1, 0, 0) | (0, 1, 1)),
                (true, false) => matches!(found, (0, 0, 0 | 1)),
                (false, true) => matches!(found, (0, 0 | 1, 0)),
                (true, true) => found == (0, 0, 0),
            };
            assert!(acceptable, "base line {line} at {found:?}: {}", context());
        }

        if result.conflicts == 0 {
            clean += 1;
        } else {
            conflicted += 1;
        }
    }

    (clean, conflicted)
}

#[test]
fn every_change_of_both_sides_is_traceable_in_the_result() {
    let (clean, conflicted) = check_traceable_merges(0x5EED_0003, 8_000);

    assert!(clean > 1_500 && conflicted > 1_500, "{clean} {conflicted}");
}

#[test]
fn large_unrelated_files_merge_in_bounded_time() {
    let started = std::time::Instant::now();
    let text = |side: &str| -> Vec<u8> {
        (0..100_000)
            .flat_map(|index| format!("{side} {index}\n").into_bytes())
            .collect()
    };
    let merged = merge_lines(
        &text("base"),
        &text("ours"),
        &text("theirs"),
        "main",
        "topic",
    );

    assert_eq!(merged.conflicts, 1);
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}
