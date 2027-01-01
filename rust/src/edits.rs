//! Recent edits, derived from successive versions of the open documents.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

const HISTORY: usize = 20;
const MAX_EDITS: usize = 8;
const MAX_LINES: usize = 10;
const MAX_BYTES: usize = 2000;
const CONTEXT_LINES: usize = 3;
const MERGE_WINDOW: Duration = Duration::from_secs(10);
/// Edits this close to the cursor are visible in the prompt already.
const CURSOR_DISTANCE: usize = 100;
/// Edits of the same lines this far apart still belong to one change.
const PAUSE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Edit {
    pub uri: String,
    /// 0-based, the same in the old and the new text.
    start: usize,
    removed: Vec<String>,
    added: Vec<String>,
    before: Vec<String>,
    after: Vec<String>,
    at: Instant,
    /// The text before this edit, kept while it can still grow.
    base: Option<Arc<str>>,
}

fn diff(uri: &str, old: &Arc<str>, new: &str, at: Instant) -> Option<Edit> {
    let a: Vec<&str> = old.split('\n').collect();
    let b: Vec<&str> = new.split('\n').collect();
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let limit = a.len().min(b.len()) - start;
    let tail = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(limit)
        .take_while(|(x, y)| x == y)
        .count();
    let (removed, added) = (&a[start..a.len() - tail], &b[start..b.len() - tail]);
    if removed.is_empty() && added.is_empty() {
        return None;
    }
    // Large replacements are not worth keeping the text of.
    let own = |lines: &[&str]| -> Vec<String> {
        lines
            .iter()
            .take(MAX_LINES + 1)
            .map(|l| l.to_string())
            .collect()
    };
    let context_start = start.saturating_sub(CONTEXT_LINES);
    let end = b.len() - tail;
    Some(Edit {
        uri: uri.to_string(),
        start,
        removed: own(removed),
        added: own(added),
        before: own(&b[context_start..start]),
        after: own(&b[end..b.len().min(end + CONTEXT_LINES)]),
        at,
        base: Some(old.clone()),
    })
}

impl Edit {
    /// 0-based first line, and the lines removed and added there. None if the
    /// edit is too large to have been kept completely.
    pub fn lines(&self) -> Option<(usize, &[String], &[String])> {
        (self.removed.len() <= MAX_LINES && self.added.len() <= MAX_LINES).then_some((
            self.start,
            &self.removed,
            &self.added,
        ))
    }

    /// The lines the edit left behind.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start..self.start + self.added.len()
    }

    /// A unified diff hunk without context, with 0-based line numbers.
    pub fn hunk(&self) -> Option<String> {
        let (start, removed, added) = self.lines()?;
        if removed.iter().chain(added).all(|l| l.trim().is_empty()) {
            return None;
        }
        let mut out = format!("@@ -{start},{} +{start},{} @@", removed.len(), added.len());
        for (sign, lines) in [('-', removed), ('+', added)] {
            for line in lines {
                out.push('\n');
                out.push(sign);
                out.push_str(line.trim_end_matches('\r'));
            }
        }
        (out.len() <= MAX_BYTES).then_some(out)
    }

    fn touches(&self, other: &Edit) -> bool {
        other.start <= self.start + self.added.len() + 1
            && other.start + other.removed.len() + 1 >= self.start
    }

    fn summary(&self) -> Option<String> {
        if self.removed.len() > MAX_LINES || self.added.len() > MAX_LINES {
            return None;
        }
        let squeeze = |lines: &[String]| -> String {
            lines.iter().flat_map(|l| l.split_whitespace()).collect()
        };
        if squeeze(&self.removed) == squeeze(&self.added) {
            return None;
        }
        let context = self.before.len() + self.after.len();
        let first = self.start - self.before.len() + 1;
        let mut out = format!(
            "@@ -{first},{} +{first},{} @@\n",
            context + self.removed.len(),
            context + self.added.len()
        );
        let lines = self
            .before
            .iter()
            .map(|l| (' ', l))
            .chain(self.added.iter().map(|l| ('+', l)))
            .chain(self.removed.iter().map(|l| ('-', l)))
            .chain(self.after.iter().map(|l| (' ', l)));
        for (sign, line) in lines {
            out.push(sign);
            out.push_str(line);
            out.push('\n');
        }
        (out.len() <= MAX_BYTES).then_some(out)
    }
}

/// The lines before and after the latest changes to them: by the newest of
/// `edits`, those of one document, newest first, then by that together with the
/// one before it, and so on.
pub fn rewrites<'a>(edits: impl Iterator<Item = &'a Edit>) -> Vec<(&'a [String], &'a [String])> {
    let mut result: Vec<(&[String], &[String])> = Vec::new();
    let mut newer: Option<&Edit> = None;
    for edit in edits {
        let Some((start, removed, added)) = edit.lines() else {
            break;
        };
        if newer.is_some_and(|newer| {
            start != newer.start
                || added != newer.removed
                || newer.at.duration_since(edit.at) > PAUSE
        }) {
            break;
        }
        let latest = result.first().map_or(added, |first| first.1);
        result.push((removed, latest));
        newer = Some(edit);
    }
    result
}

#[derive(Debug, Default)]
pub struct EditHistory {
    /// Oldest first.
    edits: VecDeque<Edit>,
}

impl EditHistory {
    pub fn record(&mut self, uri: &str, old: &Arc<str>, new: &str, now: Instant) {
        let Some(mut edit) = diff(uri, old, new, now) else {
            return;
        };
        if let Some(last) = self.edits.back_mut() {
            let base = last.base.take();
            if last.uri == uri && now.duration_since(last.at) <= MERGE_WINDOW && last.touches(&edit)
            {
                if let Some(base) = base {
                    self.edits.pop_back();
                    match diff(uri, &base, new, now) {
                        Some(merged) => edit = merged,
                        None => return,
                    }
                }
            }
        }
        if self.edits.len() >= HISTORY {
            self.edits.pop_front();
        }
        self.edits.push_back(edit);
    }

    pub fn remove(&mut self, uri: &str) {
        self.edits.retain(|e| e.uri != uri);
    }

    pub fn newest(&self) -> impl Iterator<Item = &Edit> {
        self.edits.iter().rev()
    }

    /// (uri, summary) of the latest edits worth showing, newest first.
    pub fn summaries(&self, current_uri: &str, cursor_line: usize) -> Vec<(String, String)> {
        self.edits
            .iter()
            .rev()
            .filter(|e| e.uri != current_uri || e.start.abs_diff(cursor_line) > CURSOR_DISTANCE)
            .filter_map(|e| Some((e.uri.clone(), e.summary()?)))
            .take(MAX_EDITS)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(history: &mut EditHistory, old: &str, new: &str, at: Instant) {
        history.record("u", &Arc::from(old), new, at);
    }

    #[test]
    fn merges_adjacent_rapid_edits() {
        let mut history = EditHistory::default();
        let t = Instant::now();
        record(&mut history, "a\nb\nc", "a\nbx\nc", t);
        record(&mut history, "a\nbx\nc", "a\nbxy\nc", t);
        let summaries = history.summaries("other", 0);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].1, "@@ -1,3 +1,3 @@\n a\n+bxy\n-b\n c\n");
        // Much later it is a separate edit.
        record(
            &mut history,
            "a\nbxy\nc",
            "a\nbxyz\nc",
            t + MERGE_WINDOW * 2,
        );
        assert_eq!(history.summaries("other", 0).len(), 2);
    }

    #[test]
    fn skips_noise_and_nearby_edits() {
        let mut history = EditHistory::default();
        let t = Instant::now();
        record(&mut history, "a", "a ", t);
        assert!(history.summaries("other", 0).is_empty());
        record(&mut history, "a ", "b", t + MERGE_WINDOW * 2);
        assert_eq!(history.summaries("u", 500).len(), 1);
        assert!(history.summaries("u", 0).is_empty());
        history.remove("u");
        assert!(history.summaries("other", 0).is_empty());
    }

    #[test]
    fn undone_edit_disappears() {
        let mut history = EditHistory::default();
        let t = Instant::now();
        record(&mut history, "a\nb", "a\nbc", t);
        record(&mut history, "a\nbc", "a\nb", t);
        assert!(history.summaries("other", 0).is_empty());
    }

    #[test]
    fn bounded() {
        let mut history = EditHistory::default();
        let t = Instant::now();
        for i in 0..HISTORY * 2 {
            let at = t + MERGE_WINDOW * 2 * i as u32;
            record(&mut history, &format!("{i}"), &format!("{}", i + 1), at);
        }
        assert_eq!(history.edits.len(), HISTORY);
        assert_eq!(history.summaries("other", 0).len(), MAX_EDITS);
    }
}
