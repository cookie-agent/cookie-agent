use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;

use super::*;
use crate::runtime::acp::{process::SessionEvent, runner::LiveSession};

const CLAUDE_ADAPTER: &str = "@agentclientprotocol/claude-agent-acp";

async fn running_adapter(name: &str, config: &str) -> (AcpFixture, SessionId, RunId, LiveSession) {
    let acp = acp_fixture_with(&[("ACP_FIXTURE_AGENT_NAME", name)], &[], config).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-wait 120").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    let live = engine.live_session(session).unwrap();
    (acp, session, run, live)
}

fn tool_report(live: &LiveSession, id: &str, status: &str) {
    assert!(
        live.process
            .send_to(
                &live.acp_session_id,
                SessionEvent::Update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": id,
                    "kind": "other",
                    "status": status,
                })),
            )
            .is_ok()
    );
}

fn wakes(engine: &Engine) -> u64 {
    engine
        .inner
        .test_hooks
        .acp_steer_wakes
        .load(Ordering::Acquire)
}

/// Once a wake has been handled, ask the runner to handle another. If it
/// tried to send the queued steer between wakes, the claim hook catches it.
async fn remains_queued(engine: &Engine, session: SessionId, claim: &mut oneshot::Receiver<()>) {
    let before = wakes(engine);
    engine.inner.acp.processes.steering_input(session);
    tokio::select! {
        biased;
        _ = &mut *claim => panic!("the steer tried to claim input before the tool boundary"),
        () = crate::eventually::eventually(Duration::from_secs(30), "another steer wake handled", || {
            wakes(engine) > before
        }) => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_steering_waits_for_every_foreground_tool() {
    let (acp, session, run, live) = running_adapter(CLAUDE_ADAPTER, "").await;
    let engine = acp.engine();
    tool_report(&live, "first", "in_progress");
    tool_report(&live, "second", "pending");
    await_event(engine, session, "the second tool start", |event| {
        matches!(&event.payload, EventPayload::ToolCallStarted { start }
            if start.presentation.title.as_str() == "second")
    })
    .await;

    let (mut claim, release) = engine.install_prompt_before_claim_hook_for_test();
    assert!(
        engine
            .steer(run, "after both calls".into(), origin())
            .await
            .unwrap()
            .accepted
    );
    remains_queued(engine, session, &mut claim).await;
    let first = events(engine, session)
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ToolCallStarted { start }
                if start.presentation.title.as_str() == "first" =>
            {
                Some(start.tool_call_id)
            }
            _ => None,
        })
        .unwrap();
    tool_report(&live, "first", "completed");
    await_event(engine, session, "the first tool finish", |event| {
        matches!(&event.payload, EventPayload::ToolCallTerminated { termination }
            if termination.tool_call_id == first)
    })
    .await;
    remains_queued(engine, session, &mut claim).await;
    assert_eq!(prompts(&acp).len(), 1);

    // ACP v2 can end a tool as cancelled as well as completed or failed.
    tool_report(&live, "second", "cancelled");
    with_watchdog("the steer claims input after the last tool", async {
        claim.await.expect("steer claim");
    })
    .await;
    release.notify_one();
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "steered: after both calls"
    );
    assert_eq!(prompts(&acp).len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_cli_waits_for_a_foreground_tool_by_default() {
    let (acp, session, run, live) = running_adapter("gemini-cli", "").await;
    let engine = acp.engine();
    tool_report(&live, "active tool", "in_progress");
    await_event(engine, session, "the active tool", |event| {
        matches!(&event.payload, EventPayload::ToolCallStarted { start }
            if start.presentation.title.as_str() == "active tool")
    })
    .await;
    let (mut claim, release) = engine.install_prompt_before_claim_hook_for_test();
    assert!(
        engine
            .steer(run, "after tools".into(), origin())
            .await
            .unwrap()
            .accepted
    );
    remains_queued(engine, session, &mut claim).await;
    assert_eq!(prompts(&acp).len(), 1);

    tool_report(&live, "active tool", "completed");
    with_watchdog("Gemini's steer claims input after the tool", async {
        claim.await.expect("steer claim");
    })
    .await;
    release.notify_one();
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "steered: after tools"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_can_be_stopped_with_a_tool_and_steer_still_pending() {
    let (acp, session, run, live) = running_adapter(CLAUDE_ADAPTER, "").await;
    let engine = acp.engine();
    tool_report(&live, "blocked", "in_progress");
    await_event(engine, session, "the blocked tool start", |event| {
        matches!(&event.payload, EventPayload::ToolCallStarted { start }
            if start.presentation.title.as_str() == "blocked")
    })
    .await;
    let (mut claim, _) = engine.install_prompt_before_claim_hook_for_test();
    assert!(
        engine
            .steer(run, "still queued".into(), origin())
            .await
            .unwrap()
            .accepted
    );
    remains_queued(engine, session, &mut claim).await;
    engine.cancel_run(run, origin()).await.unwrap();
    assert!(matches!(
        finished(engine, session, run).await,
        RunOutcome::Cancelled { .. }
    ));
    assert!(
        acp.received_methods()
            .iter()
            .any(|method| method == "session/cancel")
    );
    assert_eq!(prompts(&acp).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_override_can_leave_steering_to_the_adapter_even_with_a_foreground_tool() {
    let (acp, session, run, live) = running_adapter(
        CLAUDE_ADAPTER,
        "[acp.steering]\n'@agentclientprotocol/claude-agent-acp' = 'adapter'\n",
    )
    .await;
    let engine = acp.engine();
    tool_report(&live, "still running", "in_progress");
    await_event(engine, session, "the foreground tool start", |event| {
        matches!(&event.payload, EventPayload::ToolCallStarted { start }
            if start.presentation.title.as_str() == "still running")
    })
    .await;
    engine
        .steer(run, "adapter decides".into(), origin())
        .await
        .unwrap();
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "steered: adapter decides"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_adapter_can_opt_into_waiting_for_the_bridge_to_hand_off_the_reply() {
    let (acp, session, run, live) = running_adapter(
        "example-acp",
        "[acp.steering]\nexample-acp = 'after_tools'\n",
    )
    .await;
    let engine = acp.engine();
    let (reply, finished_tool) = oneshot::channel();
    let (sent, response_sent) = oneshot::channel();
    assert!(
        live.process
            .send_to(
                &live.acp_session_id,
                SessionEvent::BridgeCall {
                    name: "list_agents".into(),
                    reported: "list_agents".into(),
                    arguments: json!({}),
                    call: None,
                    for_subagent: false,
                    reply,
                    response_sent,
                },
            )
            .is_ok()
    );
    with_watchdog("the bridged tool finished executing", async {
        finished_tool.await.expect("tool result");
    })
    .await;

    let (mut claim, release) = engine.install_prompt_before_claim_hook_for_test();
    assert!(
        engine
            .steer(run, "after the reply".into(), origin())
            .await
            .unwrap()
            .accepted
    );
    remains_queued(engine, session, &mut claim).await;
    remains_queued(engine, session, &mut claim).await;
    assert_eq!(prompts(&acp).len(), 1);
    sent.send(()).expect("the runner still waits for the reply");
    with_watchdog("the steer claims input after the bridge reply", async {
        claim.await.expect("steer claim");
    })
    .await;
    release.notify_one();
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "steered: after the reply"
    );
}
