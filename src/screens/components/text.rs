// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Text cursor helpers shared by the assistant and agent composers.

/// Returns the slice of `text` before the character at `cursor`.
///
/// `cursor` counts Unicode scalar values, not bytes. A cursor past the end
/// returns the whole string.
pub fn chars_before(text: &str, cursor: usize) -> &str {
    let end = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::chars_before;

    #[test]
    fn chars_before_handles_start_middle_and_end() {
        assert_eq!(chars_before("hello", 0), "");
        assert_eq!(chars_before("hello", 2), "he");
        assert_eq!(chars_before("hello", 5), "hello");
    }

    #[test]
    fn chars_before_counts_characters_not_bytes() {
        assert_eq!(chars_before("añb", 2), "añ");
        assert_eq!(chars_before("añb", 3), "añb");
    }

    #[test]
    fn chars_before_past_the_end_returns_the_whole_text() {
        assert_eq!(chars_before("hello", 99), "hello");
        assert_eq!(chars_before("", 1), "");
    }
}
