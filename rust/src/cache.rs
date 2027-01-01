//! Recently received completions, also serving the user typing along them.

use std::collections::VecDeque;

const CAPACITY: usize = 64;

/// Identifies the place in a document a completion was made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    pub uri: String,
    pub language: String,
    pub model: String,
    /// Length of the whole text before the cursor.
    pub prefix_len: usize,
    /// The part of it that was sent.
    pub prefix: String,
    pub suffix: String,
}

impl CacheKey {
    /// The text typed since `earlier`, if this is the same place further along.
    fn typed_since<'a>(&'a self, earlier: &CacheKey) -> Option<&'a str> {
        if self.uri != earlier.uri
            || self.language != earlier.language
            || self.model != earlier.model
            || self.suffix != earlier.suffix
        {
            return None;
        }
        let typed_len = self.prefix_len.checked_sub(earlier.prefix_len)?;
        let split = self.prefix.len().checked_sub(typed_len)?;
        if !self.prefix.is_char_boundary(split) {
            return None;
        }
        let (before, typed) = self.prefix.split_at(split);
        // The sent windows start at different places in a long document.
        let overlap = before.len().min(earlier.prefix.len());
        (before.as_bytes()[before.len() - overlap..]
            == earlier.prefix.as_bytes()[earlier.prefix.len() - overlap..]
            && (overlap > 0 || earlier.prefix_len == 0))
            .then_some(typed)
    }
}

struct Entry {
    key: CacheKey,
    requested: usize,
    choices: Vec<String>,
}

#[derive(Default)]
pub struct CompletionCache {
    /// Least recently used first.
    entries: VecDeque<Entry>,
    generation: u64,
}

impl CompletionCache {
    /// Changes whenever the cache is cleared.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.generation += 1;
    }

    pub fn insert(&mut self, key: CacheKey, requested: usize, choices: Vec<String>) {
        if choices.is_empty() {
            return;
        }
        self.entries.retain(|e| e.key != key);
        if self.entries.len() >= CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            key,
            requested,
            choices,
        });
    }

    /// Returns what remains of the choices of a request that asked for at least
    /// `requested` of them.
    pub fn lookup(&mut self, key: &CacheKey, requested: usize) -> Option<Vec<String>> {
        let (index, remainders) = self.entries.iter().enumerate().rev().find_map(|(i, e)| {
            if e.requested < requested {
                return None;
            }
            let typed = key.typed_since(&e.key)?;
            let remainders: Vec<String> = e
                .choices
                .iter()
                .filter_map(|c| c.strip_prefix(typed))
                .filter(|rest| !rest.is_empty())
                .map(str::to_string)
                .collect();
            (!remainders.is_empty()).then_some((i, remainders))
        })?;
        if let Some(entry) = self.entries.remove(index) {
            self.entries.push_back(entry);
        }
        Some(remainders)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(prefix: &str) -> CacheKey {
        CacheKey {
            uri: "file:///a".into(),
            language: "cpp".into(),
            model: "m".into(),
            prefix_len: prefix.len(),
            prefix: prefix.into(),
            suffix: "}".into(),
        }
    }

    #[test]
    fn exact_typing_along_and_undo() {
        let mut cache = CompletionCache::default();
        cache.insert(key("int "), 1, vec!["main()".into()]);
        cache.insert(key("int x"), 1, vec![" = 0;".into()]);
        assert_eq!(cache.lookup(&key("int "), 1), Some(vec!["main()".into()]));
        assert_eq!(cache.lookup(&key("int ma"), 1), Some(vec!["in()".into()]));
        // Nothing remains once it has been typed completely.
        assert_eq!(cache.lookup(&key("int main()"), 1), None);
        // Undo returns to an earlier entry.
        assert_eq!(cache.lookup(&key("int x"), 1), Some(vec![" = 0;".into()]));
    }

    #[test]
    fn mismatches() {
        let mut cache = CompletionCache::default();
        cache.insert(key("int "), 1, vec!["main()".into()]);
        assert_eq!(cache.lookup(&key("int y"), 1), None);
        assert_eq!(cache.lookup(&key("int"), 1), None);
        assert_eq!(cache.lookup(&key("for "), 1), None);
        assert_eq!(cache.lookup(&key("int "), 3), None);
        let mut other = key("int ");
        other.uri = "file:///b".into();
        assert_eq!(cache.lookup(&other, 1), None);
        let mut other = key("int ");
        other.suffix = String::new();
        assert_eq!(cache.lookup(&other, 1), None);
        let mut other = key("int ");
        other.model = "n".into();
        assert_eq!(cache.lookup(&other, 1), None);
        cache.clear();
        assert_eq!(cache.lookup(&key("int "), 1), None);
    }

    #[test]
    fn sliding_window() {
        let mut cache = CompletionCache::default();
        let mut first = key("cdef");
        first.prefix_len = 100;
        cache.insert(first, 1, vec!["ghij".into()]);
        let mut later = key("efgh");
        later.prefix_len = 102;
        assert_eq!(cache.lookup(&later, 1), Some(vec!["ij".into()]));
        later.prefix = "xxgh".into();
        assert_eq!(cache.lookup(&later, 1), None);
    }

    #[test]
    fn bounded() {
        let mut cache = CompletionCache::default();
        for i in 0..CAPACITY + 1 {
            cache.insert(key(&format!("{i};")), 1, vec!["x".into()]);
        }
        assert_eq!(cache.lookup(&key("0;"), 1), None);
        assert!(cache.lookup(&key("1;"), 1).is_some());
    }
}
