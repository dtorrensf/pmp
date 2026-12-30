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
use crate::domain::redaction::redact_secrets;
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

/// How a conversation message should be presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// A spoken message: the agent's answer, a prompt or a follow-up.
    Message,
    /// The agent's private reasoning, shown apart from its answer.
    Thought,
    /// A lifecycle event: session, turn, permission or close.
    Event,
}

/// One message of the conversation, already attributed to its author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub actor: Actor,
    pub kind: MessageKind,
    pub text: String,
}

/// What one transcript entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryType {
    /// The ACP session was created.
    SessionOpen,
    /// A closed ACP session was reopened over its retained worktree.
    SessionResume,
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
            Self::SessionResume => "session_resume",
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
            secrets,
        })
    }

    /// Appends one entry and flushes it, so a crash keeps everything already
    /// streamed. Serialization cannot fail for the modelled payloads; if it
    /// ever did, the turn continues without that line.
    pub fn append(&mut self, turn: u32, actor: Actor, entry_type: EntryType, payload: Value) {
        let entry = Entry::new(self.run_id, turn, actor, entry_type, payload);
        let Ok(line) = serde_json::to_string(&entry) else {
            return;
        };
        let line = redact_secrets(&line, self.secrets.iter().map(String::as_str));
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

/// Reads a run transcript as stored: the JSONL text, envelopes included.
///
/// Feed the result to [`messages`], [`ends_in_thinking`] or [`conversation`].
/// Formatting it first would turn it into text those parsers cannot read.
pub fn read(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path)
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

/// The conversation as attributable messages, in order.
///
/// Consecutive text chunks from the same author and kind are merged, so a
/// streamed answer is one message instead of one per chunk. Version 2 entries
/// and legacy bare notifications both produce the same model.
pub fn messages(jsonl: &str) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();
    for entry in parse(jsonl) {
        let message = match entry {
            Parsed::Update(notification) => notification_message(&notification),
            Parsed::Entry(entry) => entry_message(&entry),
        };
        let Some(message) = message else {
            continue;
        };
        if let Some(last) = messages.last_mut()
            && last.actor == message.actor
            && last.kind == message.kind
            && message.kind != MessageKind::Event
        {
            last.text.push_str(&message.text);
        } else {
            messages.push(message);
        }
    }
    messages
}

/// Whether the transcript ends while the agent is thinking: its latest
/// activity is a non-empty thought chunk, not an answer, a tool call or the end
/// of the turn.
pub fn ends_in_thinking(jsonl: &str) -> bool {
    let mut thinking = false;
    for entry in parse(jsonl) {
        match entry {
            Parsed::Update(notification) => update_thinking(&mut thinking, &notification),
            Parsed::Entry(entry) => match entry.entry_type {
                EntryType::SessionUpdate => {
                    if let Ok(notification) =
                        serde_json::from_value::<SessionUpdateNotification>(entry.payload)
                    {
                        update_thinking(&mut thinking, &notification);
                    }
                }
                EntryType::SessionOpen
                | EntryType::SessionResume
                | EntryType::Prompt
                | EntryType::FollowUp
                | EntryType::TurnEnd
                | EntryType::Permission
                | EntryType::SessionClose => thinking = false,
            },
        }
    }
    thinking
}

fn update_thinking(thinking: &mut bool, notification: &SessionUpdateNotification) {
    match &notification.update {
        crate::acp::SessionUpdate::AgentThoughtChunk { .. } => {
            if notification.text().is_some_and(|text| !text.is_empty()) {
                *thinking = true;
            }
        }
        crate::acp::SessionUpdate::AgentMessageChunk { .. }
        | crate::acp::SessionUpdate::UserMessageChunk { .. } => {
            if notification.text().is_some_and(|text| !text.is_empty()) {
                *thinking = false;
            }
        }
        crate::acp::SessionUpdate::ToolCall { .. }
        | crate::acp::SessionUpdate::ToolCallUpdate { .. } => *thinking = false,
        _ => {}
    }
}

fn notification_message(notification: &SessionUpdateNotification) -> Option<Message> {
    let actor = match notification.update {
        crate::acp::SessionUpdate::UserMessageChunk { .. } => Actor::User,
        _ => Actor::Agent,
    };
    let kind = match notification.update {
        crate::acp::SessionUpdate::AgentThoughtChunk { .. } => MessageKind::Thought,
        _ => MessageKind::Message,
    };
    let text = notification.text()?;
    Some(Message {
        actor,
        kind,
        text: text.to_string(),
    })
}

fn entry_message(entry: &Entry) -> Option<Message> {
    let payload = &entry.payload;
    let (actor, kind, text) = match entry.entry_type {
        EntryType::Prompt | EntryType::FollowUp => {
            (entry.actor, MessageKind::Message, text_of(payload, "text"))
        }
        EntryType::SessionUpdate => {
            let notification =
                serde_json::from_value::<SessionUpdateNotification>(payload.clone()).ok()?;
            let message = notification_message(&notification)?;
            (message.actor, message.kind, message.text)
        }
        EntryType::SessionOpen => (
            Actor::System,
            MessageKind::Event,
            format!("session {} opened", text_of(payload, "session")),
        ),
        EntryType::SessionResume => (
            Actor::System,
            MessageKind::Event,
            format!("session {} reopened", text_of(payload, "session")),
        ),
        EntryType::TurnEnd => {
            let outcome = text_of(payload, "outcome");
            let reason = text_of(payload, "stop_reason");
            let detail = if reason.is_empty() {
                outcome
            } else {
                format!("{outcome} ({reason})")
            };
            (
                Actor::System,
                MessageKind::Event,
                format!("turn {} {detail}", entry.turn),
            )
        }
        EntryType::Permission => (
            Actor::System,
            MessageKind::Event,
            format!(
                "permission {} \"{}\": {}",
                text_of(payload, "tool_kind"),
                text_of(payload, "title"),
                text_of(payload, "decision")
            ),
        ),
        EntryType::SessionClose => (
            Actor::System,
            MessageKind::Event,
            format!("session closed ({})", text_of(payload, "status")),
        ),
    };
    if text.is_empty() {
        return None;
    }
    Some(Message { actor, kind, text })
}

/// The branded conversation: who said or did what, in order. Kept for the
/// closing notes and the legacy text view; the panel renders [`messages`].
pub fn conversation(jsonl: &str) -> String {
    let mut output = String::new();
    let mut last: Option<Actor> = None;
    for message in messages(jsonl) {
        if last != Some(message.actor) {
            if !output.is_empty() && !output.ends_with("\n\n") {
                output.push_str(if output.ends_with('\n') { "\n" } else { "\n\n" });
            }
            output.push('[');
            output.push_str(message.actor.label());
            output.push_str("] ");
            last = Some(message.actor);
        }
        output.push_str(&message.text);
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

    use super::{
        Actor, EntryType, MessageKind, Writer, conversation, ends_in_thinking, extract, messages,
        read,
    };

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
        let rendered = conversation(&read(&path).unwrap());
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
    fn a_stored_transcript_reads_back_as_renderable_messages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.jsonl");
        {
            let mut writer = Writer::open(&path, 7, Vec::new()).unwrap();
            writer.append(1, Actor::Pmp, EntryType::Prompt, json!({"text": "Go"}));
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Done."),
                },
            );
        }
        let stored = read(&path).unwrap();
        assert_eq!(stored, std::fs::read_to_string(&path).unwrap());

        let parsed = messages(&stored);
        assert_eq!(parsed.len(), 2, "{parsed:?}");
        assert_eq!(parsed[1].actor, Actor::Agent);
        assert_eq!(parsed[1].text, "Done.");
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
        let rendered = conversation(&read(&path).unwrap());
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
    fn messages_keep_the_participants_and_merge_streamed_chunks() {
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
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Reading. "),
                },
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: SessionUpdate::AgentThoughtChunk {
                        content: ContentBlock::text("Check the tests."),
                        message_id: None,
                    },
                },
            );
            writer.append_update(
                1,
                &SessionUpdateNotification {
                    session_id: SessionId::new("sess-1"),
                    update: text_update("Done."),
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
        let content = std::fs::read_to_string(&path).unwrap();
        let parsed = messages(&content);
        let summary: Vec<(Actor, MessageKind, &str)> = parsed
            .iter()
            .map(|message| (message.actor, message.kind, message.text.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (Actor::Pmp, MessageKind::Message, "Implement it"),
                (Actor::Agent, MessageKind::Message, "Reading. "),
                (Actor::Agent, MessageKind::Thought, "Check the tests."),
                (Actor::Agent, MessageKind::Message, "Done."),
                (Actor::User, MessageKind::Message, "Add tests"),
                (
                    Actor::System,
                    MessageKind::Event,
                    "turn 2 finished (end_turn)"
                ),
            ]
        );
    }

    #[test]
    fn ends_in_thinking_tracks_the_latest_activity() {
        let thought = legacy(SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text("Checking the tests."),
            message_id: None,
        });
        assert!(ends_in_thinking(&thought));

        let with_plan = format!(
            "{thought}\n{}",
            legacy(SessionUpdate::Plan { entries: vec![] })
        );
        assert!(ends_in_thinking(&with_plan));

        let with_answer = format!("{thought}\n{}", legacy(text_update("Done.")));
        assert!(!ends_in_thinking(&with_answer));

        let with_tool = format!(
            "{thought}\n{}",
            legacy(SessionUpdate::ToolCall {
                tool_call_id: "call-1".to_string(),
                title: Some("Run cargo test".to_string()),
                kind: None,
                status: None,
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: None,
            })
        );
        assert!(!ends_in_thinking(&with_tool));
    }

    #[test]
    fn messages_read_legacy_notifications_as_agent_text() {
        let transcript = [
            legacy(text_update("Reading. ")),
            legacy(text_update("Done.")),
        ]
        .join("\n");
        let parsed = messages(&transcript);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].actor, Actor::Agent);
        assert_eq!(parsed[0].kind, MessageKind::Message);
        assert_eq!(parsed[0].text, "Reading. Done.");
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
