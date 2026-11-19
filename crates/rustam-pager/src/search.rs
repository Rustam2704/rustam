//! A substring search over paragraphs. The hit bounds are in bytes, on the character
//! boundaries of the source text.

use crate::Hit;

/// What is searched for: for a case-insensitive search it is already lowercased character by character.
pub(crate) struct Needle {
    text: String,
    sensitive: bool,
    ascii: bool,
}

/// Buffers reused between paragraphs.
#[derive(Default)]
pub(crate) struct Scratch {
    lower: String,
    /// For each byte of the lowercase text, the start of the source character.
    map: Vec<usize>,
}

impl Needle {
    pub fn new(query: &str, sensitive: bool) -> Self {
        let text: String = if sensitive {
            query.to_owned()
        } else {
            query.chars().flat_map(char::to_lowercase).collect()
        };
        let ascii = text.is_ascii();
        Self {
            text,
            sensitive,
            ascii,
        }
    }

    /// Appends to `out` all non-overlapping hits of the paragraph `item`.
    pub fn find_all(&self, text: &str, item: usize, scratch: &mut Scratch, out: &mut Vec<Hit>) {
        if self.text.is_empty() {
            return;
        }
        if self.sensitive {
            for (start, found) in text.match_indices(self.text.as_str()) {
                out.push(Hit {
                    item,
                    start,
                    end: start + found.len(),
                });
            }
            return;
        }
        if self.ascii && text.is_ascii() {
            scratch.lower.clear();
            scratch.lower.push_str(text);
            scratch.lower.make_ascii_lowercase();
            for (start, found) in scratch.lower.match_indices(self.text.as_str()) {
                out.push(Hit {
                    item,
                    start,
                    end: start + found.len(),
                });
            }
            return;
        }
        scratch.lower.clear();
        scratch.map.clear();
        for (at, ch) in text.char_indices() {
            for lower in ch.to_lowercase() {
                scratch.lower.push(lower);
                scratch
                    .map
                    .extend(std::iter::repeat_n(at, lower.len_utf8()));
            }
        }
        let mut last_end = 0;
        for (lower_start, found) in scratch.lower.match_indices(self.text.as_str()) {
            let start = scratch.map[lower_start];
            let last_char = scratch.map[lower_start + found.len() - 1];
            let end = last_char + text[last_char..].chars().next().map_or(0, char::len_utf8);
            if start < last_end {
                continue;
            }
            out.push(Hit { item, start, end });
            last_end = end;
        }
    }
}
