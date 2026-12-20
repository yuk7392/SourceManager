pub fn closest<'a>(typed: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let typed = typed.to_lowercase();
    let most = match typed.trim_start_matches('-').chars().count() {
        0..=1 => 0,
        2..=4 => 1,
        5..=7 => 2,
        _ => 3,
    };
    candidates
        .into_iter()
        .map(|candidate| (distance(&typed, &candidate.to_lowercase()), candidate))
        .filter(|(distance, _)| *distance <= most)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

fn distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut rows = vec![vec![0; right.len() + 1]; left.len() + 1];
    rows[0] = (0..=right.len()).collect();
    for row in 1..=left.len() {
        rows[row][0] = row;
        for column in 1..=right.len() {
            let is_different = left[row - 1] != right[column - 1];
            let mut least = (rows[row - 1][column - 1] + usize::from(is_different))
                .min(rows[row - 1][column] + 1)
                .min(rows[row][column - 1] + 1);
            let is_swapped = row > 1
                && column > 1
                && left[row - 1] == right[column - 2]
                && left[row - 2] == right[column - 1];
            if is_swapped {
                least = least.min(rows[row - 2][column - 2] + 1);
            }

            rows[row][column] = least;
        }
    }

    rows[left.len()][right.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_was_probably_meant() {
        let names = [
            "commit", "status", "log", "diff", "switch", "branch", "show",
        ];
        let find = |typed| closest(typed, names);
        assert_eq!(find("comit"), Some("commit"));
        assert_eq!(find("stauts"), Some("status"));
        assert_eq!(find("STATUS"), Some("status"));
        assert_eq!(find("brnach"), Some("branch"));
        assert_eq!(find("lgo"), Some("log"));
        assert_eq!(closest("faeture", ["main", "Feature"]), Some("Feature"));
        assert_eq!(find("foo"), None);
        assert_eq!(find("frobnicate"), None);
        assert_eq!(find("x"), None);
        assert_eq!(closest("--jsno", ["--json", "--list"]), Some("--json"));
        assert_eq!(closest("-M", ["-m"]), Some("-m"));
        assert_eq!(closest("-x", ["-m"]), None);
    }
}
