use crate::edits::EditHistory;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const MAX_PREFIX_BYTES: usize = 8192;
const MAX_SUFFIX_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct Document {
    pub version: i64,
    pub language_id: String,
    pub relative_path: String,
    pub text: Arc<str>,
    /// Higher for more recently used documents.
    pub used: u64,
}

#[derive(Debug, Default)]
pub struct DocumentStore {
    docs: HashMap<String, Document>,
    sequence: u64,
    pub edits: EditHistory,
}

impl DocumentStore {
    pub fn open(
        &mut self,
        uri: String,
        language_id: String,
        relative_path: String,
        version: i64,
        text: String,
    ) {
        self.sequence += 1;
        self.docs.insert(
            uri,
            Document {
                version,
                language_id,
                relative_path,
                text: text.into(),
                used: self.sequence,
            },
        );
    }
    /// Returns the new text, unless the change was ignored.
    pub fn change(
        &mut self,
        uri: &str,
        version: i64,
        text: String,
        now: Instant,
    ) -> Option<Arc<str>> {
        let doc = self.docs.get_mut(uri)?;
        if version <= doc.version {
            return None;
        }
        self.edits.record(uri, &doc.text, &text, now);
        self.sequence += 1;
        doc.used = self.sequence;
        doc.version = version;
        doc.text = text.into();
        Some(doc.text.clone())
    }
    pub fn get(&self, uri: &str) -> Option<&Document> {
        self.docs.get(uri)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Document)> {
        self.docs.iter()
    }
    pub fn close(&mut self, uri: &str) {
        self.docs.remove(uri);
        self.edits.remove(uri);
    }
}

/// The part of the text before the cursor which is sent.
pub fn prompt_window(prefix: &str) -> &str {
    cap_start(prefix, MAX_PREFIX_BYTES)
}

/// The part of the text after the cursor which is sent.
pub fn suffix_window(suffix: &str) -> &str {
    crate::context::truncate(suffix, MAX_SUFFIX_BYTES)
}

fn cap_start(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Convert 0-based line + UTF-16 column to byte offset. Clamps column to line end.
pub fn utf16_pos_to_byte_offset(text: &str, line: u32, utf16_col: u32) -> Option<usize> {
    // Find start of target line, tracking \r\n / \n / \r lengths manually.
    let mut cur_line: u32 = 0;
    let mut line_start = 0usize;
    // Iterate to find line_start.
    let mut i = 0usize;
    while cur_line < line {
        if i >= text.len() {
            return None;
        }
        let rest = &text[i..];
        if let Some(idx) = rest.find('\n') {
            i += idx + 1;
            cur_line += 1;
            line_start = i;
        } else {
            return None;
        }
    }
    // End of target line (excluding \r\n / \n / \r)
    let rest = &text[line_start..];
    let line_len_bytes = rest.find(['\n', '\r']).unwrap_or(rest.len());
    let line_text = &rest[..line_len_bytes];
    // Walk chars accumulating UTF-16 units.
    let mut col: u32 = 0;
    for (byte_idx, ch) in line_text.char_indices() {
        if col >= utf16_col {
            return Some(line_start + byte_idx);
        }
        col += ch.len_utf16() as u32;
        if col > utf16_col {
            // Cursor lands inside surrogate pair; clamp to after this char.
            return Some(line_start + byte_idx + ch.len_utf8());
        }
        if col == utf16_col {
            return Some(line_start + byte_idx + ch.len_utf8());
        }
    }
    // At or past end: clamp to end of line.
    Some(line_start + line_len_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_offset() {
        assert_eq!(utf16_pos_to_byte_offset("abc\ndef\n", 0, 0), Some(0));
        assert_eq!(utf16_pos_to_byte_offset("abc\ndef\n", 0, 2), Some(2));
        assert_eq!(utf16_pos_to_byte_offset("abc\ndef\n", 1, 1), Some(5));
        assert_eq!(utf16_pos_to_byte_offset("abc\ndef", 1, 99), Some(7));
    }
    #[test]
    fn crlf_offset() {
        // "ab\r\ncd\r\n": line1 starts at 4
        assert_eq!(utf16_pos_to_byte_offset("ab\r\ncd\r\n", 1, 0), Some(4));
        assert_eq!(utf16_pos_to_byte_offset("ab\r\ncd\r\n", 0, 99), Some(2));
    }
    #[test]
    fn utf16_surrogate() {
        // emoji is 2 UTF-16 units, 4 bytes. "a😀b": col2 is after 'a'+?
        // col0='a' start, col1=emoji start, col3='b' start
        let t = "a\u{1F600}b\n";
        assert_eq!(utf16_pos_to_byte_offset(t, 0, 1), Some(1));
        assert_eq!(utf16_pos_to_byte_offset(t, 0, 3), Some(5));
        assert_eq!(utf16_pos_to_byte_offset(t, 0, 4), Some(6));
    }
    #[test]
    fn out_of_range_line() {
        assert_eq!(utf16_pos_to_byte_offset("abc\n", 5, 0), None);
    }
    #[test]
    fn store_open_change_close() {
        let mut s = DocumentStore::default();
        let now = Instant::now();
        s.open(
            "u".into(),
            "cpp".into(),
            "a.cpp".into(),
            1,
            "int x;\n".into(),
        );
        assert!(s.change("u", 1, "changed\n".into(), now).is_none());
        assert_eq!(&*s.get("u").unwrap().text, "int x;\n");
        assert!(s.change("u", 2, "changed\n".into(), now).is_some());
        assert_eq!(&*s.get("u").unwrap().text, "changed\n");
        assert_eq!(s.edits.summaries("other", 0).len(), 1);
        assert!(s.change("unknown", 3, "x".into(), now).is_none());
        s.close("u");
        assert!(s.get("u").is_none());
        assert!(s.edits.summaries("other", 0).is_empty());
    }
    #[test]
    fn caps_bounded() {
        let big = "\u{e4}".repeat(20000);
        assert_eq!(prompt_window(&big).len(), MAX_PREFIX_BYTES);
        assert_eq!(suffix_window(&big).len(), MAX_SUFFIX_BYTES);
        assert_eq!(prompt_window("ab"), "ab");
    }
}
