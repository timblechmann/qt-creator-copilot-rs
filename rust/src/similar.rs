//! Finds the parts of other documents most similar to the code at the cursor.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

const WINDOW: usize = 60;
const MAX_LINES: usize = 3000;
pub const MAX_DOCUMENTS: usize = 20;
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

const STOP_WORDS: &[&str] = &[
    "auto", "bool", "break", "case", "class", "const", "continue", "def", "do", "else", "false",
    "final", "fn", "for", "from", "function", "if", "import", "in", "include", "int", "is", "let",
    "new", "not", "null", "nullptr", "override", "pragma", "private", "public", "return", "self",
    "static", "struct", "the", "this", "to", "true", "use", "var", "void", "while",
];

fn tokens(line: &str) -> impl Iterator<Item = u64> + '_ {
    line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| word.len() > 1 && !STOP_WORDS.contains(word))
        .map(|word| {
            let mut hasher = DefaultHasher::new();
            word.hash(&mut hasher);
            hasher.finish()
        })
}

/// Languages whose files are worth comparing with each other.
pub fn language_family(language: &str) -> &str {
    match language {
        "c" | "cpp" | "objective-c" | "objective-cpp" | "cuda-cpp" => "c",
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" | "qml" => "js",
        other => other,
    }
}

type Lines = Arc<Vec<Vec<u64>>>;

/// Tokenized lines of documents, kept as long as their version is current.
#[derive(Default)]
pub struct TokenCache {
    entries: HashMap<String, (i64, Lines)>,
}

impl TokenCache {
    pub fn remove(&mut self, uri: &str) {
        self.entries.remove(uri);
    }

    fn lines(&mut self, candidate: &Candidate) -> Lines {
        match self.entries.get(&candidate.uri) {
            Some((version, lines)) if *version == candidate.version => lines.clone(),
            _ => {
                let lines: Lines = Arc::new(
                    candidate
                        .text
                        .lines()
                        .take(MAX_LINES)
                        .map(|l| tokens(l).collect())
                        .collect(),
                );
                self.entries
                    .insert(candidate.uri.clone(), (candidate.version, lines.clone()));
                lines
            }
        }
    }
}

pub struct Candidate {
    pub uri: String,
    pub version: i64,
    pub text: Arc<str>,
}

#[derive(Debug, PartialEq)]
pub struct Snippet {
    pub uri: String,
    pub text: String,
    pub score: f64,
}

/// The window of lines with the highest Jaccard similarity to `reference`.
fn best_window(reference: &HashSet<u64>, lines: &[Vec<u64>]) -> Option<(usize, usize, f64)> {
    let mut counts: HashMap<u64, usize> = HashMap::new();
    let mut shared = 0;
    let mut best: Option<(usize, usize, f64)> = None;
    for end in 0..lines.len() {
        for token in &lines[end] {
            let count = counts.entry(*token).or_default();
            if *count == 0 && reference.contains(token) {
                shared += 1;
            }
            *count += 1;
        }
        if end >= WINDOW {
            for token in &lines[end - WINDOW] {
                if let Some(count) = counts.get_mut(token) {
                    *count -= 1;
                    if *count == 0 {
                        counts.remove(token);
                        if reference.contains(token) {
                            shared -= 1;
                        }
                    }
                }
            }
        }
        if end + 1 < WINDOW.min(lines.len()) || shared == 0 {
            continue;
        }
        let score = shared as f64 / (reference.len() + counts.len() - shared) as f64;
        if best.is_none_or(|(_, _, s)| score > s) {
            best = Some(((end + 1).saturating_sub(WINDOW), end + 1, score));
        }
    }
    best
}

/// At most one snippet per candidate, the most similar first.
pub fn similar_snippets(
    cache: &mut TokenCache,
    prefix: &str,
    candidates: &[Candidate],
    count: usize,
) -> Vec<Snippet> {
    let reference: HashSet<u64> = prefix.lines().rev().take(WINDOW).flat_map(tokens).collect();
    if reference.is_empty() {
        return Vec::new();
    }
    let mut snippets: Vec<Snippet> = candidates
        .iter()
        .filter_map(|candidate| {
            let lines = cache.lines(candidate);
            let (start, end, score) = best_window(&reference, &lines)?;
            let text: Vec<&str> = candidate
                .text
                .lines()
                .skip(start)
                .take(end - start)
                .collect();
            Some(Snippet {
                uri: candidate.uri.clone(),
                text: text.join("\n"),
                score,
            })
        })
        .collect();
    snippets.sort_by(|a, b| b.score.total_cmp(&a.score));
    snippets.truncate(count);
    snippets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(uri: &str, version: i64, text: &str) -> Candidate {
        Candidate {
            uri: uri.into(),
            version,
            text: text.into(),
        }
    }

    #[test]
    fn ranks_by_similarity() {
        let mut cache = TokenCache::default();
        let filler = "unrelated filler words\n".repeat(200);
        let candidates = [
            candidate("far", 1, "completely different\n"),
            candidate("some", 1, "renderWidget(painter)\nother stuff here"),
            candidate(
                "close",
                1,
                &format!("{filler}renderWidget(painter, rect, palette)\n"),
            ),
        ];
        let found = similar_snippets(&mut cache, "renderWidget(painter, rect, ", &candidates, 4);
        let uris: Vec<&str> = found.iter().map(|s| s.uri.as_str()).collect();
        assert_eq!(uris, ["close", "some"]);
        assert!(found[0].text.ends_with("palette)"));
        assert_eq!(found[0].text.lines().count(), WINDOW);
    }

    #[test]
    fn cache_follows_versions() {
        let mut cache = TokenCache::default();
        let found = similar_snippets(&mut cache, "alpha", &[candidate("u", 1, "alpha")], 1);
        assert_eq!(found.len(), 1);
        let found = similar_snippets(&mut cache, "alpha", &[candidate("u", 2, "beta")], 1);
        assert!(found.is_empty());
    }
}
