//! Shortens paths in a list so that they fit, and so that what distinguishes a path from its
//! neighbors in the list stays readable.

use unicode_width::UnicodeWidthChar;

/// A part of a shortened path.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub text: String,
    /// Whether this part distinguishes the path from its neighbors.
    pub is_unique: bool,
}

/// Consecutive pieces of a path which are all in the neighbors, or all not.
struct Run {
    text: Vec<char>,
    /// The separator before the first piece.
    separator: Option<char>,
    is_common: bool,
    /// How many columns `text` needs.
    full_width: usize,
    /// How many columns to use.
    width: usize,
}

/// Parts of a text longer than this can be shortened to it: 2 columns, `…`, and 2 columns.
const SHORTEST: usize = 5;

/// How many columns a character needs.
fn char_width(character: char) -> usize {
    // A `?` is shown instead of a control character
    character.width().unwrap_or(1)
}

fn text_width(text: &[char]) -> usize {
    text.iter().copied().map(char_width).sum()
}

/// Counts how many of the first characters fit into `width` columns.
fn count_fitting<'a>(text: impl Iterator<Item = &'a char>, width: usize) -> usize {
    let mut needed = 0;
    let fits = |&character: &&char| {
        needed += char_width(*character);
        needed <= width
    };
    text.take_while(fits).count()
}

/// Leaves out characters in the middle of `text` if it needs more than `width` columns.
fn truncate_middle(text: &[char], width: usize) -> String {
    if text_width(text) <= width {
        return text.iter().collect();
    }
    if width < 3 {
        return text[..count_fitting(text.iter(), width)].iter().collect();
    }
    let left  = (width - 1) / 2;
    let right = width - 1 - left;
    let start = &text[..count_fitting(text.iter(), left)];
    let end   = &text[text.len() - count_fitting(text.iter().rev(), right)..];
    // An accent whose character is hidden would appear on the ellipsis
    let end = end.iter().skip_while(|&&character| char_width(character) == 0);
    start.iter().chain(&['…']).chain(end).collect()
}

/// Splits `path` after each separator. Without separators, each character becomes a piece.
///
/// Returns the pieces, each with the separator after it.
fn split<'a>(path: &'a [char], separators: &str) -> Vec<(&'a [char], Option<char>)> {
    if separators.is_empty() {
        return path.chunks(1).map(|piece| (piece, None)).collect();
    }
    path.split_inclusive(|&c| separators.contains(c))
        .map(|piece| match piece.split_last() {
            Some((&last, before)) if separators.contains(last) => (before, Some(last)),
            _ => (piece, None),
        })
        // `split_inclusive` doesn't return the empty piece at the end
        .chain(path.last().is_none_or(|&c| separators.contains(c)).then_some((&[][..], None)))
        .collect()
}

/// Finds the pieces that stay the same in the shortest list of edits (inserting, removing or
/// replacing a piece) that makes `new` out of `old`.
///
/// Returns for each piece of `old` whether it stays.
fn find_kept(old: &[&[char]], new: &[&[char]]) -> Vec<bool> {
    // The number of edits that make the first `j` pieces of `new` out of the first `i` of `old`
    let columns = new.len() + 1;
    let mut edits: Vec<u32> = (0..columns as u32).collect();
    edits.resize((old.len() + 1) * columns, 0);
    for i in 1..=old.len() {
        edits[i * columns] = i as u32;
        for j in 1..columns {
            let replace = edits[(i - 1) * columns + j - 1] + u32::from(old[i - 1] != new[j - 1]);
            let insert  = edits[i * columns + j - 1] + 1;
            let remove  = edits[(i - 1) * columns + j] + 1;
            edits[i * columns + j] = replace.min(insert).min(remove);
        }
    }

    let mut kept = vec![false; old.len()];
    let mut i = old.len();
    let mut j = new.len();
    while i > 0 && j > 0 {
        let replace = edits[(i - 1) * columns + j - 1];
        let insert  = edits[i * columns + j - 1];
        let remove  = edits[(i - 1) * columns + j];
        if replace <= insert && replace <= remove {
            kept[i - 1] = replace == edits[i * columns + j];
            i -= 1;
            j -= 1;
        } else if insert <= remove {
            j -= 1;
        } else {
            i -= 1;
        }
    }
    kept
}

/// Splits `path` at `separators`, and groups the pieces into runs.
///
/// `neighbors` are the paths before and after `path`. A run which isn't in all of them, but has
/// fewer than `shortest_unique` pieces, counts as common.
fn find_runs(path: &[char], neighbors: &[Vec<char>], separators: &str, shortest_unique: usize) -> Vec<Run> {
    let pieces = split(path, separators);
    let texts: Vec<_> = pieces.iter().map(|(text, _)| *text).collect();
    let mut is_common = vec![true; pieces.len()];
    for neighbor in neighbors {
        let neighbor: Vec<_> = split(neighbor, separators).into_iter().map(|(text, _)| text).collect();
        for (common, kept) in is_common.iter_mut().zip(find_kept(&texts, &neighbor)) {
            *common &= kept;
        }
    }
    if shortest_unique > 1 {
        for run in is_common.chunk_by_mut(|a, b| a == b) {
            if run.len() < shortest_unique {
                run.fill(true);
            }
        }
    }

    let mut runs = Vec::new();
    let mut separator = None;
    let mut rest = &pieces[..];
    for run in is_common.chunk_by(|a, b| a == b) {
        let (these, later) = rest.split_at(run.len());
        rest = later;
        let mut text = Vec::new();
        for (index, (piece, after)) in these.iter().enumerate() {
            text.extend_from_slice(piece);
            if index + 1 < these.len() {
                text.extend(after);
            }
        }
        let full_width = text_width(&text);
        runs.push(Run { text, separator, is_common: run[0], full_width, width: full_width.min(SHORTEST) });
        separator = these.last().and_then(|(_, after)| *after);
    }
    runs
}

/// Shortens runs of a path until they fit into `width` columns.
///
/// Returns None if they can't fit, or if a run that isn't common would have to be shortened, and
/// `shorten_unique` is false.
fn fit(mut runs: Vec<Run>, width: usize, shorten_unique: bool) -> Option<Vec<Segment>> {
    let separators = runs.iter().filter(|run| run.separator.is_some()).count();
    let smallest: usize = runs.iter().map(|run| run.width).sum();
    let mut spare = width.checked_sub(separators + smallest)?;
    let for_unique: usize = runs.iter().filter(|run| !run.is_common).map(|run| run.full_width - run.width).sum();
    if for_unique > spare && !shorten_unique {
        return None;
    }

    for run in runs.iter_mut().filter(|run| !run.is_common) {
        let more = spare.min(run.full_width - run.width);
        run.width += more;
        spare -= more;
    }
    // Share what is left between the common runs
    while spare > 0 {
        let growing = runs.iter().filter(|run| run.is_common && run.width < run.full_width).count();
        if growing == 0 {
            break;
        }
        let share = spare.div_ceil(growing);
        for run in runs.iter_mut().filter(|run| run.is_common) {
            let more = share.min(run.full_width - run.width).min(spare);
            run.width += more;
            spare -= more;
        }
    }

    let mut segments = Vec::new();
    for run in runs {
        if let Some(separator) = run.separator {
            segments.push(Segment { text: separator.to_string(), is_unique: false });
        }
        segments.push(Segment { text: truncate_middle(&run.text, run.width), is_unique: !run.is_common });
    }
    Some(segments)
}

/// Shortens `path` to at most `width` columns, if it needs more.
///
/// `above` and `below` are the paths before and after it in the list, or None at the ends.
pub fn abbreviate(path: &str, above: Option<&str>, below: Option<&str>, width: usize) -> Vec<Segment> {
    let path: Vec<char> = path.chars().collect();
    let neighbors: Vec<Vec<char>> =
        [above, below].into_iter().flatten().filter(|text| !text.is_empty()).map(|text| text.chars().collect()).collect();
    if !neighbors.is_empty() {
        let try_with = |separators, shortest_unique, shorten_unique| {
            fit(find_runs(&path, &neighbors, separators, shortest_unique), width, shorten_unique)
        };
        if text_width(&path) <= width {
            if let Some(segments) = try_with("/", 1, false) {
                return segments;
            }
        } else {
            for shorten_unique in [false, true] {
                for separators in ["/", "/ ", "/ -", "/ -_"] {
                    if let Some(segments) = try_with(separators, 1, shorten_unique) {
                        return segments;
                    }
                }
            }
            // Prefer few, long unique runs to many short ones
            let thresholds = [20, 10, 5, 3, 2, 1].into_iter().filter(|&length| length < width);
            for shorten_unique in [false, true] {
                for shortest_unique in [width].into_iter().chain(thresholds.clone()) {
                    if let Some(segments) = try_with("", shortest_unique, shorten_unique) {
                        return segments;
                    }
                }
            }
        }
    }
    vec![Segment { text: truncate_middle(&path, width), is_unique: false }]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shortens `path`, checks that the result fits, and returns it as one string.
    fn shorten(path: &str, above: &str, below: &str, width: usize) -> String {
        let segments = abbreviate(path, Some(above), Some(below), width);
        let text: String = segments.into_iter().map(|segment| segment.text).collect();
        assert!(text_width(&text.chars().collect::<Vec<_>>()) <= width, "{text}");
        text
    }

    #[test]
    fn a_path_without_neighbors_is_shortened_in_the_middle() {
        assert_eq!(shorten("/short/path", "", "", 50), "/short/path");
        assert_eq!(shorten("/very/long/path/that/needs/truncation", "", "", 20), "/very/lon…truncation");
        assert_eq!(shorten("/test", "", "", 3), "/…t");
        assert_eq!(shorten("/test", "", "", 2), "/t");
        assert_eq!(shorten("/test", "", "", 0), "");
        assert_eq!(shorten("", "", "", 0), "");
    }

    #[test]
    fn what_differs_from_the_neighbors_stays_readable() {
        let shortened = shorten(
            "/home/user/project/src/main.rs",
            "/home/user/project/src/lib.rs",
            "/home/user/project/src/utils.rs",
            20,
        );
        assert!(shortened.ends_with("/main.rs"), "{shortened}");
        let shortened = shorten(
            "/path/file-with-dashes_and_underscores here.txt",
            "/path/file-with-dashes_and_underscores there.txt",
            "",
            35,
        );
        assert!(shortened.contains("here"), "{shortened}");
        shorten("/путь/к/файлу.txt", "/путь/к/другому.txt", "", 15);
        shorten("/a/b/c/unique_file.txt", "/a/b/c/other_file.txt", "", 15);
        shorten("/a/b/c/first_file.txt", "", "/a/b/c/second_file.txt", 15);
        shorten(
            "/very/long/path/with/many/segments/that/definitely/needs/abbreviation",
            "/very/long/path/with/many/segments/that/definitely/needs/other",
            "/very/long/path/with/many/segments/that/definitely/needs/another",
            40,
        );
    }

    #[test]
    fn characters_can_need_several_columns_or_none() {
        assert_eq!(shorten("/日本語", "", "", 7), "/日本語");
        assert_eq!(shorten("/日本語", "", "", 6), "/…語");
        assert_eq!(shorten("/日本語", "", "", 5), "/…語");
        assert_eq!(shorten("/日本語", "", "", 2), "/");
        // Each accent stays with its character
        assert_eq!(shorten("ae\u{301}bce\u{301}d", "", "", 6), "ae\u{301}bce\u{301}d");
        assert_eq!(shorten("ae\u{301}bce\u{301}d", "", "", 5), "ae\u{301}…e\u{301}d");
        assert_eq!(shorten("ae\u{301}bce\u{301}d", "", "", 4), "a…e\u{301}d");
        assert_eq!(shorten("ae\u{301}bce\u{301}d", "", "", 3), "a…d");
        assert_eq!(shorten("/日本/語語語語/x", "/日本/語語語語/y", "", 11), "/日…語語/x");
    }

    #[test]
    fn what_differs_from_the_neighbors_is_marked() {
        let segments = abbreviate("/a/b/unique/d", Some("/a/b/common/d"), Some("/a/b/common/d"), 50);
        let texts: Vec<_> = segments.iter().map(|segment| (segment.text.as_str(), segment.is_unique)).collect();
        assert_eq!(texts, [("/a/b", false), ("/", false), ("unique", true), ("/", false), ("d", false)]);
    }
}
