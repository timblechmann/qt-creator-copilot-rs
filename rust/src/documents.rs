use crate::protocol::TextPos;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Document {
    pub version: i64,
    pub language_id: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct DocumentStore {
    docs: HashMap<String, Document>,
}

impl DocumentStore {
    pub fn open(&mut self, uri: String, language_id: String, version: i64, text: String) {
        self.docs.insert(
            uri,
            Document {
                version,
                language_id,
                text,
            },
        );
    }
    pub fn change(&mut self, uri: &str, version: i64, text: String) {
        if let Some(doc) = self.docs.get_mut(uri) {
            if version > doc.version {
                doc.version = version;
                doc.text = text;
            }
        }
    }
    pub fn version(&self, uri: &str) -> Option<i64> {
        self.docs.get(uri).map(|doc| doc.version)
    }
    pub fn close(&mut self, uri: &str) {
        self.docs.remove(uri);
    }
    /// Returns (prefix, suffix, language_id).
    pub fn get_prompt_and_suffix(
        &self,
        uri: &str,
        pos: TextPos,
    ) -> Option<(String, String, String)> {
        let doc = self.docs.get(uri)?;
        prompt_and_suffix_for_text(&doc.text, pos, &doc.language_id)
    }
}

/// Returns (prefix, suffix, language_id) for text given directly by the caller.
pub fn prompt_and_suffix_for_text(
    text: &str,
    pos: TextPos,
    language_id: &str,
) -> Option<(String, String, String)> {
    let offset = utf16_pos_to_byte_offset(text, pos.line, pos.character)?;
    let prefix = cap_start(&text[..offset], 8192);
    let suffix = cap_end(&text[offset..], 4096);
    Some((prefix, suffix, language_id.to_string()))
}

fn cap_start(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}
fn cap_end(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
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
    let _ = i;
    Some(line_start + line_len_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TextPos;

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
        s.open("file:///a.cpp".into(), "cpp".into(), 1, "int x;\n".into());
        let (pre, suf, lang) = s
            .get_prompt_and_suffix(
                "file:///a.cpp",
                TextPos {
                    line: 0,
                    character: 4,
                },
            )
            .unwrap();
        assert_eq!(pre, "int ");
        assert_eq!(suf, "x;\n");
        assert_eq!(lang, "cpp");
        // stale version ignored (character past EOL clamps to line end)
        let text_of = |s: &DocumentStore, uri: &str| {
            s.get_prompt_and_suffix(
                uri,
                TextPos {
                    line: 0,
                    character: 1000,
                },
            )
            .map(|(pre, _, _)| pre)
        };
        s.change("file:///a.cpp", 1, "changed\n".into());
        assert_eq!(text_of(&s, "file:///a.cpp").as_deref(), Some("int x;"));
        s.change("file:///a.cpp", 2, "changed\n".into());
        assert_eq!(text_of(&s, "file:///a.cpp").as_deref(), Some("changed"));
        s.change("file:///unknown", 3, "x".into());
        assert_eq!(text_of(&s, "file:///unknown"), None);
        s.close("file:///a.cpp");
        assert!(s
            .get_prompt_and_suffix(
                "file:///a.cpp",
                TextPos {
                    line: 0,
                    character: 0
                }
            )
            .is_none());
    }
    #[test]
    fn prompt_for_text_fallback() {
        let (pre, suf, lang) = prompt_and_suffix_for_text(
            "int x;\n",
            TextPos {
                line: 0,
                character: 4,
            },
            "cpp",
        )
        .unwrap();
        assert_eq!(pre, "int ");
        assert_eq!(suf, "x;\n");
        assert_eq!(lang, "cpp");
        assert!(prompt_and_suffix_for_text(
            "abc\n",
            TextPos {
                line: 9,
                character: 0
            },
            "cpp"
        )
        .is_none());
    }
    #[test]
    fn caps_bounded() {
        let mut s = DocumentStore::default();
        let big = "a".repeat(20000);
        s.open("u".into(), "cpp".into(), 1, big.clone());
        let (pre, suf, _) = s
            .get_prompt_and_suffix(
                "u",
                TextPos {
                    line: 0,
                    character: 20000,
                },
            )
            .unwrap();
        assert!(pre.len() <= 8192);
        assert!(suf.is_empty());
        let (_, suf2, _) = s
            .get_prompt_and_suffix(
                "u",
                TextPos {
                    line: 0,
                    character: 0,
                },
            )
            .unwrap();
        assert!(suf2.len() <= 4096);
    }
}
