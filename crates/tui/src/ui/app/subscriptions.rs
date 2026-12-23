//! Per-session `event.subscribe` state on the current connection.
//!
//! Every subscribe costs a paged history replay over the wire, a staged
//! rebuild in the view, and a replacement of the connection's live tail, so
//! the view subscribes each session at most once while that subscription is
//! healthy. Opening, reselecting, and watching a session (and each tree
//! refresh) all go through [`App::subscribe_session`], which coalesces into
//! whatever the session already has.
//!
//! The state machine is `cookie_agent_client_state::subscriptions`, shared
//! with the web client; this module sends the requests it returns and feeds
//! their outcomes back. Whether a finished subscription is live depends on
//! ownership, which the view classifies.

use super::*;

use cookie_agent_client_state::subscriptions::{
    SUBSCRIPTION_RETRY_DELAY, Subscribe, SubscriptionState,
};

impl App {
    /// Make sure `session_id` is subscribed on this connection, issuing an
    /// `event.subscribe` only when it has no usable subscription yet.
    pub(in crate::ui) fn subscribe_session(
        &mut self,
        session_id: SessionId,
        intent: SubscribeIntent,
    ) {
        let owned = self.owned_sessions.contains(&session_id);
        if let Some(subscribe) = self.subscriptions.subscribe(session_id, owned, intent) {
            self.send_subscribe(subscribe);
        }
    }

    /// Subscribe `session_id` with a full replay rather than from the view's
    /// cursor. The rebuilt projection replaces the current one when the
    /// replay ends, and output streaming now arrives whole: the view may
    /// have missed deltas while it had no subscription.
    pub(in crate::ui) fn resubscribe_from_scratch(&mut self, session_id: SessionId) {
        let owned = self.owned_sessions.contains(&session_id);
        let subscribe = self.subscriptions.subscribe_from_scratch(session_id, owned);
        self.send_subscribe(subscribe);
    }

    fn send_subscribe(&mut self, subscribe: Subscribe) {
        let Subscribe {
            session_id,
            attempt,
            from_scratch,
        } = subscribe;
        let cursor = if from_scratch {
            None
        } else {
            self.store
                .sessions
                .get(&session_id)
                .map(|state| state.last_seq)
        };
        // A session opens at its newest messages when the daemon can send
        // them first; older history loads as the user scrolls up.
        self.client
            .use_history(cookie_agent_protocol_transport::HistoryReading::Newest);
        let background = self.store.background_mark(session_id);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            // No outer deadline: the client bounds every replay page itself,
            // and a long history can take several pages.
            let outcome = match client.subscribe_events(session_id, cursor).await {
                Ok(()) => {
                    if client.subscription_is_live(session_id).await {
                        SubscriptionOutcome::Live
                    } else {
                        SubscriptionOutcome::Established
                    }
                }
                Err(crate::ClientError::ReplayInProgress) => SubscriptionOutcome::ReplayInProgress,
                Err(error) => {
                    if error.is(&cookie_agent_protocol::errors::SESSION_ARCHIVED) {
                        let _ = updates.send(RpcUpdate::SessionArchivedRefused(session_id));
                    }
                    SubscriptionOutcome::Failed(error.to_string())
                }
            };
            let subscribed = matches!(
                outcome,
                SubscriptionOutcome::Live | SubscriptionOutcome::Established
            );
            let _ = updates.send(RpcUpdate::SubscriptionFinished {
                session_id,
                attempt,
                outcome,
            });
            // Background jobs supplement a replay; they do not establish
            // the subscription or hold up its upgrade from snapshot to live.
            if subscribed && let Ok(listed) = client.list_background(session_id).await {
                let _ = updates.send(RpcUpdate::BackgroundCalls {
                    session_id,
                    mark: background,
                    calls: listed.calls,
                });
            }
        });
    }

    pub(super) fn finish_subscription(
        &mut self,
        session_id: SessionId,
        attempt: u64,
        outcome: SubscriptionOutcome,
    ) {
        let current = matches!(
            self.subscriptions.state(session_id),
            Some(SubscriptionState::Subscribing { attempt: current, .. }) if current == attempt
        );
        if current && let SubscriptionOutcome::Failed(error) = &outcome {
            self.session_errors.record(error);
            if self.selected == Some(session_id) {
                self.show_error(error.clone());
            }
        }
        let owned = self.owned_sessions.contains(&session_id);
        if let Some(subscribe) = self
            .subscriptions
            .finish(session_id, attempt, &outcome, owned)
        {
            self.send_subscribe(subscribe);
        }
    }

    /// A replay of `session_id` ended (already applied to the store).
    pub(super) fn note_replay_end(&mut self, session_id: SessionId) {
        let owned = self.owned_sessions.contains(&session_id);
        if let Some(subscribe) = self.subscriptions.note_replay_end(session_id, owned) {
            self.send_subscribe(subscribe);
        }
    }

    /// Rebuild `session_id` with a full replay: its projection can no longer
    /// be trusted. This is the one deliberate re-subscribe of a session that
    /// is already subscribed.
    pub(in crate::ui) fn recover_session(&mut self, session_id: SessionId) {
        self.client.recover_session(session_id, true);
        let owned = self.owned_sessions.contains(&session_id);
        self.subscriptions.recover(session_id, owned);
    }

    /// The client gave up recovering `session_id` (every subscription when
    /// `None`): the next open or tree refresh subscribes it afresh, and the
    /// viewed one is tried again once the connection had time to settle
    /// ([`Self::retry_subscription`]).
    pub(super) fn note_recovery_failed(&mut self, session_id: Option<SessionId>) {
        let Some(retry) = self
            .subscriptions
            .recovery_failed(session_id, self.selected)
        else {
            return;
        };
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            tokio::time::sleep(SUBSCRIPTION_RETRY_DELAY).await;
            let _ = updates.send(RpcUpdate::RetrySubscription { session_id: retry });
        });
    }

    /// The retry [`Self::note_recovery_failed`] scheduled for `session_id`
    /// is due: subscribe it from scratch if it is still viewed and
    /// unsubscribed. A redial in progress resubscribes it when it lands.
    pub(super) fn retry_subscription(&mut self, session_id: SessionId) {
        if self.reconnecting {
            return;
        }
        let owned = self.owned_sessions.contains(&session_id);
        if let Some(subscribe) = self.subscriptions.retry(session_id, self.selected, owned) {
            self.send_subscribe(subscribe);
        }
    }

    /// Ends this connection's live tail for `session_id` and drops its
    /// projection: reopening it later replays it from the start. A session
    /// with a tail cannot be evicted by the daemon, so a TUI that has browsed
    /// many sessions releases the ones it no longer shows.
    pub(super) fn release_subscription(&mut self, session_id: SessionId) {
        if self.subscriptions.release(session_id) {
            self.send_unsubscribe(session_id);
        }
    }

    fn send_unsubscribe(&mut self, session_id: SessionId) {
        // Its replay from the start lays it out afresh: a rebuilt item can
        // repeat a live one's ID and version with other content.
        if self.store.evict_session(session_id) {
            self.parked_layout_caches
                .retain(|cache| cache.key.is_none_or(|key| key.session_id != session_id));
        }
        let client = self.client.clone();
        self.spawn_rpc(async move {
            // Best effort: a failure leaves a tail the connection's end drops.
            let _ = client.unsubscribe_events(session_id).await;
        });
    }

    /// Whether `session_id` belongs to a recently viewed tree, whose
    /// sessions keep their subscriptions.
    pub(super) fn is_recently_viewed(&self, session_id: SessionId) -> bool {
        self.subscriptions
            .is_recent_tree(self.permission_mode_root(session_id))
    }

    /// Whether `session_id` is a subagent of the viewed tree nothing on
    /// screen reads once its run ended: not the viewed session, not waiting
    /// on background work, and without a warning or error row for the
    /// viewed transcript to splice in. Opening the tree afresh would not
    /// subscribe it, so a long-viewed tree lets it go too.
    pub(super) fn is_unshown_subagent(&self, session_id: SessionId) -> bool {
        let meta = self
            .tree
            .as_ref()
            .and_then(|tree| super::sessions::find_session(tree, session_id));
        self.selected != Some(session_id)
            && meta.is_some_and(|meta| {
                matches!(
                    meta.origin,
                    cookie_agent_protocol::SessionOrigin::Delegated { .. }
                ) && !cookie_agent_client_state::activity::session_waits_on_background_work(meta)
            })
            && self.store.sessions.get(&session_id).is_none_or(|state| {
                !state.transcript.iter().any(|item| {
                    matches!(item, crate::state::TranscriptItem::Event { level, .. }
                        if *level >= crate::state::EventLevel::Warning)
                })
            })
    }

    /// Whether nothing in `session_id` is still owed to this view: no run, and
    /// no pending or queued input whose start or return it must see.
    pub(super) fn is_settled(&self, session_id: SessionId) -> bool {
        self.store
            .sessions
            .get(&session_id)
            .is_none_or(crate::state::SessionState::is_settled)
    }

    /// Drops the oldest runs of a session watched for long
    /// ([`crate::state::StateStore::trim_history`]) where no one reads them:
    /// the viewed session's while the view follows its tail, with no text
    /// selected and nothing searched for, and another root's unless the user
    /// left it scrolled up. A subagent out of view keeps its rows, whose
    /// warnings its parent's transcript may show.
    pub(in crate::ui) fn trim_watched(&mut self, session_id: SessionId) {
        let unread = if self.selected == Some(session_id) {
            self.conversation_scroll.following
                && self.pending_scroll_restore.is_none()
                && self.selection.is_none()
                && self.ux.find.is_none()
        } else {
            self.permission_mode_root(session_id) == session_id
                && !self.parked_scrolls.contains_key(&session_id)
        };
        if unread {
            self.store.trim_history(session_id);
        }
    }

    /// Records `root` as the most recently viewed tree. The tree this pushes
    /// out of the recent set has its settled sessions released; ones still
    /// running are released when their run ends.
    pub(super) fn note_viewed_tree(&mut self, root: SessionId) {
        let mut subscriptions = std::mem::take(&mut self.subscriptions);
        let released = subscriptions.note_viewed_tree(
            root,
            |session_id| self.permission_mode_root(session_id),
            |session_id| self.is_settled(session_id),
        );
        self.subscriptions = subscriptions;
        for session_id in released {
            self.send_unsubscribe(session_id);
        }
    }

    /// The connection closed; nothing is subscribed on it any more.
    pub(super) fn reset_subscriptions(&mut self) {
        self.subscriptions.reset();
    }

    /// Starts redialing the daemon after the connection dropped, when this
    /// TUI has a reconnector. Returns whether a reconnect is under way.
    pub(in crate::ui) fn begin_reconnect(&mut self) -> bool {
        let Some(reconnector) = self.reconnector.clone() else {
            return false;
        };
        self.reconnecting = true;
        self.reconnect_error = None;
        self.note_reconnect_started();
        self.reset_subscriptions();
        // A daemon that went down to restart listens again in moments.
        let for_restart =
            cookie_agent_client_state::subscriptions::restarting(self.restart.status.as_ref());
        let updates = self.rpc_updates_tx.clone();
        let retry = std::sync::Arc::clone(&self.ux.reconnect.retry);
        self.spawn_rpc(async move {
            let mut delays =
                cookie_agent_client_state::subscriptions::RedialDelays::new(for_restart);
            loop {
                // *Retry now* cuts the delay short.
                tokio::select! {
                    () = tokio::time::sleep(delays.next_delay()) => {}
                    () = retry.notified() => {}
                }
                if updates.is_closed() {
                    return;
                }
                let starting = updates.clone();
                let progress: crate::ui::app::StartupProgress =
                    std::sync::Arc::new(move |status| {
                        let _ = starting.send(RpcUpdate::DaemonStarting(status.clone()));
                    });
                match reconnector(progress).await {
                    Ok(client) => {
                        let _ = updates.send(RpcUpdate::Reconnected { client });
                        return;
                    }
                    Err(error) => {
                        let _ = updates.send(RpcUpdate::ReconnectFailed(error.to_string()));
                    }
                }
            }
        });
        true
    }

    /// Adopts the redialed connection and rebuilds what the old one fed:
    /// the viewed session from a full replay (which also brings back output
    /// streaming now), the session list, the runtime, approvals, the
    /// permission mode, and the Agents tree's subscriptions.
    pub(in crate::ui) async fn finish_reconnect(&mut self, client: crate::Client) {
        self.deliveries = client.subscribe_deliveries();
        self.client = client;
        self.reconnecting = false;
        self.reconnect_error = None;
        // The status message came before this connection: an error of a
        // request the old one dropped. What is said from here on is about
        // this one.
        self.status.clear();
        self.reset_presence();
        self.reset_restart_after_reconnect();
        self.reset_subscriptions();
        self.poll_onboarding();
        self.request_runtime_resync();
        // The daemon may be a new process, which owns none of the sessions
        // the last one did: a session it does not own answers
        // `event.subscribe` with a snapshot that no tail keeps current.
        // Each is classified (taken) again, as opening it does.
        self.owned_sessions.clear();
        self.refresh_lists().await;
        if let Some(selected) = self.selected
            && self.archived_page().is_none()
        {
            self.resubscribe_from_scratch(selected);
            // Owned again, the snapshot subscription becomes live.
            if self.resumes_on_open(selected) {
                self.classify_again_background(selected);
            }
            self.refresh_approvals(selected);
            self.refresh_permission_mode_for_session(selected);
        }
        self.refresh_tree_background();
        // What the old connection left unsent or unanswered goes out
        // again, with its key.
        self.resend_outbox();
    }

    #[cfg(test)]
    pub(crate) fn subscription_state_for_test(&self, session_id: SessionId) -> &'static str {
        match self.subscriptions.state(session_id) {
            None => "idle",
            Some(SubscriptionState::Subscribing { .. }) => "subscribing",
            Some(SubscriptionState::Live { owned: true }) => "live",
            Some(SubscriptionState::Live { owned: false }) => "snapshot",
            Some(SubscriptionState::Recovering { .. }) => "recovering",
        }
    }
}
