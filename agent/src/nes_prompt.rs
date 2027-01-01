//! The prompt of the `xtab275` strategy.

use std::ops::Range;

pub const STRATEGY: &str = "xtab275";

pub const SYSTEM_PROMPT: &str = "Predict the next code edit based on user context, following \
Microsoft content policies and avoiding copyright violations. If a request may breach \
guidelines, reply: \"Sorry, I can't assist with that.\"";

/// The system message asking for the line of the next edit.
pub const JUMP_SYSTEM_PROMPT: &str = "Your task is to predict the line number where the developer \
is most likely to make their next edit. If you jump in the current file, just output the line \
number. If you want to jump to another file, output the filepath (relative to workspace root), \
colon, then line number. If you don't think anywhere is a good next line jump target, just output \
the current line number of the cursor. Make sure to output no explanation, reasoning, extra \
spaces, etc.";

pub const CURSOR: &str = "<|cursor|>";

const LINES_ABOVE: usize = 2;
const LINES_BELOW: usize = 5;
const AREA_LINES: usize = 15;
const PAGE: usize = 10;
const CURRENT_FILE_TOKENS: usize = 1500;
const JUMP_FILE_TOKENS: usize = 3000;
const RECENT_FILES_TOKENS: usize = 2000;
const HISTORY_TOKENS: usize = 1000;
const HISTORY_ENTRIES: usize = 25;

/// The lines the model is asked to rewrite.
pub fn edit_window(lines: usize, cursor_line: usize) -> Range<usize> {
    cursor_line.saturating_sub(LINES_ABOVE)..lines.min(cursor_line + LINES_BELOW + 1)
}

/// Another file which has been edited lately.
pub struct RecentFile<'a> {
    pub path: &'a str,
    pub lines: Vec<&'a str>,
    /// The lines of its latest edit.
    pub edited: Range<usize>,
}

pub struct Input<'a> {
    pub path: &'a str,
    pub lines: &'a [&'a str],
    pub cursor_line: usize,
    /// Byte offset within the cursor's line.
    pub cursor: usize,
    /// Most recently edited first.
    pub recent: Vec<RecentFile<'a>>,
    /// (path, hunk), newest first.
    pub history: Vec<(&'a str, String)>,
}

fn tokens(text: &str) -> usize {
    text.len() / 4
}

/// The tokens of the lines `range`, numbered as for the jump prompt if asked.
fn cost(lines: &[&str], range: Range<usize>, numbered: bool) -> usize {
    range
        .map(|i| {
            // "{i}| "
            let number = if numbered {
                i.checked_ilog10().unwrap_or(0) as usize + 3
            } else {
                0
            };
            (lines[i].len() + number) / 4 + 1
        })
        .sum()
}

/// Grows the pages holding `range` as far as `budget` reaches. Returns the
/// lines and what is left, or None if not even those pages fit.
fn pages(
    lines: &[&str],
    range: Range<usize>,
    budget: usize,
    leftover_below: bool,
    numbered: bool,
) -> (Range<usize>, Option<usize>) {
    let page = |i: usize| cost(lines, i * PAGE..lines.len().min((i + 1) * PAGE), numbered);
    let mut first = range.start / PAGE;
    let mut last = range.end.saturating_sub(1).max(range.start) / PAGE;
    let needed: usize = (first..=last).map(page).sum();
    let mut left = None;
    if let Some(available) = budget.checked_sub(needed) {
        let half = available / 2;
        let mut above = half;
        while first > 0 && above > 0 {
            let Some(rest) = above.checked_sub(page(first - 1)) else {
                break;
            };
            first -= 1;
            above = rest;
        }
        let mut below = half + if leftover_below { above } else { 0 };
        while (last + 1) * PAGE < lines.len() && below > 0 {
            let Some(rest) = below.checked_sub(page(last + 1)) else {
                break;
            };
            last += 1;
            below = rest;
        }
        left = Some(below);
    }
    (first * PAGE..lines.len().min((last + 1) * PAGE), left)
}

fn recent_snippets(files: &[RecentFile]) -> String {
    let mut budget = RECENT_FILES_TOKENS;
    let mut snippets = Vec::new();
    for file in files {
        let end = file.edited.end.min(file.lines.len());
        let mut start = file.edited.start.min(file.lines.len().saturating_sub(1));
        // A wide edit must not use up everything.
        let end = end.max(start + 1).min(start + 3 * PAGE);
        start = start.min(end);
        let (kept, Some(left)) = pages(&file.lines, start..end, budget, false, false) else {
            break;
        };
        budget = left;
        let truncated = if kept.len() < file.lines.len() {
            " (truncated)"
        } else {
            ""
        };
        snippets.push(format!(
            "<|recently_viewed_code_snippet|>\ncode_snippet_file_path: {}{truncated}\n{}\n\
             <|/recently_viewed_code_snippet|>",
            file.path,
            file.lines[kept].join("\n")
        ));
    }
    snippets.reverse();
    snippets.join("\n\n")
}

fn diff_history(history: &[(&str, String)]) -> String {
    let mut budget = HISTORY_TOKENS;
    let mut entries = Vec::new();
    for (path, hunk) in history.iter().take(HISTORY_ENTRIES) {
        let entry = format!("--- {path}\n+++ {path}\n{hunk}");
        let Some(left) = budget.checked_sub(tokens(&entry)) else {
            break;
        };
        budget = left;
        entries.push(entry);
    }
    entries.reverse();
    let mut out = entries.join("\n\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// What both kinds of requests are told, and the lines of the current file
/// among it. None if the surroundings of the cursor are too large.
fn context(input: &Input, budget: usize, numbered: bool) -> Option<(String, Range<usize>)> {
    let Input {
        path,
        lines,
        cursor_line,
        cursor,
        ..
    } = *input;
    let area =
        cursor_line.saturating_sub(AREA_LINES)..lines.len().min(cursor_line + AREA_LINES + 1);
    let budget = budget.checked_sub(cost(lines, area.clone(), numbered))?;
    let (kept, _) = pages(lines, area.clone(), budget, true, numbered);

    let window = edit_window(lines.len(), cursor_line);
    let cursor_text = lines[cursor_line];
    let (before, after) = cursor_text.split_at(cursor.min(cursor_text.len()));
    let tagged = format!("{before}{CURSOR}{after}");
    let mut around = vec!["<|area_around_code_to_edit|>"];
    for i in area.clone() {
        if i == window.start {
            around.push("<|code_to_edit|>");
        }
        around.push(if i == cursor_line { &tagged } else { lines[i] });
        if i + 1 == window.end {
            around.push("<|/code_to_edit|>");
        }
    }
    around.push("<|/area_around_code_to_edit|>");

    let current = if numbered {
        let numbered: Vec<String> = kept.clone().map(|i| format!("{i}| {}", lines[i])).collect();
        numbered.join("\n")
    } else {
        lines[kept.clone()].join("\n")
    };
    let context = format!(
        "```\n<|recently_viewed_code_snippets|>\n{}\n<|/recently_viewed_code_snippets|>\n\n\
         <|current_file_content|>\ncurrent_file_path: {path}\n{current}\n\
         <|/current_file_content|>\n\n\
         <|edit_diff_history|>\n{}\n<|/edit_diff_history|>\n\n{}\n```",
        recent_snippets(&input.recent),
        diff_history(&input.history),
        around.join("\n"),
    );
    Some((context, kept))
}

/// The user message, or None if the surroundings of the cursor are too large.
pub fn user_prompt(input: &Input) -> Option<String> {
    let path = input.path;
    let (context, _) = context(input, CURRENT_FILE_TOKENS, false)?;
    let post_script = format!(
        "The developer was working on a section of code within the tags `code_to_edit` in the \
         file located at `{path}`. Using the given `recently_viewed_code_snippets`, \
         `current_file_content`, `edit_diff_history`, `area_around_code_to_edit`, and the cursor \
         position marked as `{CURSOR}`, please continue the developer's work. Update the \
         `code_to_edit` section by predicting and completing the changes they would have made \
         next. Provide the revised code that was between the `<|code_to_edit|>` and \
         `<|/code_to_edit|>` tags, but do not include the tags themselves. Avoid undoing or \
         reverting the developer's last change unless there are obvious typos or errors. Don't \
         include the line numbers or the form #| in your response. Do not skip any lines. Do not \
         be lazy."
    );
    Some(format!("{context}\n\n{post_script}"))
}

/// The user message asking for the next edit's line, and the lines of the
/// current file it shows, whose numbers are 0-based.
pub fn jump_prompt(input: &Input) -> Option<(String, Range<usize>)> {
    context(input, JUMP_FILE_TOKENS, true)
}

/// Files which commonly hold secrets. Their content is never context.
pub fn is_sensitive(uri: &str) -> bool {
    const NAMES: [&str; 12] = [
        ".env",
        "mcp.json",
        ".npmrc",
        ".pypirc",
        ".netrc",
        "_netrc",
        ".git-credentials",
        ".pgpass",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
    ];
    let name = uri.rsplit('/').next().unwrap_or(uri).to_lowercase();
    NAMES.contains(&name.as_str())
        || name.starts_with(".env.")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_and_pages() {
        assert_eq!(edit_window(100, 10), 8..16);
        assert_eq!(edit_window(3, 0), 0..3);
        let lines = vec!["x"; 100];
        assert_eq!(pages(&lines, 40..50, 10, false, false).0, 40..50);
        assert_eq!(pages(&lines, 40..50, 30, false, false).0, 30..60);
        assert_eq!(pages(&lines, 40..50, 9, false, false), (40..50, None));
        // What is not used above goes below.
        assert_eq!(pages(&lines, 0..10, 30, true, false).0, 0..30);
        assert_eq!(pages(&lines, 0..10, 30, false, false).0, 0..20);
    }

    #[test]
    fn numbers_cost_tokens() {
        let lines = vec!["xx"; 200];
        assert_eq!(cost(&lines, 0..4, false), 4);
        // "0| xx" and "100| xx".
        assert_eq!(cost(&lines, 0..1, true), 2);
        assert_eq!(cost(&lines, 100..101, true), 2);
        assert_eq!(cost(&["xxxx"; 101], 100..101, true), 3);
    }

    #[test]
    fn sensitive() {
        for name in [".env", ".ENV.local", "id_rsa", "a.PEM", "x/server.key"] {
            assert!(is_sensitive(&format!("file:///p/{name}")), "{name}");
        }
        for name in ["env", "key.cpp", "a.environment"] {
            assert!(!is_sensitive(&format!("file:///p/{name}")), "{name}");
        }
    }
}
