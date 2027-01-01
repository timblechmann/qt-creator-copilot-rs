//! Turns the rewritten edit window into one edit of whole lines.

use crate::nes_prompt::CURSOR;
use std::fmt;

const MAX_REPLY_LINES: usize = 200;
/// Changes this close together are one edit.
const MERGE_GAP: usize = 1;

/// Replaces the lines `start..end` of the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEdit {
    pub start: usize,
    pub end: usize,
    pub lines: Vec<String>,
}

impl LineEdit {
    /// Each line is terminated, which tells a deletion from an empty line.
    pub fn text(&self) -> String {
        self.lines.iter().flat_map(|l| [l, "\n"]).collect()
    }
}

/// Why a reply gives no edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    Unchanged,
    Malformed,
    Whitespace,
    Reverts,
    Dismissed,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Rejected::Unchanged => "nothing to change",
            Rejected::Malformed => "answer ignored (malformed)",
            Rejected::Whitespace => "answer ignored (only whitespace)",
            Rejected::Reverts => "answer ignored (takes back the last edit)",
            Rejected::Dismissed => "answer ignored (dismissed)",
        })
    }
}

/// The line of the current file the reply asks to jump to. It is a 0-based
/// number of one of the `shown` lines, outside of the `window` already asked
/// about. Other files are not followed. The error says why there is none.
pub fn jump_line(
    reply: &str,
    shown: std::ops::Range<usize>,
    window: std::ops::Range<usize>,
) -> Result<usize, &'static str> {
    const NOT_A_NUMBER: &str = "not a number";
    let mut rest = reply;
    let mut text = String::new();
    // Reasoning is not part of the answer, which an unclosed block swallows.
    while let Some((before, block)) = rest.split_once("<think>") {
        text.push_str(before);
        rest = block.split_once("</think>").ok_or(NOT_A_NUMBER)?.1;
    }
    text.push_str(rest);
    let text = text.trim();
    let canonical = |text: &str| text.parse().ok().filter(|n: &usize| n.to_string() == text);
    let Some(line) = canonical(text) else {
        let file = text.rsplit_once(':').and_then(|(_, n)| canonical(n));
        return Err(file.map_or(NOT_A_NUMBER, |_| "another file"));
    };
    if window.contains(&line) {
        Err("already asked")
    } else if !shown.contains(&line) {
        Err("not shown")
    } else {
        Ok(line)
    }
}

/// The lines of the reply, or None if it is not a rewrite of the window.
fn reply_lines<'a>(window: &[&'a str], reply: &'a str) -> Option<Vec<&'a str>> {
    if reply.trim().is_empty() || reply.trim_start().starts_with("Sorry, I can't assist") {
        return None;
    }
    let in_window = |what: &str| window.iter().any(|l| l.contains(what));
    let foreign = [
        "<|code_to_edit|>",
        "<|/code_to_edit|>",
        "<|area_around_code_to_edit|>",
        "<|/area_around_code_to_edit|>",
    ];
    if foreign
        .iter()
        .any(|tag| reply.contains(tag) && !in_window(tag))
        || (reply.starts_with("```") && !window.first().is_some_and(|l| l.starts_with("```")))
    {
        return None;
    }
    let mut lines: Vec<&str> = reply
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    // Blank lines at the end of the window tend to get lost or added.
    let blank = |l: &&str| l.trim().is_empty();
    while lines.last().is_some_and(blank) {
        lines.pop();
    }
    let trailing = window.iter().rev().take_while(|l| blank(l)).count();
    lines.extend_from_slice(&window[window.len() - trailing..]);
    (lines.len() <= MAX_REPLY_LINES).then_some(lines)
}

/// (old range, new range) of the changed parts, from a longest common
/// subsequence of the lines.
fn hunks(a: &[&str], b: &[&str]) -> Vec<(usize, usize, usize, usize)> {
    let (n, m) = (a.len(), b.len());
    // common[i][j] is the length for a[i..] and b[j..].
    let mut common = vec![0u16; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[at(i, j)] = if a[i] == b[j] {
                common[at(i + 1, j + 1)] + 1
            } else {
                common[at(i + 1, j)].max(common[at(i, j + 1)])
            };
        }
    }
    let mut result = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            (i, j) = (i + 1, j + 1);
            continue;
        }
        let (i0, j0) = (i, j);
        while i < n || j < m {
            if i < n && j < m && a[i] == b[j] {
                break;
            }
            if j == m || (i < n && common[at(i + 1, j)] >= common[at(i, j + 1)]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        result.push((i0, i, j0, j));
    }
    result
}

fn whitespace_only(old: &[&str], new: &[&str]) -> bool {
    fn squeezed<'a>(lines: &'a [&str]) -> impl Iterator<Item = char> + 'a {
        lines
            .iter()
            .flat_map(|l| l.chars())
            .filter(|c| !c.is_whitespace())
    }
    squeezed(old).eq(squeezed(new))
}

/// The first edit the reply makes to the lines `window` of `document` which
/// `wanted` accepts, together with its neighbours.
pub fn parse(
    document: &[&str],
    window: std::ops::Range<usize>,
    reply: &str,
    wanted: impl Fn(&LineEdit) -> Result<(), Rejected>,
) -> Result<LineEdit, Rejected> {
    let old: Vec<&str> = document[window.clone()]
        .iter()
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    let cleaned;
    let reply = if old.iter().any(|l| l.contains(CURSOR)) {
        reply
    } else {
        cleaned = reply.replace(CURSOR, "");
        &cleaned
    };
    let new = reply_lines(&old, reply).ok_or(Rejected::Malformed)?;
    let owned = |lines: &[&str]| lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let after = &document[window.end..];

    let mut result: Option<(LineEdit, usize)> = None;
    let mut whitespace = false;
    let mut unwanted = None;
    for (a0, a1, b0, b1) in hunks(&old, &new) {
        if whitespace_only(&old[a0..a1], &new[b0..b1]) {
            whitespace = true;
            continue;
        }
        // A repetition of what follows the window.
        let repeats = a0 == old.len()
            && after.len() >= b1 - b0
            && new[b0..b1]
                .iter()
                .zip(after)
                .all(|(x, y)| x.trim() == y.trim());
        let edit = LineEdit {
            start: window.start + a0,
            end: window.start + a1,
            lines: owned(&new[b0..b1]),
        };
        if repeats {
            continue;
        }
        if let Err(rejected) = wanted(&edit) {
            unwanted.get_or_insert(rejected);
            continue;
        }
        match &mut result {
            None => result = Some((edit, a1)),
            Some((merged, end)) if a0 - *end <= MERGE_GAP => {
                merged.lines.extend(owned(&old[*end..a0]));
                merged.lines.extend(edit.lines);
                merged.end = edit.end;
                *end = a1;
            }
            Some(_) => break,
        }
    }
    result.map(|(edit, _)| edit).ok_or(match unwanted {
        Some(rejected) => rejected,
        None if whitespace => Rejected::Whitespace,
        None => Rejected::Unchanged,
    })
}

/// Whether `edit` just takes back the user's last edit, which left `added`
/// at `start` in place of `removed`.
pub fn reverts(
    document: &[&str],
    (start, removed, added): (usize, &[String], &[String]),
    edit: &LineEdit,
) -> bool {
    fn trimmed(line: &str) -> &str {
        line.trim_end_matches('\r')
    }
    let end = start + added.len();
    if end > document.len() || edit.end > document.len() {
        return false;
    }
    // Deleting just what has been inserted.
    if removed.is_empty() && edit.lines.is_empty() && edit.start >= start && edit.end <= end {
        return true;
    }
    let before = document[..start]
        .iter()
        .copied()
        .chain(removed.iter().map(String::as_str))
        .chain(document[end..].iter().copied())
        .map(trimmed);
    let proposed = document[..edit.start]
        .iter()
        .copied()
        .chain(edit.lines.iter().map(String::as_str))
        .chain(document[edit.end..].iter().copied())
        .map(trimmed);
    before.eq(proposed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rewrites the whole document.
    fn edit(old: &str, new: &str) -> Option<(usize, usize, String)> {
        let lines: Vec<&str> = old.split('\n').collect();
        parse(&lines, 0..lines.len(), new, |_| Ok(()))
            .ok()
            .map(|e| (e.start, e.end, e.text()))
    }

    fn some(start: usize, end: usize, text: &str) -> Option<(usize, usize, String)> {
        Some((start, end, text.to_string()))
    }

    #[test]
    fn minimal_line_edits() {
        assert_eq!(edit("a\nb\nc\n", "a\nB\nc\n"), some(1, 2, "B\n"));
        assert_eq!(edit("a\nc\n", "a\nb\nc\n"), some(1, 1, "b\n"));
        assert_eq!(edit("a\nb\nc\n", "a\nc\n"), some(1, 2, ""));
        assert_eq!(edit("a\nb", "x\na\nb"), some(0, 0, "x\n"));
        assert_eq!(edit("a\nb", "a\nb\nx"), some(2, 2, "x\n"));
        assert_eq!(edit("a\nb\n", "b\n"), some(0, 1, ""));
        assert_eq!(edit("a\nb", "a"), some(1, 2, ""));
        // With or without a trailing newline on either side.
        assert_eq!(edit("a\nb\n", "a\nB"), some(1, 2, "B\n"));
        assert_eq!(edit("a\nb", "a\nB\n"), some(1, 2, "B\n"));
        assert_eq!(edit("a\r\nb\r\nc", "a\nB\nc"), some(1, 2, "B\n"));
        assert_eq!(edit("a\nb\nc", "a\r\nB\r\nc\r\n"), some(1, 2, "B\n"));
        assert_eq!(edit("a\nb\nc", "a\n\nc"), some(1, 2, "\n"));
    }

    #[test]
    fn neighbouring_changes_are_one_edit() {
        assert_eq!(
            edit("a\nb\nc\nd\ne\nf", "A\nb\nC\nd\ne\nF"),
            some(0, 3, "A\nb\nC\n")
        );
        // A change of whitespace in between is not made.
        assert_eq!(edit("a\nk\n b", "A\nk\nb"), some(0, 1, "A\n"));
    }

    #[test]
    fn rejections() {
        for new in [
            "a\nb\nc",
            "a\n  b\nc",
            "a\n\nb\nc",
            "ab\nc",
            "",
            " \n",
            "```\na\nB\nc\n```",
            "<|code_to_edit|>\na\nB\nc\n<|/code_to_edit|>",
            "Sorry, I can't assist with that.",
        ] {
            assert_eq!(edit("a\nb\nc", new), None, "{new:?}");
        }
        assert_eq!(edit("a\nb\nc", "a\nB<|cursor|>\nc"), some(1, 2, "B\n"));
        // Lines following the window are not inserted again.
        let lines = ["a", "b", "c"];
        assert_eq!(
            parse(&lines, 0..2, "a\nb\nc", |_| Ok(())),
            Err(Rejected::Unchanged)
        );
        assert_eq!(parse(&lines, 0..2, "a\nb\nd", |_| Ok(())).unwrap().start, 2);
    }

    #[test]
    fn jump_lines() {
        let jump = |reply| jump_line(reply, 10..50, 20..28);
        for (reply, line) in [
            ("10", 10),
            (" 49\n", 49),
            ("19", 19),
            ("28", 28),
            ("<think>30 or\n40?</think>\n40", 40),
            ("<think></think><think>11</think> 12", 12),
        ] {
            assert_eq!(jump(reply), Ok(line), "{reply:?}");
        }
        for (reply, why) in [
            ("", "not a number"),
            ("line 30", "not a number"),
            ("30.", "not a number"),
            ("+30", "not a number"),
            ("030", "not a number"),
            ("-1", "not a number"),
            ("30 31", "not a number"),
            ("9", "not shown"),
            ("50", "not shown"),
            ("99999999999999999999999", "not a number"),
            ("20", "already asked"),
            ("27", "already asked"),
            ("other.cpp:30", "another file"),
            ("<think>30", "not a number"),
            ("<think>30</think>", "not a number"),
            ("30<think>", "not a number"),
        ] {
            assert_eq!(jump(reply), Err(why), "{reply:?}");
        }
    }

    #[test]
    fn reasons() {
        let lines = ["a", "b", "c"];
        let parse = |reply, unwanted: Option<Rejected>| {
            parse(&lines, 0..3, reply, |_| unwanted.map_or(Ok(()), Err)).err()
        };
        assert_eq!(parse("a\nb\nc", None), Some(Rejected::Unchanged));
        assert_eq!(parse("a\n b\nc", None), Some(Rejected::Whitespace));
        assert_eq!(parse("", None), Some(Rejected::Malformed));
        assert_eq!(
            parse("a\nB\nc", Some(Rejected::Dismissed)),
            Some(Rejected::Dismissed)
        );
        assert_eq!(parse("a\nB\nc", None), None);
    }

    #[test]
    fn reverting_the_last_edit() {
        let strings = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let document = ["a", "B", "c"];
        let (removed, added) = (strings(&["b"]), strings(&["B"]));
        let change = |start, end, lines: &[&str]| LineEdit {
            start,
            end,
            lines: strings(lines),
        };
        let last = (1, removed.as_slice(), added.as_slice());
        assert!(reverts(&document, last, &change(1, 2, &["b"])));
        assert!(!reverts(&document, last, &change(1, 2, &["x"])));
        assert!(!reverts(&document, last, &change(2, 3, &["b"])));
        let inserted = strings(&["B", "c"]);
        let last = (1, [].as_slice(), inserted.as_slice());
        assert!(reverts(&document, last, &change(2, 3, &[])));
        assert!(!reverts(&document, last, &change(0, 1, &[])));
    }
}
