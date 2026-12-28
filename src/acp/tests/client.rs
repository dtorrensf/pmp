// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Client tests against the simulated agent: negotiation, session setup,
//! prompt streaming, cancellation, permission requests, unknown updates and
//! orderly shutdown.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::acp::sim::{self, AgentAsk, SimOptions};
use crate::acp::{
    AcpClient, AcpEvent, ContentBlock, Decision, PermissionHandler, PermissionRequest, SessionId,
    SessionUpdate,
};
use crate::domain::error::ErrorCode;

/// A real directory, so the working-directory validation passes.
fn workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("a temporary workspace")
}

/// Collects the events published so far, after the prompt future resolved.
fn drain(events: &mut tokio::sync::broadcast::Receiver<AcpEvent>) -> Vec<AcpEvent> {
    let mut collected = Vec::new();
    while let Ok(event) = events.try_recv() {
        collected.push(event);
    }
    collected
}

#[tokio::test]
async fn initialize_negotiates_the_protocol_and_reports_the_agent() {
    let (client, _agent) = sim::spawn(SimOptions::default()).await;
    let response = client.initialize().await.expect("initialize succeeds");
    assert_eq!(response.protocol_version, 1);
    assert!(response.agent_capabilities.load_session);
    assert!(response.agent_capabilities.prompt_capabilities.image);
    assert_eq!(response.agent_label(), "simulated 0.0.1");
    assert!(!client.is_closed());
    client.shutdown().await;
}

#[tokio::test]
async fn initialize_refuses_a_protocol_version_it_cannot_speak() {
    let (client, _agent) = sim::spawn(SimOptions {
        protocol_version: 2,
        ..SimOptions::default()
    })
    .await;
    let error = client.initialize().await.expect_err("v2 is refused");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("ACP v2 and pmp supports v1"),
        "{}",
        error.user_message()
    );
    client.shutdown().await;
}

#[tokio::test]
async fn initialize_surfaces_the_agent_error() {
    let (client, _agent) = sim::spawn(SimOptions {
        fail_initialize: Some("no credits left".to_string()),
        ..SimOptions::default()
    })
    .await;
    let error = client.initialize().await.expect_err("the agent refused");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(error.user_message().contains("no credits left"));
    assert!(!error.is_retryable());
    client.shutdown().await;
}

#[tokio::test]
async fn garbage_from_the_agent_fails_the_request_and_closes_the_connection() {
    let (client, _agent) = sim::spawn(SimOptions {
        garbage: Some("{\"jsonrpc\":".to_string()),
        ..SimOptions::default()
    })
    .await;
    let mut events = client.subscribe();
    let error = client.initialize().await.expect_err("garbage is fatal");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(error.user_message().contains("invalid JSON"));
    assert!(client.is_closed());
    let reason = client.closed_reason().expect("the reason is kept");
    assert!(reason.contains("invalid JSON"), "{reason}");
    assert!(matches!(
        events.recv().await.expect("a closed event"),
        AcpEvent::Closed { .. }
    ));
    client.shutdown().await;
}

#[tokio::test]
async fn an_agent_that_dies_closes_the_connection() {
    let (client, _agent) = sim::spawn(SimOptions {
        die_on_initialize: true,
        ..SimOptions::default()
    })
    .await;
    let error = client.initialize().await.expect_err("the agent is gone");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(client.is_closed());
    assert_eq!(
        client.initialize().await.expect_err("still closed").code(),
        ErrorCode::AgentFailed
    );
    client.shutdown().await;
}

#[tokio::test]
async fn a_hung_agent_hits_the_request_deadline() {
    let (client, _agent) = sim::spawn(SimOptions {
        hang: true,
        ..SimOptions::default()
    })
    .await;
    let client = client.with_request_timeout(Duration::from_millis(40));
    let error = client.initialize().await.expect_err("the deadline fires");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("timed out after 40ms"),
        "{}",
        error.user_message()
    );
    client.shutdown().await;
}

#[tokio::test]
async fn new_session_sends_the_working_directory() {
    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client
        .new_session(workspace.path())
        .await
        .expect("a session id");
    assert_eq!(session.as_str(), "sess-sim");
    let params = agent.session_params().expect("session/new was sent");
    let expected = std::path::absolute(workspace.path()).unwrap();
    assert_eq!(params["cwd"], expected.to_string_lossy().as_ref());
    assert!(
        params.get("mcpServers").is_none(),
        "no servers are injected yet"
    );
    client.shutdown().await;
}

#[tokio::test]
async fn new_session_with_injects_mcp_servers() {
    use crate::acp::{McpServer, NewSessionRequest};

    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let request = NewSessionRequest {
        cwd: workspace.path().to_string_lossy().into_owned(),
        mcp_servers: vec![McpServer {
            name: "pmp".to_string(),
            command: "/usr/local/bin/pmp".to_string(),
            args: vec!["mcp".to_string()],
            env: Vec::new(),
        }],
    };
    client.new_session_with(request).await.unwrap();
    let params = agent.session_params().expect("session/new was sent");
    assert_eq!(params["mcpServers"][0]["name"], "pmp");
    assert_eq!(params["mcpServers"][0]["command"], "/usr/local/bin/pmp");
    client.shutdown().await;
}

#[tokio::test]
async fn new_session_rejects_a_working_directory_that_is_not_one() {
    let (client, _agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();

    let relative = client
        .new_session(Path::new("definitely/not/here"))
        .await
        .expect_err("a relative path is not a directory");
    assert_eq!(relative.code(), ErrorCode::Validation);
    assert!(relative.user_message().contains("working directory"));

    let missing = client
        .new_session(Path::new("/definitely/not/a/pmp/workspace"))
        .await
        .expect_err("the directory does not exist");
    assert_eq!(missing.code(), ErrorCode::Validation);
    assert!(!missing.is_retryable());
    client.shutdown().await;
}

#[tokio::test]
async fn session_response_exposes_the_announced_config_options() {
    let (client, agent) = sim::spawn(SimOptions {
        config_options: vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "sonnet",
            "options": [
                { "value": "sonnet", "name": "Sonnet" },
                { "value": "opus", "name": "Opus" }
            ]
        })],
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let response = client.new_session_response(workspace.path()).await.unwrap();
    assert_eq!(response.session_id.as_str(), "sess-sim");
    let model = crate::acp::protocol::model_option(&response.config_options).unwrap();
    assert_eq!(model.current_text(), Some("sonnet"));
    assert_eq!(
        agent.session_params().unwrap()["cwd"],
        workspace.path().to_string_lossy().as_ref()
    );
    client.shutdown().await;
}

#[tokio::test]
async fn session_response_accepts_null_and_omitted_config_options() {
    for options in [
        SimOptions {
            null_config_options: true,
            ..SimOptions::default()
        },
        SimOptions {
            omit_config_options: true,
            ..SimOptions::default()
        },
    ] {
        let (client, _agent) = sim::spawn(options).await;
        client.initialize().await.unwrap();
        let workspace = workspace();
        let response = client.new_session_response(workspace.path()).await.unwrap();
        assert_eq!(response.session_id.as_str(), "sess-sim");
        assert!(response.config_options.is_empty());
        client.shutdown().await;
    }
}

#[tokio::test]
async fn set_config_option_sends_the_model_and_returns_the_full_state() {
    let (client, agent) = sim::spawn(SimOptions {
        config_options: vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "sonnet",
            "options": [
                { "value": "sonnet", "name": "Sonnet" },
                { "value": "opus", "name": "Opus" }
            ]
        })],
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();

    let options = client
        .set_config_option(&session, "model", "opus")
        .await
        .unwrap();
    let sent = agent.set_config_params();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["sessionId"], session.as_str());
    assert_eq!(sent[0]["configId"], "model");
    assert_eq!(sent[0]["value"], "opus");
    assert_eq!(
        crate::acp::protocol::model_option(&options)
            .unwrap()
            .current_text(),
        Some("opus")
    );
    client.shutdown().await;
}

#[tokio::test]
async fn an_agent_error_setting_the_model_is_reported() {
    let (client, _agent) = sim::spawn(SimOptions {
        config_options: vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "sonnet",
            "options": [
                { "value": "sonnet", "name": "Sonnet" },
                { "value": "opus", "name": "Opus" }
            ]
        })],
        fail_set_config: Some("unknown model".to_string()),
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let error = client
        .set_config_option(&session, "model", "opus")
        .await
        .expect_err("the agent rejected the change");
    assert!(error.user_message().contains("unknown model"), "{error:?}");
    client.shutdown().await;
}

#[tokio::test]
async fn set_config_option_rejects_blank_ids_and_values_without_contacting_the_agent() {
    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    assert!(
        client
            .set_config_option(&session, "  ", "opus")
            .await
            .is_err()
    );
    assert!(
        client
            .set_config_option(&session, "model", " ")
            .await
            .is_err()
    );
    assert!(agent.set_config_params().is_empty());
    client.shutdown().await;
}

#[tokio::test]
async fn prompt_streams_updates_in_order_and_returns_the_stop_reason() {
    let options = SimOptions {
        updates: vec![
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "step one " },
            }),
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "checking the tests" },
            }),
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call-1",
                "title": "cargo test",
                "kind": "execute",
                "status": "in_progress",
            }),
            json!({
                "sessionUpdate": "plan",
                "entries": [{ "content": "verify", "priority": "high", "status": "pending" }],
            }),
        ],
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let mut events = client.subscribe();

    let stop = client
        .prompt(&session, "implement C1")
        .await
        .expect("the turn finishes");
    assert!(stop.is_end_turn());

    let updates: Vec<_> = drain(&mut events)
        .into_iter()
        .map(|event| match event {
            AcpEvent::Update(notification) => notification,
            other => panic!("unexpected event: {other:?}"),
        })
        .collect();
    let kinds: Vec<&str> = updates.iter().map(|u| u.update.kind()).collect();
    assert_eq!(
        kinds,
        [
            "agent_message_chunk",
            "agent_thought_chunk",
            "tool_call",
            "plan"
        ]
    );
    assert_eq!(updates[0].text(), Some("step one "));
    assert_eq!(updates[0].session_id, session);
    match &updates[2].update {
        SessionUpdate::ToolCall { title, status, .. } => {
            assert_eq!(title.as_deref(), Some("cargo test"));
            assert_eq!(status.as_ref().map(|s| s.as_str()), Some("in_progress"));
        }
        other => panic!("unexpected update: {other:?}"),
    }

    let prompt = agent.prompt_params().expect("session/prompt was sent");
    assert_eq!(prompt["sessionId"], "sess-sim");
    assert_eq!(prompt["prompt"][0]["text"], "implement C1");
    client.shutdown().await;
}

#[tokio::test]
async fn prompt_blocks_serialize_every_block() {
    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    client
        .prompt_blocks(
            &session,
            vec![ContentBlock::text("first"), ContentBlock::text("second")],
        )
        .await
        .unwrap();
    let prompt = agent.prompt_params().unwrap();
    assert_eq!(prompt["prompt"].as_array().unwrap().len(), 2);
    client.shutdown().await;
}

#[tokio::test]
async fn an_empty_prompt_is_a_validation_error() {
    let (client, _agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let error = client
        .prompt_blocks(&session, Vec::new())
        .await
        .expect_err("an empty prompt is rejected");
    assert_eq!(error.code(), ErrorCode::Validation);
    client.shutdown().await;
}

#[tokio::test]
async fn a_refusal_is_reported_as_a_stop_reason() {
    let (client, _agent) = sim::spawn(SimOptions {
        stop_reason: "refusal".to_string(),
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let stop = client.prompt(&session, "do something risky").await.unwrap();
    assert!(stop.is_refusal());
    client.shutdown().await;
}

#[tokio::test]
async fn cancel_stops_the_turn_with_the_cancelled_stop_reason() {
    let options = SimOptions {
        updates: vec![json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "working" },
        })],
        wait_for_cancel: true,
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let mut events = client.subscribe();

    let prompt = tokio::spawn({
        let client = client.clone();
        let session = session.clone();
        async move { client.prompt(&session, "go").await }
    });
    // The agent streams one update before waiting for the cancel, so the test
    // waits for real progress instead of sleeping.
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("an update arrives")
        .expect("the stream is open");
    assert!(matches!(first, AcpEvent::Update(_)));

    client.cancel(&session).await.expect("cancel is sent");
    let stop = prompt
        .await
        .expect("the task finishes")
        .expect("the turn ends");
    assert!(stop.is_cancelled());
    assert!(agent.was_cancelled());
    client.shutdown().await;
}

#[tokio::test]
async fn a_permission_request_is_answerable_without_a_ui() {
    let options = SimOptions {
        ask: Some(AgentAsk::permission(&SessionId::new("sess-sim"))),
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let mut events = client.subscribe();

    let stop = client.prompt(&session, "run the tests").await.unwrap();
    assert!(stop.is_end_turn());

    let answers = agent.answers();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].method, "session/request_permission");
    assert_eq!(
        answers[0].result,
        Ok(json!({ "outcome": { "outcome": "cancelled" } })),
        "without a dialog the safe answer is cancelled"
    );
    let unserved = drain(&mut events)
        .into_iter()
        .find(|event| matches!(event, AcpEvent::Unserved { .. }))
        .expect("the UI is told about the request");
    assert!(matches!(
        unserved,
        AcpEvent::Unserved { ref method, .. } if method == "session/request_permission"
    ));
    client.shutdown().await;
}

#[tokio::test]
async fn a_method_the_client_never_advertised_is_rejected_with_method_not_found() {
    let options = SimOptions {
        ask: Some(AgentAsk::new(
            "fs/read_text_file",
            json!({ "sessionId": "sess-sim", "path": "/tmp/x" }),
        )),
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();

    client.prompt(&session, "read a file").await.unwrap();
    let answers = agent.answers();
    let error = answers[0]
        .result
        .as_ref()
        .expect_err("the method is unsupported");
    assert_eq!(error.code, crate::acp::RpcError::METHOD_NOT_FOUND);
    assert!(client.initialize().await.is_ok(), "the session survives");
    client.shutdown().await;
}

#[tokio::test]
async fn an_unknown_update_does_not_break_the_turn() {
    let options = SimOptions {
        updates: vec![
            json!({ "sessionUpdate": "future_update", "tokens": { "input": 10 } }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "still here" },
            }),
        ],
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let mut events = client.subscribe();

    let stop = client.prompt(&session, "go").await.unwrap();
    assert!(stop.is_end_turn());
    let updates: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            AcpEvent::Update(notification) => Some(notification.update),
            _ => None,
        })
        .collect();
    assert_eq!(
        updates,
        vec![
            SessionUpdate::Unknown,
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("still here"),
                message_id: None,
            },
        ]
    );
    assert!(agent.answers().is_empty());
    client.shutdown().await;
}

#[tokio::test]
async fn shutdown_closes_the_pipe_and_announces_it_once() {
    let (client, mut agent) = sim::spawn(SimOptions::default()).await;
    assert!(!client.is_closed());
    let mut events = client.subscribe();
    client.shutdown().await;
    assert!(client.is_closed());
    assert!(agent.finished().await, "the agent saw EOF and ended");
    assert!(matches!(
        events.recv().await.expect("a closed event"),
        AcpEvent::Closed { .. }
    ));
    let error = client
        .cancel(&SessionId::new("sess-sim"))
        .await
        .expect_err("the connection is closed");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(error.user_message().contains("closed"));
}

#[tokio::test]
async fn from_io_connects_over_existing_pipes() {
    // Nobody answers on the other end, so the deadline is what ends the call.
    let (client_write, _agent_read) = tokio::io::duplex(64 * 1024);
    let (_agent_write, client_read) = tokio::io::duplex(64 * 1024);
    let client = AcpClient::from_io(client_read, client_write)
        .await
        .with_request_timeout(Duration::from_millis(30));
    assert!(!client.is_closed());
    let error = client.initialize().await.expect_err("nobody answers");
    assert!(error.user_message().contains("timed out"));
    client.shutdown().await;
    assert!(client.is_closed());
}

/// A handler that records every request it sees and answers with `answer`.
fn answering(
    answer: Option<Decision>,
    seen: Arc<Mutex<Vec<PermissionRequest>>>,
) -> PermissionHandler {
    Arc::new(move |request| {
        seen.lock().unwrap().push(request);
        Box::pin(async move { answer })
    })
}

#[tokio::test]
async fn the_handler_decision_is_sent_to_the_agent_as_the_offered_option() {
    let options = SimOptions {
        ask: Some(AgentAsk::permission(&SessionId::new("sess-sim"))),
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    client.on_permission_request(answering(Some(Decision::AllowOnce), Arc::clone(&seen)));

    let stop = client.prompt(&session, "run the tests").await.unwrap();
    assert!(stop.is_end_turn());

    let answers = agent.answers();
    assert_eq!(answers.len(), 1);
    assert_eq!(
        answers[0].result,
        Ok(json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })),
    );
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].title, "Run the test suite");
    assert_eq!(seen[0].tool_kind, "execute");
    client.shutdown().await;
}

#[tokio::test]
async fn no_decision_cancels_the_permission_request() {
    let options = SimOptions {
        ask: Some(AgentAsk::permission(&SessionId::new("sess-sim"))),
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    client.on_permission_request(answering(None, seen));

    client.prompt(&session, "run the tests").await.unwrap();

    assert_eq!(
        agent.answers()[0].result,
        Ok(json!({ "outcome": { "outcome": "cancelled" } })),
    );
    client.shutdown().await;
}

#[tokio::test]
async fn deny_without_a_reject_option_is_cancelled_not_an_allow() {
    // The simulated agent only offers `allow_once`: denying must never pick it.
    let options = SimOptions {
        ask: Some(AgentAsk::permission(&SessionId::new("sess-sim"))),
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    client.on_permission_request(answering(Some(Decision::Deny), seen));

    client.prompt(&session, "run the tests").await.unwrap();

    assert_eq!(
        agent.answers()[0].result,
        Ok(json!({ "outcome": { "outcome": "cancelled" } })),
    );
    client.shutdown().await;
}

#[tokio::test]
async fn a_connection_that_dies_mid_prompt_fails_the_turn() {
    let (client, _agent) = sim::spawn(SimOptions {
        die_on_prompt: true,
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();

    let error = client
        .prompt(&session, "implement")
        .await
        .expect_err("the agent died");

    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("connection") || error.user_message().contains("closed"),
        "{}",
        error.user_message()
    );
    assert!(client.is_closed());
    client.shutdown().await;
}

#[tokio::test]
async fn garbage_mid_prompt_fails_the_turn_and_closes_the_connection() {
    let (client, _agent) = sim::spawn(SimOptions {
        garbage_on_prompt: Some("{\"jsonrpc\":".to_string()),
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = client.new_session(workspace.path()).await.unwrap();

    let error = client
        .prompt(&session, "implement")
        .await
        .expect_err("garbage is fatal");

    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("invalid JSON"),
        "{}",
        error.user_message()
    );
    assert!(client.is_closed());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_replays_history_in_order_and_returns_config_options() {
    let options = SimOptions {
        load_updates: vec![
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "the question" },
            }),
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "checking context" },
            }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "the answer" },
            }),
        ],
        config_options: vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "opus",
            "options": [
                { "value": "sonnet", "name": "Sonnet" },
                { "value": "opus", "name": "Opus" }
            ]
        })],
        ..SimOptions::default()
    };
    let (client, agent) = sim::spawn(options).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let session = SessionId::new("sess-existing");
    let mut events = client.subscribe();

    let response = client
        .load_session_response(&session, workspace.path())
        .await
        .expect("the session reopens");
    let model = crate::acp::protocol::model_option(&response.config_options).unwrap();
    assert_eq!(model.current_text(), Some("opus"));

    let updates: Vec<_> = drain(&mut events)
        .into_iter()
        .map(|event| match event {
            AcpEvent::Update(notification) => notification,
            other => panic!("unexpected event: {other:?}"),
        })
        .collect();
    let kinds: Vec<&str> = updates.iter().map(|u| u.update.kind()).collect();
    assert_eq!(
        kinds,
        [
            "user_message_chunk",
            "agent_thought_chunk",
            "agent_message_chunk"
        ]
    );
    assert!(updates.iter().all(|update| update.session_id == session));
    assert_eq!(updates[0].text(), Some("the question"));
    assert_eq!(updates[2].text(), Some("the answer"));

    let params = agent.load_session_params().expect("session/load was sent");
    let expected = std::path::absolute(workspace.path()).unwrap();
    assert_eq!(params["sessionId"], "sess-existing");
    assert_eq!(params["cwd"], expected.to_string_lossy().as_ref());
    assert_eq!(
        params["mcpServers"],
        json!([]),
        "session/load must always carry mcpServers"
    );
    assert!(
        agent.prompt_params().is_none(),
        "loading a session never sends a prompt"
    );
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_with_reconnects_mcp_servers_and_accepts_no_config_options() {
    use crate::acp::{LoadSessionRequest, McpServer};

    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let request = LoadSessionRequest {
        session_id: SessionId::new("sess-existing"),
        cwd: workspace.path().to_string_lossy().into_owned(),
        mcp_servers: vec![McpServer {
            name: "pmp".to_string(),
            command: "/usr/local/bin/pmp".to_string(),
            args: vec!["mcp".to_string()],
            env: Vec::new(),
        }],
    };
    let response = client
        .load_session_response_with(request)
        .await
        .expect("the session reopens");
    assert!(response.config_options.is_empty());

    let params = agent.load_session_params().expect("session/load was sent");
    assert_eq!(params["sessionId"], "sess-existing");
    assert_eq!(params["mcpServers"][0]["name"], "pmp");
    assert_eq!(params["mcpServers"][0]["command"], "/usr/local/bin/pmp");
    assert!(agent.prompt_params().is_none());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_response_accepts_null_config_options() {
    let (client, _agent) = sim::spawn(SimOptions {
        null_config_options: true,
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();
    let response = client
        .load_session_response(&SessionId::new("sess-existing"), workspace.path())
        .await
        .expect("the session reopens");
    assert!(response.config_options.is_empty());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_requires_the_agent_capability_without_falling_back() {
    let (client, agent) = sim::spawn(SimOptions {
        load_session: false,
        ..SimOptions::default()
    })
    .await;
    let initialization = client.initialize().await.unwrap();
    assert!(!initialization.agent_capabilities.load_session);
    let workspace = workspace();

    let error = client
        .load_session_response(&SessionId::new("sess-existing"), workspace.path())
        .await
        .expect_err("the agent cannot load sessions");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(!error.is_retryable());
    assert!(
        error.user_message().contains("loadSession")
            && error.user_message().contains("start a new session"),
        "{}",
        error.user_message()
    );
    assert!(agent.load_session_params().is_none());
    assert!(
        agent.session_params().is_none(),
        "there is no silent fallback to session/new"
    );
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_surfaces_the_agent_error() {
    let (client, agent) = sim::spawn(SimOptions {
        fail_load_session: Some("unknown session sess-existing".to_string()),
        ..SimOptions::default()
    })
    .await;
    client.initialize().await.unwrap();
    let workspace = workspace();

    let error = client
        .load_session_response(&SessionId::new("sess-existing"), workspace.path())
        .await
        .expect_err("the agent rejected the load");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("unknown session"),
        "{}",
        error.user_message()
    );
    assert_eq!(
        agent.load_session_params().unwrap()["sessionId"],
        "sess-existing"
    );
    assert!(agent.prompt_params().is_none());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_rejects_an_empty_session_id_without_contacting_the_agent() {
    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();
    let workspace = workspace();

    for id in ["", "   "] {
        let error = client
            .load_session_response(&SessionId::new(id), workspace.path())
            .await
            .expect_err("an empty session id is rejected");
        assert_eq!(error.code(), ErrorCode::Validation);
    }
    assert!(agent.load_session_params().is_none());
    assert!(agent.prompt_params().is_none());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_rejects_a_working_directory_that_is_not_one() {
    let (client, agent) = sim::spawn(SimOptions::default()).await;
    client.initialize().await.unwrap();

    let error = client
        .load_session_response(
            &SessionId::new("sess-existing"),
            Path::new("/definitely/not/a/pmp/workspace"),
        )
        .await
        .expect_err("the directory does not exist");
    assert_eq!(error.code(), ErrorCode::Validation);
    assert!(agent.load_session_params().is_none());
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_uses_the_prompt_timeout() {
    let (client, _agent) = sim::spawn(SimOptions {
        hang_on_load: true,
        ..SimOptions::default()
    })
    .await;
    let client = client
        .with_request_timeout(Duration::from_secs(5))
        .with_prompt_timeout(Duration::from_millis(40));
    client.initialize().await.unwrap();
    let workspace = workspace();

    let started = Instant::now();
    let error = client
        .load_session_response(&SessionId::new("sess-existing"), workspace.path())
        .await
        .expect_err("the replay deadline fires");
    assert_eq!(error.code(), ErrorCode::AgentFailed);
    assert!(
        error.user_message().contains("timed out after 40ms"),
        "{}",
        error.user_message()
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "session/load must not wait for the short request timeout"
    );
    client.shutdown().await;
}
