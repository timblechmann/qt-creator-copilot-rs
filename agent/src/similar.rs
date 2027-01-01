//! Finds the parts of other documents most similar to the code at the cursor.

use crate::context;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex};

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

/// Hashes of the words of a line. 32 bits are enough to tell them apart, and
/// they are what takes up most of the token cache.
fn tokens(line: &str) -> impl Iterator<Item = u32> + '_ {
    line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| word.len() > 1 && !STOP_WORDS.contains(word))
        .map(|word| (FxBuildHasher.hash_one(word) >> 32) as u32)
}

/// Languages whose files are worth comparing with each other.
pub fn language_family(language: &str) -> &str {
    match language {
        "c" | "cpp" | "objective-c" | "objective-cpp" | "cuda-cpp" => "c",
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" | "qml" => "js",
        other => other,
    }
}

/// The tokens of the lines of a text, in one allocation for all lines.
#[derive(Default)]
struct Lines {
    tokens: Vec<u32>,
    /// Where the tokens of each line end.
    ends: Vec<u32>,
}

impl Lines {
    fn new<'a>(lines: impl Iterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for line in lines {
            out.tokens.extend(tokens(line));
            out.ends.push(out.tokens.len() as u32);
        }
        out.tokens.shrink_to_fit();
        out.ends.shrink_to_fit();
        out
    }

    fn len(&self) -> usize {
        self.ends.len()
    }

    fn line(&self, index: usize) -> &[u32] {
        let start = index.checked_sub(1).map_or(0, |i| self.ends[i]);
        &self.tokens[start as usize..self.ends[index] as usize]
    }
}

/// Tokenized lines of documents, kept as long as their version is current.
#[derive(Default)]
pub struct TokenCache {
    entries: FxHashMap<String, (i64, Arc<Lines>)>,
}

impl TokenCache {
    pub fn remove(&mut self, uri: &str) {
        self.entries.remove(uri);
    }

    fn lines(&mut self, candidate: &Candidate) -> Arc<Lines> {
        match self.entries.get(&candidate.uri) {
            Some((version, lines)) if *version == candidate.version => lines.clone(),
            _ => {
                let lines = Arc::new(Lines::new(candidate.text.lines().take(MAX_LINES)));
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
fn best_window(reference: &FxHashSet<u32>, lines: &Lines) -> Option<(usize, usize, f64)> {
    let mut counts: FxHashMap<u32, usize> = FxHashMap::default();
    let mut shared = 0;
    let mut best: Option<(usize, usize, f64)> = None;
    for end in 0..lines.len() {
        for token in lines.line(end) {
            let count = counts.entry(*token).or_default();
            if *count == 0 && reference.contains(token) {
                shared += 1;
            }
            *count += 1;
        }
        if end >= WINDOW {
            for token in lines.line(end - WINDOW) {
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

/// The lines before the code, if the file starts with a license comment.
fn license_lines(lines: &[&str]) -> usize {
    let start = lines.iter().take_while(|l| l.trim().is_empty()).count();
    let first = lines.get(start).map_or("", |l| l.trim_start());
    let length = if first.starts_with("//") {
        lines[start..]
            .iter()
            .take_while(|l| l.trim_start().starts_with("//"))
            .count()
    } else if first.starts_with("/*") {
        lines[start..]
            .iter()
            .position(|l| l.contains("*/"))
            .map_or(0, |end| end + 1)
    } else {
        0
    };
    let comment = lines[start..start + length].join("\n").to_lowercase();
    if !["copyright", "license", "spdx"]
        .iter()
        .any(|word| comment.contains(word))
    {
        return 0;
    }
    let end = start + length;
    end + lines[end..]
        .iter()
        .take_while(|l| l.trim().is_empty())
        .count()
}

/// At most `max_bytes` of `text`: all of it if it fits, else the lines around
/// what is most similar to the code at the cursor.
pub fn relevant_part(prefix: &str, text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let all: Vec<&str> = context::truncate(text, MAX_DOCUMENT_BYTES)
        .split_inclusive('\n')
        .take(MAX_LINES)
        .collect();
    let lines = &all[license_lines(&all)..];
    let reference: FxHashSet<u32> = prefix.lines().rev().take(WINDOW).flat_map(tokens).collect();
    let hashed = Lines::new(lines.iter().copied());
    let (mut start, mut end) =
        best_window(&reference, &hashed).map_or((0, 0), |(start, end, _)| (start, end));

    let shared = |i: usize| {
        hashed
            .line(i)
            .iter()
            .filter(|t| reference.contains(t))
            .count()
    };
    let mut size: usize = lines[start..end].iter().map(|l| l.len()).sum();
    // Drop from the less similar side what is too much, then fill up what is left.
    while size > max_bytes && end - start > 1 {
        if shared(start) <= shared(end - 1) {
            size -= lines[start].len();
            start += 1;
        } else {
            end -= 1;
            size -= lines[end].len();
        }
    }
    loop {
        let mut grown = false;
        if end < lines.len() && size + lines[end].len() <= max_bytes {
            size += lines[end].len();
            end += 1;
            grown = true;
        }
        if start > 0 && size + lines[start - 1].len() <= max_bytes {
            start -= 1;
            size += lines[start].len();
            grown = true;
        }
        if !grown {
            break;
        }
    }
    // A single line may be longer than the limit.
    if start == end {
        end = lines.len().min(start + 1);
    }
    context::truncate(&lines[start..end].concat(), max_bytes).to_string()
}

/// At most one snippet per candidate, the most similar first.
pub fn similar_snippets(
    cache: &Mutex<TokenCache>,
    prefix: &str,
    candidates: &[Candidate],
    count: usize,
) -> Vec<Snippet> {
    let reference: FxHashSet<u32> = prefix.lines().rev().take(WINDOW).flat_map(tokens).collect();
    if reference.is_empty() {
        return Vec::new();
    }
    // All at once, so that a document closed meanwhile does not get cached
    // again. Comparing happens without the lock.
    let lines: Vec<Arc<Lines>> = {
        let mut cache = cache.lock().unwrap();
        candidates.iter().map(|c| cache.lines(c)).collect()
    };
    let mut found: Vec<_> = candidates
        .iter()
        .zip(lines)
        .filter_map(|(candidate, lines)| Some((candidate, best_window(&reference, &lines)?)))
        .collect();
    found.sort_by(|(_, a), (_, b)| b.2.total_cmp(&a.2));
    found
        .into_iter()
        .take(count)
        .map(|(candidate, (start, end, score))| {
            let text: Vec<&str> = candidate
                .text
                .lines()
                .skip(start)
                .take(end - start)
                .collect();
            Snippet {
                uri: candidate.uri.clone(),
                text: text.join("\n"),
                score,
            }
        })
        .collect()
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
        let cache = Mutex::default();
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
        let found = similar_snippets(&cache, "renderWidget(painter, rect, ", &candidates, 4);
        let uris: Vec<&str> = found.iter().map(|s| s.uri.as_str()).collect();
        assert_eq!(uris, ["close", "some"]);
        assert!(found[0].text.ends_with("palette)"));
        assert_eq!(found[0].text.lines().count(), WINDOW);
    }

    #[test]
    fn relevant_part_of_a_long_file() {
        let license = "// Copyright (C) renderWidget painter\n// SPDX-License-Identifier: X\n\n";
        let filler = "unrelated filler words\n".repeat(400);
        let text = format!(
            "{license}#include <first>\n{filler}void renderWidget(Painter painter)\n{filler}"
        );
        let part = relevant_part("renderWidget(painter, ", &text, 3000);
        assert!(part.contains("void renderWidget"), "{part}");
        assert!(part.len() <= 3000 && part.len() > 2900, "{}", part.len());

        // Nothing similar: the start, without the license.
        let part = relevant_part("xyzzy", &text, 3000);
        assert!(part.starts_with("#include <first>\n"), "{part}");
        let block = format!("/*\n * License: X\n */\n\nint first;\n{filler}");
        assert!(relevant_part("", &block, 100).starts_with("int first;"));
        let documented = format!("// Widgets.\nint first;\n{filler}");
        assert!(relevant_part("", &documented, 100).starts_with("// Widgets."));

        assert_eq!(relevant_part("xyzzy", license, 3000), license);
        // Lines too long for the limit are still cut to it.
        let long = format!("{}\n", "alpha ".repeat(100));
        assert_eq!(relevant_part("alpha", &long, 50).len(), 50);
        assert_eq!(relevant_part("xyzzy", &long, 50).len(), 50);
    }

    #[test]
    fn cache_follows_versions() {
        let cache = Mutex::default();
        let found = similar_snippets(&cache, "alpha", &[candidate("u", 1, "alpha")], 1);
        assert_eq!(found.len(), 1);
        let found = similar_snippets(&cache, "alpha", &[candidate("u", 2, "beta")], 1);
        assert!(found.is_empty());
    }
}
