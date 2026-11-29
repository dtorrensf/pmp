// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads the JSONL transcript of a finished agent run.
//!
//! Each line is one `session/update` notification, the same shape the live
//! bridge already renders. The panel only needs the streamed text, so the
//! transcript is reduced to the message chunks and line breaks, discarding
//! metadata and updates without a message.

use std::io;
use std::path::Path;

use crate::acp::SessionUpdateNotification;

/// Reads a run transcript and returns just its streamed text.
pub fn read(path: &Path) -> io::Result<String> {
    Ok(extract(&std::fs::read_to_string(path)?))
}

/// Extracts the text of every message chunk in a JSONL transcript.
///
/// Malformed or unknown lines are skipped instead of dropping the whole
/// transcript: a partially written last line from a crash must not hide the
/// output the agent already produced.
pub fn extract(jsonl: &str) -> String {
    let mut output = String::new();
    for (index, line) in jsonl.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionUpdateNotification>(line) {
            Ok(notification) => {
                if let Some(text) = notification.text() {
                    output.push_str(text);
                }
            }
            Err(error) => {
                tracing::debug!(
                    line = index + 1,
                    %error,
                    "skipping a malformed agent transcript line"
                );
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use crate::acp::{ContentBlock, SessionId, SessionUpdate, SessionUpdateNotification};

    use super::extract;

    fn notification(update: SessionUpdate) -> String {
        serde_json::to_string(&SessionUpdateNotification {
            session_id: SessionId::new("sess-1"),
            update,
        })
        .unwrap()
    }

    #[test]
    fn extracts_every_message_chunk_and_ignores_other_updates() {
        let transcript = [
            notification(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("Reading the task.\n"),
                message_id: None,
            }),
            notification(SessionUpdate::Plan {
                entries: Vec::new(),
            }),
            notification(SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("Checking the tests.\n"),
                message_id: None,
            }),
            notification(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("Done."),
                message_id: None,
            }),
        ]
        .join("\n");

        assert_eq!(
            extract(&transcript),
            "Reading the task.\nChecking the tests.\nDone."
        );
    }

    #[test]
    fn skips_malformed_and_empty_lines_without_losing_the_rest() {
        let transcript = format!(
            "\n{{\"not\":\"an update\"}}\n{}\n",
            notification(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("kept"),
                message_id: None,
            })
        );

        assert_eq!(extract(&transcript), "kept");
    }

    #[test]
    fn an_empty_transcript_has_no_text() {
        assert!(extract("").is_empty());
        assert!(extract("\n\n").is_empty());
    }
}
