//! Assembles the context sent along with the prompt.

/// Token budget for prompt, suffix and context together.
const MAX_PROMPT_TOKENS: usize = 7692;
/// Deliberately low, so that the token count is overestimated.
const BYTES_PER_TOKEN: usize = 3;
const MAX_DIAGNOSTICS: usize = 10;
const MAX_MESSAGE_BYTES: usize = 300;

/// Bytes left for context next to the document itself.
pub fn context_budget(prompt: &str, suffix: &str) -> usize {
    (MAX_PROMPT_TOKENS * BYTES_PER_TOKEN).saturating_sub(prompt.len() + suffix.len())
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Diagnostic {
    /// 1-based
    pub line: u32,
    pub severity: String,
    pub message: String,
}

pub fn truncate(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn diagnostics_block(
    language: &str,
    path: &str,
    diagnostics: &[Diagnostic],
    cursor_line: u32,
) -> Option<String> {
    if diagnostics.is_empty() {
        return None;
    }
    let mut sorted: Vec<&Diagnostic> = diagnostics.iter().collect();
    sorted.sort_by_key(|d| d.line.abs_diff(cursor_line + 1));
    let mut out = format!("Consider the following {language} diagnostics from {path}:\n");
    for d in sorted.into_iter().take(MAX_DIAGNOSTICS) {
        let message = d.message.replace('\n', " ");
        out.push_str(&format!(
            "{}:1 - {}: {}\n",
            d.line,
            d.severity,
            truncate(&message, MAX_MESSAGE_BYTES)
        ));
    }
    Some(out)
}

pub fn snippet_block(path: &str, snippet: &str) -> String {
    format!(
        "Compare this snippet from {path}:\n{}\n",
        snippet.trim_end()
    )
}

pub fn recent_edits_block(edits: &[(String, String)]) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    let mut out = String::from(
        "These are recently edited files. Do not suggest code that has been deleted.\n",
    );
    for (path, summary) in edits.iter().rev() {
        out.push_str(&format!("File: {path}\n{summary}"));
    }
    out.push_str("End of recent edits\n");
    Some(out)
}

/// A piece of context. Lower priority values are kept first when space is
/// short; the order of the list is the order they are sent in.
pub struct Item {
    pub priority: u8,
    pub text: String,
}

pub fn fit(items: Vec<Item>, budget: usize) -> Vec<String> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| items[i].priority);
    let mut keep = vec![false; items.len()];
    let mut left = budget;
    for i in order {
        if items[i].text.len() <= left {
            left -= items[i].text.len();
            keep[i] = true;
        }
    }
    items
        .into_iter()
        .zip(keep)
        .filter_map(|(item, keep)| keep.then_some(item.text))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget() {
        assert_eq!(context_budget("", ""), 23076);
        assert_eq!(context_budget(&"a".repeat(30000), "b"), 0);
        let item = |priority, text: &str| Item {
            priority,
            text: text.into(),
        };
        let items = || {
            vec![
                item(0, "path"),
                item(3, "snippet-one"),
                item(1, "diag"),
                item(3, "two"),
            ]
        };
        assert_eq!(fit(items(), 100).len(), 4);
        assert_eq!(fit(items(), 11), ["path", "diag", "two"]);
        assert!(fit(items(), 0).is_empty());
    }

    #[test]
    fn diagnostics_nearest_first() {
        let d = |line, message: &str| Diagnostic {
            line,
            severity: "error".into(),
            message: message.into(),
        };
        let block =
            diagnostics_block("cpp", "a.cpp", &[d(1, "far"), d(10, "near\nby")], 9).unwrap();
        assert_eq!(
            block,
            "Consider the following cpp diagnostics from a.cpp:\n\
             10:1 - error: near by\n1:1 - error: far\n"
        );
    }
}
