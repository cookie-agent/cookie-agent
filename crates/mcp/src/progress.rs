//! Route MCP progress at the transport boundary. rmcp chooses the wire
//! token as it sends a request, and dispatches notification handlers in
//! separate tasks. Registering and routing here keeps immediate updates and
//! their wire order, including updates immediately before the reply.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};

use cookie_agent_protocol::{DisplayDelta, SafeDisplayText, ToolCallId};
use cookie_agent_runtime_api::{ProgressSink, ToolError, ToolProgress};
use rmcp::model::{
    ClientRequest, GetMeta, JsonRpcMessage, ProgressNotificationParam, ProgressToken, RequestId,
    ServerNotification,
};
use rmcp::service::{RoleClient, RxJsonRpcMessage, TxJsonRpcMessage};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// Keep an ordered prefix when the sink cannot keep up. Once the queue
// overflows, stop accepting appends and signal the forwarder to mark the gap.
const PROGRESS_QUEUE_CAPACITY: usize = 64;

#[derive(Default)]
pub(super) struct ConnectionProgress(Mutex<Routes>);

#[derive(Default)]
struct Routes {
    by_request: HashMap<RequestId, ProgressToken>,
    by_token: HashMap<ProgressToken, ProgressQueue>,
}

#[derive(Clone)]
struct ProgressQueue {
    sender: mpsc::Sender<String>,
    overflow: CancellationToken,
}

pub(super) struct CallProgress {
    queue: ProgressQueue,
    binding: OnceLock<(Weak<ConnectionProgress>, RequestId)>,
}

impl CallProgress {
    pub(super) fn channel() -> (Arc<Self>, mpsc::Receiver<String>, CancellationToken) {
        let (sender, receiver) = mpsc::channel(PROGRESS_QUEUE_CAPACITY);
        let overflow = CancellationToken::new();
        let registration = Arc::new(Self {
            queue: ProgressQueue {
                sender,
                overflow: overflow.clone(),
            },
            binding: OnceLock::new(),
        });
        (registration, receiver, overflow)
    }
}

impl Drop for CallProgress {
    fn drop(&mut self) {
        if let Some((routes, request_id)) = self.binding.get()
            && let Some(routes) = routes.upgrade()
        {
            routes.finish(request_id);
        }
    }
}

impl ConnectionProgress {
    pub(super) fn sending(self: &Arc<Self>, message: &TxJsonRpcMessage<RoleClient>) {
        let JsonRpcMessage::Request(request) = message else {
            return;
        };
        let ClientRequest::CallToolRequest(call) = &request.request else {
            return;
        };
        let Some(registration) = call
            .extensions
            .get::<Weak<CallProgress>>()
            .and_then(Weak::upgrade)
        else {
            return;
        };
        let Some(token) = request.request.get_meta().get_progress_token() else {
            return;
        };
        if registration
            .binding
            .set((Arc::downgrade(self), request.id.clone()))
            .is_ok()
        {
            let mut routes = self.0.lock().unwrap_or_else(|p| p.into_inner());
            routes.by_request.insert(request.id.clone(), token.clone());
            routes.by_token.insert(token, registration.queue.clone());
        }
    }

    pub(super) fn received(&self, message: &RxJsonRpcMessage<RoleClient>) {
        match message {
            JsonRpcMessage::Notification(message) => {
                if let ServerNotification::ProgressNotification(progress) = &message.notification {
                    self.deliver(&progress.params);
                }
            }
            JsonRpcMessage::Response(response) => self.finish(&response.id),
            JsonRpcMessage::Error(error) => {
                if let Some(id) = &error.id {
                    self.finish(id);
                }
            }
            _ => {}
        }
    }

    fn deliver(&self, params: &ProgressNotificationParam) {
        let routes = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let Some(queue) = routes.by_token.get(&params.progress_token) else {
            return;
        };
        if queue.overflow.is_cancelled() {
            return;
        }
        let message = match params.message.as_ref() {
            // ProgressSink would reject this update; don't buffer it.
            Some(message) if message.len() > SafeDisplayText::MAX_BYTES => return,
            Some(message) => message.clone(),
            None => match params.total {
                Some(total) => format!("MCP progress: {} / {total}", params.progress),
                None => format!("MCP progress: {}", params.progress),
            },
        };
        if let Err(mpsc::error::TrySendError::Full(_)) = queue.sender.try_send(message) {
            queue.overflow.cancel();
        }
    }

    fn finish(&self, request_id: &RequestId) {
        let mut routes = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(token) = routes.by_request.remove(request_id) {
            routes.by_token.remove(&token);
        }
    }
}

pub(super) async fn forward(
    mut updates: mpsc::Receiver<String>,
    overflow: &CancellationToken,
    call_id: ToolCallId,
    sink: &ProgressSink,
) {
    loop {
        let next = tokio::select! {
            biased;
            () = overflow.cancelled(), if !updates.is_closed() => {
                updates.close();
                updates.recv().await
            }
            message = updates.recv() => message,
        };
        let Some(message) = next else { break };
        if matches!(
            send(sink, call_id, message).await,
            Err(ToolError::ProgressSinkClosed)
        ) {
            return;
        }
    }
    if overflow.is_cancelled() {
        let _ = send(sink, call_id, "[Further MCP progress omitted]".into()).await;
    }
}

async fn send(
    sink: &ProgressSink,
    tool_call_id: ToolCallId,
    message: String,
) -> Result<(), ToolError> {
    let display = Some(DisplayDelta::Append {
        index: 0,
        text: super::safe_title(&message).to_string(),
        stream: None,
    });
    sink.send(ToolProgress {
        output: Vec::new(),
        tool_call_id,
        message,
        display,
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolRequest, CallToolRequestParams, NumberOrString};

    fn request(
        registration: &Arc<CallProgress>,
        token: ProgressToken,
    ) -> TxJsonRpcMessage<RoleClient> {
        let mut call = CallToolRequest::new(CallToolRequestParams::new("echo"));
        call.extensions.insert(Arc::downgrade(registration));
        let mut request = ClientRequest::CallToolRequest(call);
        request.get_meta_mut().set_progress_token(token);
        JsonRpcMessage::request(request, RequestId::Number(99))
    }

    #[test]
    fn a_reconnection_can_reuse_tokens_without_routing_to_a_retired_call() {
        let token = ProgressToken(NumberOrString::Number(7));
        let old = Arc::new(ConnectionProgress::default());
        let new = Arc::new(ConnectionProgress::default());
        let (old_call, mut old_rx, _) = CallProgress::channel();
        let (new_call, mut new_rx, _) = CallProgress::channel();
        old.sending(&request(&old_call, token.clone()));
        new.sending(&request(&new_call, token.clone()));

        old.deliver(&ProgressNotificationParam::new(token.clone(), 1.0).with_message("old"));
        new.deliver(&ProgressNotificationParam::new(
            ProgressToken(NumberOrString::String("7".into())),
            1.0,
        ));
        assert_eq!(old_rx.try_recv().unwrap(), "old");
        assert_eq!(new_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty));

        drop(old_call);
        old.deliver(&ProgressNotificationParam::new(token.clone(), 2.0));
        assert_eq!(
            old_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
        new.deliver(&ProgressNotificationParam::new(token, 2.0).with_total(4.0));
        assert_eq!(new_rx.try_recv().unwrap(), "MCP progress: 2 / 4");
    }

    #[test]
    fn a_request_sent_after_its_call_is_dropped_does_not_register() {
        let routes = Arc::new(ConnectionProgress::default());
        let (call, mut rx, _) = CallProgress::channel();
        let queued = request(&call, ProgressToken(NumberOrString::Number(7)));
        drop(call);
        routes.sending(&queued);
        assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
        assert!(routes.0.lock().unwrap().by_request.is_empty());
    }

    #[tokio::test]
    async fn overflow_delivers_an_ordered_prefix_followed_by_an_omission_marker() {
        let routes = Arc::new(ConnectionProgress::default());
        let (call, updates, overflow) = CallProgress::channel();
        let token = ProgressToken(NumberOrString::String("progress".into()));
        routes.sending(&request(&call, token.clone()));
        for step in 0..=PROGRESS_QUEUE_CAPACITY {
            routes.deliver(
                &ProgressNotificationParam::new(token.clone(), step as f64)
                    .with_message(step.to_string()),
            );
        }
        assert!(overflow.is_cancelled());
        let (tx, mut rx) = mpsc::channel(PROGRESS_QUEUE_CAPACITY + 1);
        let call_id = ToolCallId::new_v7();
        forward(updates, &overflow, call_id, &ProgressSink::new(tx)).await;
        for step in 0..PROGRESS_QUEUE_CAPACITY {
            super::super::tests::assert_progress(
                rx.try_recv().unwrap(),
                call_id,
                &step.to_string(),
            );
        }
        super::super::tests::assert_progress(
            rx.try_recv().unwrap(),
            call_id,
            "[Further MCP progress omitted]",
        );
        assert_eq!(
            rx.try_recv().unwrap_err(),
            mpsc::error::TryRecvError::Disconnected
        );
    }
}
