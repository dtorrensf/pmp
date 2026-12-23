// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Extraction of labelled Markdown fences from agent replies.

/// Returns the content of the last complete fenced block tagged `label`.
///
/// An opening fence is a line whose trimmed text is backticks followed by
/// `label`; the block ends at the next line whose trimmed text is a closing
/// fence. A trailing unclosed block is ignored. Callers decide how to parse
/// the returned content and how to report failures.
pub(crate) fn last_fenced_block(text: &str, label: &str) -> Option<String> {
    let mut last = None;
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if current.is_none() && is_opening_fence(trimmed, label) {
            current = Some(Vec::new());
            continue;
        }
        if let Some(lines) = current.as_mut() {
            if trimmed == "```" {
                last = Some(lines.join("\n"));
                current = None;
            } else {
                lines.push(line);
            }
        }
    }
    last
}

fn is_opening_fence(trimmed: &str, label: &str) -> bool {
    trimmed.trim_start_matches('`') == label.trim_start_matches('`')
}

#[cfg(test)]
mod tests {
    use super::last_fenced_block;

    #[test]
    fn returns_the_last_complete_block_with_the_requested_label() {
        let text = "first\n```pmp-proposal\n{\"old\":true}\n```\n\
                    middle\n```other\nignored\n```\n\
                    last\n```pmp-proposal\n{\"new\":true}\n```\n";
        assert_eq!(
            last_fenced_block(text, "pmp-proposal").as_deref(),
            Some("{\"new\":true}")
        );
    }

    #[test]
    fn missing_and_unterminated_blocks_are_not_returned() {
        assert_eq!(last_fenced_block("plain reply", "pmp-summary"), None);
        assert_eq!(
            last_fenced_block("done\n```pmp-summary\nresult: half", "pmp-summary"),
            None
        );
    }

    #[test]
    fn earlier_complete_blocks_stay_available_before_an_unterminated_one() {
        let text = "```pmp-summary\nresult: ok\n```\n```pmp-summary\nunfinished";
        assert_eq!(
            last_fenced_block(text, "pmp-summary").as_deref(),
            Some("result: ok")
        );
    }
}
