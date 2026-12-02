// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The JSONL transcript of an agent session.
//!
//! Version 2 records the whole conversation, not just the agent's notifications:
//! every line is an envelope with the run id, the turn, a UTC timestamp, who
//! produced it (`pmp`, `user`, `agent` or `system`), what it is and its payload.
//! The initial prompt and the follow-ups are therefore part of the file, and a
//! reader can show the participants apart.
//!
//! Transcripts written before version 2 are bare `session/update`
//! notifications. Reading stays compatible: a line without the version marker
//! is parsed the legacy way, so old runs keep their output.

use std::io::{BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::SessionUpdateNotification;
use crate::domain::timestamp;

/// Version written by this build. Lines without it are legacy updates.
pub const VERSION: u32 = 2;

/// Who produced one transcript entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// PMP itself: the implementation prompt it sends before the first turn.
    Pmp,
    /// The person answering or steering the agent.
    User,
    /// The agent: messages, thoughts, plans and tool calls.
    Agent,
    /// PMP as a client: session lifecycle, turn ends and cancellations.
    System,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pmp => "pmp",
            Self::User => "user",
            Self::Agent => "agent",
            Self::System => "system",
        }
    }

    /// The label the panel prints before the entry's text.
    pub fn label(self) -> &'static str {
        self.as_str()
    }
}

/// What one transcript entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryType {
    /// The ACP session was created.
    SessionOpen,
    /// The first prompt of the session (the PMP implementation prompt).
    Prompt,
    /// A follow-up written by the user in the panel.
    FollowUp,
    /// One `session/update` notification from the agent.
    SessionUpdate,
    /// One turn ended.
    TurnEnd,
    /// A permission request was answered (or cancelled) by PMP.
    Permission,
    /// The session was closed and the run finished.
    SessionClose,
}

impl EntryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionOpen => "session_open",
            Self::Prompt => "prompt",
            Self::FollowUp => "follow_up",
            Self::SessionUpdate => "session_update",
            Self::TurnEnd => "turn_end",
            Self::Permission => "permission",
            Self::SessionClose => "session_close",
        }
    }
}

/// One line of a version 2 transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Envelope version. Always [`VERSION`] when written.
    pub v: u32,
    pub run_id: i64,
    /// 1-based turn of the session.
    pub turn: u32,
    /// UTC timestamp in the store format (`YYYY-MM-DD HH:MM:SS`).
    pub ts: String,
    pub actor: Actor,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
    pub payload: Value,
}

impl Entry {
    pub fn new(
        run_id: i64,
        turn: u32,
        actor: Actor,
        entry_type: EntryType,
        payload: Value,
    ) -> Self {
        Self {
            v: VERSION,
            run_id,
            turn,
            ts: timestamp::now_utc(),
            actor,
            entry_type,
            payload,
        }
    }
}

/// Appends version 2 entries to a run transcript, redacting the profile's
/// secret environment values before anything reaches the disk.
pub struct Writer {
    file: BufWriter<std::fs::File>,
    run_id: i64,
    secrets: Vec<String>,
}

impl Writer {
    /// Opens `path` for appending, creating it and its directory when needed.
    /// The file keeps the permissions of a credential file: `0600` on Unix.
    pub fn open(path: &Path, run_id: i64, secrets: Vec<String>) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(Self {
            file: BufWriter::new(options.open(path)?),
            run_id,
            secrets: secrets.into_iter().filter(|s| s.len() >= 4).collect(),
        })
    }

    /// Appends one entry and flushes it, so a crash keeps everything already
    /// streamed. Serialization cannot fail for the modelled payloads; if it
    /// ever did, the turn continues without that line.
    pub fn append(&mut self, turn: u32, actor: Actor, entry_type: EntryType, payload: Value) {
        let entry = Entry::new(self.run_id, turn, actor, entry_type, payload);
        let Ok(mut line) = serde_json::to_string(&entry) else {
            return;
        };
        for secret in &self.secrets {
            if line.contains(secret.as_str()) {
                line = line.replace(secret.as_str(), "***");
            }
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            let _ = self.file.write_all(b"\n");
            let _ = self.file.flush();
        }
    }

    /// Appends one `session/update` notification as an agent entry.
    pub fn append_update(&mut self, turn: u32, update: &SessionUpdateNotification) {
        let payload = serde_json::to_value(update).unwrap_or(Value::Null);
        self.append(turn, Actor::Agent, EntryType::SessionUpdate, payload);
    }
}

/// Reads a run transcript and returns the whole conversation, with the
/// participants labelled.
pub fn read(path: &Path) -> std::io::Result<String> {
    Ok(conversation(&std::fs::read_to_string(path)?))
}

/// The agent-only text of a transcript.
///
/// This is what the closing note keeps: the user's prompts and PMP's own
/// bookkeeping stay out of the task history, so a note always reflects what
/// the agent actually produced. Version 2 and legacy lines are both accepted.
pub fn extract(jsonl: &str) -> String {
    let mut output = String::new();
    for entry in parse(jsonl) {
        let Parsed::Entry(entry) = entry else {
            if let Parsed::Update(notification) = entry {
                push_entry_text(&mut output, &notification);
            }
            continue;
        };
        if entry.entry_type != EntryType::SessionUpdate || entry.actor != Actor::Agent {
            continue;
        }
        if let Ok(notification) = serde_json::from_value::<SessionUpdateNotification>(entry.payload)
        {
            push_entry_text(&mut output, &notification);
        }
    }
    output
}

/// Appends the text of an agent message or thought chunk; prompts, tool calls
/// and every other update carry no text to keep in a note.
fn push_entry_text(output: &mut String, notification: &SessionUpdateNotification) {
    if matches!(
        notification.update,
        crate::acp::SessionUpdate::AgentMessageChunk { .. }
            | crate::acp::SessionUpdate::AgentThoughtChunk { .. }
    ) && let Some(text) = notification.text()
    {
        output.push_str(text);
    }
}

/// The branded conversation: who said or did what, in order.
///
/// Consecutive chunks from the same actor share one label, so a streamed
/// answer reads as a single `[agent]` block instead of one prefix per chunk.
pub fn conversation(jsonl: &str) -> String {
    let mut output = String::new();
    let mut last: Option<&'static str> = None;
    for entry in parse(jsonl) {
        let (label, text) = match entry {
            Parsed::Update(notification) => {
                let label = match notification.update {
                    crate::acp::SessionUpdate::UserMessageChunk { .. } => "user",
                    crate::acp::SessionUpdate::AgentThoughtChunk { .. } => "agent",
                    _ => "agent",
                };
                let Some(text) = notification.text() else {
                    continue;
                };
                (label, text.to_string())
            }
            Parsed::Entry(entry) => {
                let payload = &entry.payload;
                match entry.entry_type {
                    EntryType::Prompt | EntryType::FollowUp => {
                        let text = payload
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        (entry.actor.label(), text.to_string())
                    }
                    EntryType::SessionUpdate => {
                        let Ok(notification) =
                            serde_json::from_value::<SessionUpdateNotification>(payload.clone())
                        else {
                            continue;
                        };
                        let label = entry.actor.label();
                        let Some(text) = notification.text() else {
                            continue;
                        };
                        (label, text.to_string())
                    }
                    EntryType::SessionOpen => (
                        "system",
                        format!("session {} opened\n", text_of(payload, "session")),
                    ),
                    EntryType::TurnEnd => {
                        let outcome = text_of(payload, "outcome");
                        let reason = text_of(payload, "stop_reason");
                        let detail = if reason.is_empty() {
                            outcome
                        } else {
                            format!("{outcome} ({reason})")
                        };
                        ("system", format!("turn {} {detail}\n", entry.turn))
                    }
                    EntryType::Permission => {
                        let kind = text_of(payload, "tool_kind");
                        let title = text_of(payload, "title");
                        let decision = text_of(payload, "decision");
                        (
                            "system",
                            format!("permission {kind} \"{title}\": {decision}\n"),
                        )
                    }
                    EntryType::SessionClose => (
                        "system",
                        format!("session closed ({})\n", text_of(payload, "status")),
                    ),
                }
            }
        };
        if text.is_empty() {
            continue;
        }
        if last != Some(label) {
            if !output.is_empty() && !output.ends_with("\n\n") {
                output.push_str(if output.ends_with('\n') { "\n" } else { "\n\n" });
            }
            output.push('[');
            output.push_str(label);
            output.push_str("] ");
            last = Some(label);
        }
        output.push_str(&text);
    }
    output
}

fn text_of(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// One parsed line: a version 2 envelope or a legacy notification.
enum Parsed {
    Entry(Entry),
    Update(SessionUpdateNotification),
}

/// Parses the transcript, skipping malformed lines: a partially written last
/// line from a crash must not hide everything the agent already produced.
fn parse(jsonl: &str) -> Vec<Parsed> {
    let mut parsed = Vec::new();
    for (index, line) in jsonl.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<Entry>(line)
            && entry.v == VERSION
        {
            parsed.push(Parsed::Entry(entry));
            continue;
        }
        match serde_json::from_str::<SessionUpdateNotification>(line) {
            Ok(notification) => parsed.push(Parsed::Update(notification)),
            Err(error) => tracing::debug!(
                line = index + 1,
                %error,
                "skipping a malformed agent transcript line"
            ),
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::acp::{ContentBlock, SessionId, SessionUpdate, SessionUpdateNotification};

    use super::{Actor, EntryType, Writer, conversation, extract, read};

    fn legacy(update: SessionUpdate) -> String {
        serde_json::to_string(&SessionUpdateNotification {
            session_id: SessionId::new("sess-1"),
            update,
        })
        .unwrap()
    }

    fn text_update(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text(text),
            message_id: None,
        }
    }

    #[test]
    fn legacy_transcripts_are_still_read() {
        let transcript = [
            legacy(text_update("Reading the task.\n")),
            legacy(SessionUpdate::Plan { entries: vec![] }),
            legacy(text_update("Done.")),
        ]
        .join("\n");

        assert_eq!(extract(&transcript), "Reading the task.\nDone.");
        assert_eq!(
            conversation(&transcript),
            "[agent] Reading the task.\nDone."
        );
    }

    #[test]
    fn extract_keeps_only_agent_messages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(&path, 7, Vec::new()).unwrap();
            writer.append(
                1,
                Actor::Pmp,
                EntryType::Prompt,
                json!({"text": "Implement it"}),
            );
            writer.append(
                1,
                Actor::User,
                EntryType::FollowUp,
                json!({"text": "Also test"}),
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Working"),
                },
            );
            writer.append_update(
                2,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Done"),
                },
            );
        }
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(extract(&content), "WorkingDone");
        let rendered = read(&path).unwrap();
        assert!(rendered.contains("[pmp] Implement it"), "{rendered}");
        assert!(rendered.contains("[user] Also test"), "{rendered}");
    }

    #[test]
    fn permission_entries_are_ignored_by_extract_and_shown_in_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(&path, 7, Vec::new()).unwrap();
            writer.append(
                1,
                Actor::System,
                EntryType::Permission,
                json!({
                    "tool_kind": "execute",
                    "title": "Run the test suite",
                    "decision": "allowed once",
                }),
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Done."),
                },
            );
        }
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(extract(&content), "Done.");
        let rendered = conversation(&content);
        assert!(
            rendered.contains("permission execute \"Run the test suite\": allowed once"),
            "{rendered}"
        );
        assert!(rendered.contains("[system]"), "{rendered}");
    }

    #[test]
    fn writes_versioned_entries_with_every_envelope_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(&path, 42, Vec::new()).unwrap();
            writer.append(
                3,
                Actor::User,
                EntryType::FollowUp,
                json!({"text": "Please rerun the tests"}),
            );
            writer.append_update(
                3,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Running them"),
                },
            );
        }
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["v"], 2);
        assert_eq!(first["run_id"], 42);
        assert_eq!(first["turn"], 3);
        assert_eq!(first["actor"], "user");
        assert_eq!(first["type"], "follow_up");
        assert_eq!(first["payload"]["text"], "Please rerun the tests");
        assert_eq!(first["ts"].as_str().unwrap().len(), 19);
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["actor"], "agent");
        assert_eq!(second["type"], "session_update");
        assert_eq!(
            second["payload"]["update"]["sessionUpdate"],
            "agent_message_chunk"
        );
    }

    #[test]
    fn conversation_labels_pmp_user_agent_and_system() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(&path, 9, Vec::new()).unwrap();
            writer.append(
                0,
                Actor::System,
                EntryType::SessionOpen,
                json!({"session": "sess-1"}),
            );
            writer.append(
                1,
                Actor::Pmp,
                EntryType::Prompt,
                json!({"text": "Implement C18"}),
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Reading."),
                },
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update(" Done."),
                },
            );
            writer.append(
                2,
                Actor::User,
                EntryType::FollowUp,
                json!({"text": "Add tests"}),
            );
            writer.append(
                2,
                Actor::System,
                EntryType::TurnEnd,
                json!({"outcome": "finished", "stop_reason": "end_turn"}),
            );
        }
        let rendered = read(&path).unwrap();
        assert!(
            rendered.starts_with("[system] session sess-1 opened"),
            "{rendered}"
        );
        assert!(rendered.contains("[pmp] Implement C18"), "{rendered}");
        assert_eq!(rendered.matches("[agent]").count(), 1, "{rendered}");
        assert!(rendered.contains("[agent] Reading. Done."), "{rendered}");
        assert!(rendered.contains("[user] Add tests"), "{rendered}");
        assert!(
            rendered.contains("[system] turn 2 finished (end_turn)"),
            "{rendered}"
        );
    }

    #[test]
    fn writer_redacts_profile_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(
                &path,
                1,
                vec!["super-secret".to_string(), "abc".to_string()],
            )
            .unwrap();
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("using super-secret and abc"),
                },
            );
        }
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains("super-secret"), "{content}");
        assert!(content.contains("*** and abc"), "{content}");
    }

    #[test]
    fn skips_malformed_and_empty_lines_without_losing_the_rest() {
        let transcript = format!(
            "\n{{\"not\":\"an update\"}}\n{}\n",
            legacy(text_update("kept"))
        );

        assert_eq!(extract(&transcript), "kept");
        assert_eq!(conversation(&transcript), "[agent] kept");
    }

    #[test]
    fn an_empty_transcript_has_no_text() {
        assert!(extract("").is_empty());
        assert!(conversation("").is_empty());
        assert!(extract("\n\n").is_empty());
    }
}
