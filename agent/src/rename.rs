//! Tells from the latest edits whether an identifier has been renamed, and
//! where its old name is still used.

use crate::edits::{self, Edit};
use std::ops::Range;

/// Longer words are data rather than names.
const MAX_NAME_BYTES: usize = 80;
/// How far from the cursor uses are looked for.
const MAX_DISTANCE: usize = 2000;

/// A line, away from the cursor, which still has the name `old`.
#[derive(Debug, PartialEq, Eq)]
pub struct Use {
    pub old: String,
    pub new: String,
    pub line: usize,
    /// Byte offset of the end of the name in the line.
    pub column: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The words and the single characters between them, with their offsets.
fn tokens(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut rest = line.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, first) = rest.next()?;
        let mut end = start + first.len_utf8();
        if is_word(first) {
            while let Some((i, c)) = rest.next_if(|&(_, c)| is_word(c)) {
                end = i + c.len_utf8();
            }
        }
        Some((start, &line[start..end]))
    })
}

fn is_comment(line: &str) -> bool {
    ["//", "/*", "* ", "# "]
        .iter()
        .any(|start| line.starts_with(start))
}

/// Whether what follows `before` in a line is part of a comment or a string.
fn is_prose(before: &str) -> bool {
    let mut quoted = false;
    let mut previous = ' ';
    for c in before.chars() {
        if c == '"' && previous != '\\' {
            quoted = !quoted;
        } else if !quoted && previous == '/' && (c == '/' || c == '*') {
            return true;
        }
        previous = if previous == '\\' && c == '\\' {
            ' '
        } else {
            c
        };
    }
    quoted
}

fn is_name(token: &str) -> bool {
    token.len() <= MAX_NAME_BYTES
        && token
            .chars()
            .next()
            .is_some_and(|c| is_word(c) && !c.is_numeric())
}

/// The old and the new name, if all that distinguishes the lines `after` from
/// those `before` is that one identifier has been replaced by another one.
fn renaming<'a>(before: &'a [String], after: &'a [String]) -> Option<(&'a str, &'a str)> {
    if before.len() != after.len() {
        return None;
    }
    let mut names = None;
    for (old, new) in before.iter().zip(after) {
        let (old, new) = (old.trim(), new.trim());
        if old == new || (is_comment(old) && is_comment(new)) {
            continue;
        }
        let (mut a, mut b) = (tokens(old), tokens(new));
        loop {
            match (a.next(), b.next()) {
                (None, None) => break,
                (Some((_, x)), Some((_, y))) if x == y => {}
                (Some((_, x)), Some((at, y))) => {
                    if !is_name(x)
                        || !is_name(y)
                        || is_prose(&new[..at])
                        || names.is_some_and(|names| names != (x, y))
                    {
                        return None;
                    }
                    names = Some((x, y));
                }
                _ => return None,
            }
        }
    }
    names
}

/// Byte offset of the end of the first occurrence of the word `name`.
fn word_end(line: &str, name: &str) -> Option<usize> {
    line.match_indices(name).find_map(|(start, _)| {
        let end = start + name.len();
        (!line[..start].chars().next_back().is_some_and(is_word)
            && !line[end..].chars().next().is_some_and(is_word))
        .then_some(end)
    })
}

/// The use nearest to the cursor of a name which the latest of `edits`, those
/// of this document, newest first, have replaced. None if there is no such name
/// or one of its uses is among the lines `window`.
pub fn next_use<'a>(
    edits: impl Iterator<Item = &'a Edit>,
    lines: &[&str],
    cursor_line: usize,
    window: Range<usize>,
) -> Option<Use> {
    // A name typed with pauses is known in full from all of the edits.
    for (before, after) in edits::rewrites(edits).into_iter().rev() {
        let Some((old, new)) = renaming(before, after) else {
            continue;
        };
        if lines[window.clone()]
            .iter()
            .any(|l| word_end(l, old).is_some())
        {
            return None;
        }
        let found = (1..=MAX_DISTANCE)
            .flat_map(|d| [cursor_line.checked_sub(d), cursor_line.checked_add(d)])
            .flatten()
            .filter(|line| !window.contains(line))
            .find_map(|line| Some((line, word_end(lines.get(line)?, old)?)));
        if let Some((line, column)) = found {
            return Some(Use {
                old: old.to_string(),
                new: new.to_string(),
                line,
                column,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edits::EditHistory;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn strings(lines: &str) -> Vec<String> {
        lines.split('\n').map(str::to_string).collect()
    }

    fn check(before: &str, after: &str) -> Option<(String, String)> {
        let (before, after) = (strings(before), strings(after));
        renaming(&before, &after).map(|(a, b)| (a.to_string(), b.to_string()))
    }

    fn names(old: &str, new: &str) -> Option<(String, String)> {
        Some((old.to_string(), new.to_string()))
    }

    #[test]
    fn detects_renames() {
        for (before, after, old, new) in [
            (
                "int valueCounter;",
                "int valueCounter2;",
                "valueCounter",
                "valueCounter2",
            ),
            (
                "int valueCounter2;",
                "int valueCounter;",
                "valueCounter2",
                "valueCounter",
            ),
            ("x = x + 1;", "y = y + 1;", "x", "y"),
            (
                "a(foo);\nkeep;\nb(foo);",
                "a(bar);\nkeep;\nb(bar);",
                "foo",
                "bar",
            ),
            ("  int a_1; // a", "int b_1; // a", "a_1", "b_1"),
            (
                "gr\u{f6}\u{df}e = 1",
                "l\u{e4}nge = 1",
                "gr\u{f6}\u{df}e",
                "l\u{e4}nge",
            ),
            ("s = \"x\" + foo", "s = \"x\" + bar", "foo", "bar"),
            (
                "/// foo\nint foo;",
                "/// The count.\nint bar;",
                "foo",
                "bar",
            ),
        ] {
            assert_eq!(
                check(before, after),
                names(old, new),
                "{before:?} {after:?}"
            );
        }
    }

    #[test]
    fn rejects_other_changes() {
        for (before, after) in [
            ("int a;", "int a;"),
            // Typing something new.
            ("int ;", "int count;"),
            ("f(a)", "f(a, b)"),
            ("return", "return value"),
            // Different replacements.
            ("a = b;", "c = d;"),
            ("f(a);\nf(a);", "f(b);\nf(c);"),
            // Lines added.
            ("f(a);", "f(b);\ng();"),
            ("a + b", "a - b"),
            // Numbers.
            ("x = 1;", "x = 2;"),
            ("x = 0x1f;", "x = 0x2f;"),
            ("x = one;", "x = 1;"),
            // Comments and strings.
            ("// the old way", "// the new way"),
            (" * old", " * new"),
            ("# old", "# new"),
            ("f(); // old", "f(); // new"),
            ("f(); /* old", "f(); /* new"),
            ("s = \"old\";", "s = \"new\";"),
            ("s = \"\\\"old\";", "s = \"\\\"new\";"),
        ] {
            assert_eq!(check(before, after), None, "{before:?} {after:?}");
        }
        let long = "a".repeat(MAX_NAME_BYTES + 1);
        assert_eq!(check("x", &long), None);
    }

    #[test]
    fn whole_words() {
        assert_eq!(word_end("return valueCounter++;", "valueCounter"), Some(19));
        assert_eq!(word_end("valueCounter2 = 0;", "valueCounter"), None);
        assert_eq!(word_end("m_valueCounter", "valueCounter"), None);
        assert_eq!(word_end("a2 + a", "a"), Some(6));
    }

    /// The names found after the versions of one line, `pause` apart.
    fn typed(versions: &[&str], pause: Duration) -> Option<(String, String)> {
        let mut history = EditHistory::default();
        let text = |line: &str| format!("first\n{line}\n\n\n\n\n\n\n\n\nuse(valueCounter);");
        let mut at = Instant::now();
        for pair in versions.windows(2) {
            history.record("u", &Arc::from(text(pair[0])), &text(pair[1]), at);
            at += pause;
        }
        let last = text(versions[versions.len() - 1]);
        let lines: Vec<&str> = last.split('\n').collect();
        next_use(history.newest(), &lines, 1, 0..7).map(|u| (u.old, u.new))
    }

    #[test]
    fn full_names_from_single_keystrokes() {
        let appended = [
            "int valueCounter;",
            "int valueCounterN;",
            "int valueCounterNe;",
            "int valueCounterNew;",
        ];
        let retyped = [
            "int valueCounter;",
            "int ;",
            "int c;",
            "int co;",
            "int cou;",
        ];
        for pause in [1, 30].map(Duration::from_secs) {
            assert_eq!(
                typed(&appended, pause),
                names("valueCounter", "valueCounterNew")
            );
            assert_eq!(typed(&retyped, pause), names("valueCounter", "cou"));
        }
        // After a long time only the latest edit is still of interest, and
        // nothing uses the name it replaced.
        let long = Duration::from_secs(90);
        assert_eq!(typed(&appended, long), None);
        assert_eq!(typed(&retyped, long), None);
    }

    #[test]
    fn nearest_use() {
        let mut lines = vec![""; 60];
        lines[2] = "f(a);";
        lines[40] = "f(a);";
        let mut history = EditHistory::default();
        history.record("u", &Arc::from("int a;"), "int b;", Instant::now());
        let find = |cursor: usize, window: Range<usize>| {
            next_use(history.newest(), &lines, cursor, window).map(|u| u.line)
        };
        assert_eq!(find(10, 8..16), Some(2));
        assert_eq!(find(30, 28..36), Some(40));
        assert_eq!(find(4, 2..10), None);
    }

    #[test]
    fn search_is_bounded() {
        let mut lines = vec![""; MAX_DISTANCE + 10];
        lines[MAX_DISTANCE + 5] = "a";
        let mut history = EditHistory::default();
        history.record("u", &Arc::from("a"), "b", Instant::now());
        assert_eq!(next_use(history.newest(), &lines, 0, 0..6), None);
        assert!(next_use(history.newest(), &lines, 5, 3..11).is_some());
    }
}
