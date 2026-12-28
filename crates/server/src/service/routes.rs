use async_trait::async_trait;
use cookie_agent_engine::{EngineError, TailOwner};
use cookie_agent_protocol::CapabilityName;
use cookie_agent_protocol::{
    ApprovalListParams, ApprovalListResult, ApprovalRespondParams, ApprovalRespondResult,
    EventsSubscribeParams, EventsSubscribeResult, McpAuthBeginParams, McpAuthBeginResult,
    McpAuthCancelParams, McpAuthCancelResult, McpAuthCompleteParams, McpAuthCompleteResult,
    McpServerAddParams, McpServerEditParams, McpServerListParams, McpServerListResult,
    McpServerMutationResult, McpServerNameParams, McpServerPersistParams, McpServerReconnectParams,
    McpServerSetEnabledParams, ProviderConnectParams, ProviderConnectResult,
    ProviderDisconnectParams, ProviderDisconnectResult, RunCancelParams, RunCancelResult,
    RunStartParams, RunStartResult, RuntimeSnapshotGetParams, RuntimeSnapshotResult,
    SessionCompactParams, SessionCompactResult, SessionCreateParams, SessionCreateResult,
    SessionForkParams, SessionForkResult, SessionGetParams, SessionGetResult, SessionGoalGetParams,
    SessionGoalGetResult, SessionGoalLifecycleParams, SessionGoalLifecycleResult,
    SessionGoalSetParams, SessionGoalSetResult, SessionListParams, SessionListResult,
    SessionPermissionClearParams, SessionPermissionGetParams, SessionPermissionGetResult,
    SessionPermissionMutationResult, SessionPermissionPreviewParams,
    SessionPermissionPreviewResult, SessionPermissionSetParams,
    SessionPermissionSuggestionsSetParams, SessionRecallInputParams, SessionRecallInputResult,
    SessionRenameParams, SessionRenameResult, SessionResumeParams, SessionResumeResult,
    SessionRevertParams, SessionRevertResult, SessionSetPermissionModeParams,
    SessionSetPermissionModeResult, SessionSubmitInputParams, SessionSubmitInputResult,
    SessionTreeParams, SessionTreeResult, SessionUsageParams, SessionUsageResult, SkillsGetParams,
    SkillsGetResult, SkillsListParams, SkillsListResult, WORKSPACE_USAGE_METHOD,
    WorkspaceUsageParams, WorkspaceUsageResult,
};
use cookie_agent_protocol_transport::{ServerContext, ServerFault, ServerProtocol};

use super::Server;
use crate::rpc::{RpcFault, engine_fault};

type Result<T> = std::result::Result<T, ServerFault>;

#[async_trait]
impl ServerProtocol for Server {
    async fn connected(&self, context: ServerContext) {
        self.start_runtime_notifications(context.clone());
        self.start_onboarding_notifications(context.clone());
        self.start_provider_auth_notifications(context.clone());
        self.start_session_change_notifications(context.clone());
        self.start_mcp_change_notifications(context.clone());
        self.start_runtime_instance_notifications(context.clone());
        self.start_plugin_notifications(context.clone());
        self.start_machine_notifications(context.clone());
        self.start_memory_notifications(context.clone());
        self.start_project_notifications(context.clone());
        self.start_asset_notifications(context.clone());
        self.start_share_notifications(context.clone());
        self.start_update_notifications(context.clone());
        self.start_star_notifications(context.clone());
        self.start_cron_notifications(context.clone());
        self.start_webhook_notifications(context.clone());
        self.start_forward_notifications(context.clone());
        self.start_files_op_notifications(context.clone());
        self.start_push_notifications(context.clone());
        self.start_background_notifications(context.clone());
        self.start_upload_cleanup(&context);
        self.start_engine_event_notifications(context);
    }

    fn status(&self) -> Option<tokio::sync::watch::Receiver<cookie_agent_protocol::DaemonStatus>> {
        Some(
            self.guest_status
                .clone()
                .unwrap_or_else(|| self.engine.status_board().subscribe()),
        )
    }

    fn engine_version(&self) -> String {
        cookie_agent_engine::release::version().to_owned()
    }

    fn page_url(&self) -> Option<String> {
        self.engine.page_url()
    }

    fn share_url(&self) -> Option<String> {
        self.engine.share_base()
    }

    fn default_permission_mode(&self) -> Option<cookie_agent_protocol::PermissionMode> {
        Some(self.engine.default_permission_mode())
    }

    fn store_id(&self) -> Option<String> {
        self.shared.store_id.get().cloned()
    }

    fn web_build(&self) -> Option<String> {
        cookie_agent_web_assets::build().map(str::to_owned)
    }

    fn page_ticket(&self) -> Option<String> {
        self.shared
            .page_ticket
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn create_session(&self, params: SessionCreateParams) -> Result<SessionCreateResult> {
        let runtimes = cookie_agent_engine::SessionRuntimes {
            runtimes: params.runtimes.map(|requests| {
                requests
                    .into_iter()
                    .map(|request| cookie_agent_engine::SessionRuntimeRequest {
                        runtime_id: request.runtime.into_string(),
                        capability: request.capability.map(CapabilityName::into_string),
                        workspace: request.workspace.map(std::path::PathBuf::from),
                    })
                    .collect()
            }),
            global: params.global,
            cwd: params.cwd.map(std::path::PathBuf::from),
        };
        let session = self
            .engine
            .create_session_with_agent_options(
                params.selection,
                params.permission_mode,
                params.permission_rules,
                runtimes,
                params.project,
                params.agent_options,
                params.exposure,
            )
            .await
            .map_err(protocol_fault)?;
        let runtimes = self
            .engine
            .session_runtimes(session.session_id)
            .map_err(protocol_fault)?;
        Ok(SessionCreateResult { session, runtimes })
    }

    async fn list_sessions(&self, params: SessionListParams) -> Result<SessionListResult> {
        let (sessions, older) =
            self.engine
                .list_sessions_in(cookie_agent_engine::session::ListWindow {
                    active_since: params.active_since,
                    before: params.before,
                    archived: params.archived,
                });
        let sessions = sessions
            .into_iter()
            .filter(|session| {
                params
                    .cwd_identity
                    .as_ref()
                    .is_none_or(|cwd| &session.cwd_identity == cwd)
            })
            .filter(|session| {
                params
                    .project
                    .as_ref()
                    .is_none_or(|filter| filter.admits(session.project.as_ref()))
            })
            .collect();
        Ok(SessionListResult { sessions, older })
    }

    async fn get_session(&self, params: SessionGetParams) -> Result<SessionGetResult> {
        // An archived session answers from its tree index, for its
        // Archived page (`docs/site/specs/large-sessions.md` section 3.4).
        if let Some((session, archived)) = self.engine.archived_session(params.session) {
            return Ok(SessionGetResult {
                session,
                runtimes: Vec::new(),
                archived: Some(archived),
            });
        }
        let session = self
            .engine
            .session_meta(params.session)
            .map_err(protocol_fault)?;
        let runtimes = self.attachments_of(&session)?;
        Ok(SessionGetResult {
            session,
            runtimes,
            archived: None,
        })
    }

    async fn get_session_goal(&self, params: SessionGoalGetParams) -> Result<SessionGoalGetResult> {
        self.engine
            .get_session_goal(params)
            .await
            .map_err(protocol_fault)
    }

    async fn set_session_goal(
        &self,
        params: SessionGoalSetParams,
        context: &ServerContext,
    ) -> Result<SessionGoalSetResult> {
        self.engine
            .set_session_goal(params, context.client_origin())
            .await
            .map_err(protocol_fault)
    }

    async fn change_session_goal_lifecycle(
        &self,
        params: SessionGoalLifecycleParams,
        context: &ServerContext,
    ) -> Result<SessionGoalLifecycleResult> {
        self.engine
            .change_session_goal_lifecycle(params, context.client_origin())
            .await
            .map_err(protocol_fault)
    }

    async fn session_usage(&self, params: SessionUsageParams) -> Result<SessionUsageResult> {
        if params.tree {
            // A concurrent load of this tree can make us wait for the full
            // parse, even when another request is doing the work.
            let engine = self.engine.clone();
            tokio::task::spawn_blocking(move || engine.session_tree_usage(params.session))
                .await
                .map_err(|_| ServerFault::from(RpcFault::internal()))?
                .map_err(|error| RpcFault::session_tree_usage(error).into())
        } else {
            self.engine
                .session_usage(params.session)
                .map_err(protocol_fault)
        }
    }

    async fn workspace_usage(&self, params: WorkspaceUsageParams) -> Result<WorkspaceUsageResult> {
        if self.guest_status.is_some() {
            return Err(super::guest::refused(WORKSPACE_USAGE_METHOD));
        }
        if !(1..=30).contains(&params.days) {
            return Err(ServerFault::invalid_params("days must be between 1 and 30"));
        }
        self.engine
            .workspace_usage(params.days)
            .ok_or_else(|| ServerFault::method_not_found(WORKSPACE_USAGE_METHOD))
    }

    async fn session_tree(&self, params: SessionTreeParams) -> Result<SessionTreeResult> {
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || engine.browse_tree(params.session))
            .await
            .map_err(|_| ServerFault::from(RpcFault::internal()))?
            .map(|tree| SessionTreeResult { tree })
            .map_err(protocol_fault)
    }

    async fn resume_session(&self, params: SessionResumeParams) -> Result<SessionResumeResult> {
        let session = self
            .engine
            .resume(params.session)
            .await
            .map_err(protocol_fault)?;
        let runtimes = self
            .engine
            .session_runtimes(params.session)
            .map_err(protocol_fault)?;
        Ok(SessionResumeResult { session, runtimes })
    }

    async fn rename_session(
        &self,
        params: SessionRenameParams,
        context: &ServerContext,
    ) -> Result<SessionRenameResult> {
        self.engine
            .rename_session(params.clone(), context.client_origin())
            .await
            .map_err(|error| rename_fault(&params, error).into())
    }

    async fn set_permission_mode(
        &self,
        params: SessionSetPermissionModeParams,
        context: &ServerContext,
    ) -> Result<SessionSetPermissionModeResult> {
        self.engine
            .set_permission_mode(params.session, params.mode, context.client_origin())
            .await
            .map_err(protocol_fault)?;
        Ok(SessionSetPermissionModeResult {})
    }

    async fn get_session_permissions(
        &self,
        params: SessionPermissionGetParams,
    ) -> Result<SessionPermissionGetResult> {
        // A client refreshes this alongside the first replay. Reading the
        // permission projection may load a cold tree; it must not occupy
        // the async worker delivering that replay.
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || engine.get_session_permissions(params.session))
            .await
            .map_err(|_| ServerFault::from(RpcFault::internal()))?
            .map_err(protocol_fault)
    }

    async fn set_session_permission_suggestions(
        &self,
        params: SessionPermissionSuggestionsSetParams,
        _context: &ServerContext,
    ) -> Result<SessionPermissionGetResult> {
        self.engine
            .set_session_permission_suggestions(params.session, params.suggestions)
            .await
            .map_err(protocol_fault)
    }

    async fn get_session_tools(
        &self,
        params: cookie_agent_protocol::SessionToolsGetParams,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult> {
        self.engine
            .get_session_tools(params.session)
            .map_err(protocol_fault)
    }

    async fn runtime_groups(
        &self,
        params: cookie_agent_protocol::RuntimeGroupsParams,
    ) -> Result<cookie_agent_protocol::RuntimeGroupsResult> {
        self.engine.runtime_groups(params).map_err(protocol_fault)
    }

    async fn set_session_tools(
        &self,
        params: cookie_agent_protocol::SessionToolsSetParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult> {
        self.engine
            .set_session_tools(params.session, params.exposure)
            .await
            .map_err(protocol_fault)
    }

    async fn set_session_permission(
        &self,
        params: SessionPermissionSetParams,
        _context: &ServerContext,
    ) -> Result<SessionPermissionMutationResult> {
        self.engine
            .set_session_permission(
                params.session,
                &params.action,
                params.runtime,
                params.resource,
                params.effect,
            )
            .await
            .map_err(protocol_fault)
    }

    async fn clear_session_permission(
        &self,
        params: SessionPermissionClearParams,
        _context: &ServerContext,
    ) -> Result<SessionPermissionMutationResult> {
        self.engine
            .clear_session_permission(
                params.session,
                &params.action,
                params.runtime,
                &params.resource,
            )
            .await
            .map_err(protocol_fault)
    }

    async fn preview_session_permissions(
        &self,
        params: SessionPermissionPreviewParams,
    ) -> Result<SessionPermissionPreviewResult> {
        self.engine
            .preview_session_permissions(&params.selection, params.rules)
            .await
            .map(|permissions| SessionPermissionPreviewResult { permissions })
            .map_err(protocol_fault)
    }

    async fn list_skills(&self, params: SkillsListParams) -> Result<SkillsListResult> {
        let Some(session_id) = params.session else {
            return Ok(self.engine.list_daemon_skills());
        };
        // The session's skills, like its permissions, are supplemental to
        // first paint and may require a cold projection.
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || engine.list_skills(session_id))
            .await
            .map_err(|_| ServerFault::from(RpcFault::internal()))?
            .map_err(protocol_fault)
    }

    async fn agent_documents(
        &self,
        _params: cookie_agent_protocol::AgentsDocumentsParams,
    ) -> Result<cookie_agent_protocol::AgentsDocumentsResult> {
        use cookie_agent_engine::{AgentDocumentKind as Kind, AgentDocumentOrigin as Origin};
        let documents = self
            .engine
            .agent_documents()
            .await
            .map_err(protocol_fault)?
            .into_iter()
            .map(|entry| cookie_agent_protocol::AgentDocumentInfo {
                id: entry.id,
                preset: entry.preset,
                kind: match entry.kind {
                    Kind::Agent => cookie_agent_protocol::AgentDocumentKind::Agent,
                    Kind::Acp => cookie_agent_protocol::AgentDocumentKind::Acp,
                    Kind::Template => cookie_agent_protocol::AgentDocumentKind::Template,
                },
                origin: match entry.origin {
                    Origin::Official => cookie_agent_protocol::AgentDocumentOrigin::Official,
                    Origin::Customized => cookie_agent_protocol::AgentDocumentOrigin::Customized,
                    Origin::Replaced => cookie_agent_protocol::AgentDocumentOrigin::Replaced,
                    Origin::Own => cookie_agent_protocol::AgentDocumentOrigin::Own,
                    Origin::FollowsTemplate => {
                        cookie_agent_protocol::AgentDocumentOrigin::FollowsTemplate
                    }
                    Origin::Bare => cookie_agent_protocol::AgentDocumentOrigin::Bare,
                },
                inherits: entry.inherits,
                path: entry.path,
                official_version: entry.official_version,
                disabled: entry.disabled,
            })
            .collect();
        Ok(cookie_agent_protocol::AgentsDocumentsResult { documents })
    }

    async fn customize_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult> {
        let path = self
            .engine
            .customize_agent(&params.agent, params.preset.as_deref())
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::AgentDocumentResult { path })
    }

    async fn set_agent_enabled(
        &self,
        params: cookie_agent_protocol::AgentsSetEnabledParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult> {
        let path = self
            .engine
            .set_agent_enabled(&params.agent, params.preset.as_deref(), params.enabled)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::AgentDocumentResult { path })
    }

    async fn reset_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult> {
        let path = self
            .engine
            .reset_agent(&params.agent, params.preset.as_deref())
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::AgentDocumentResult { path })
    }

    async fn replace_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult> {
        let path = self
            .engine
            .replace_agent(&params.agent, params.preset.as_deref())
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::AgentDocumentResult { path })
    }

    async fn resolved_agent(
        &self,
        params: cookie_agent_protocol::AgentsResolvedParams,
    ) -> Result<cookie_agent_protocol::AgentsResolvedResult> {
        let view = self
            .engine
            .resolved_agent(
                params.path.as_deref(),
                params.agent.as_deref(),
                params.preset.as_deref(),
            )
            .await
            .map_err(protocol_fault)?;
        let document = view.document;
        Ok(cookie_agent_protocol::AgentsResolvedResult {
            text: document.text,
            comments: document.comments,
            chain: document.chain,
            own_document: view.own_document,
            keys: document
                .keys
                .into_iter()
                .map(|key| cookie_agent_protocol::AgentResolvedKey {
                    key: key.key,
                    source: key.source,
                    first_line: key.first_line,
                    last_line: key.last_line,
                    replaced: key.replaced,
                })
                .collect(),
            prompt: document
                .prompt
                .map(|prompt| cookie_agent_protocol::AgentResolvedPrompt {
                    source: prompt.source,
                    first_line: prompt.first_line,
                    last_line: prompt.last_line,
                }),
            values: view
                .values
                .into_iter()
                .map(|(name, value)| cookie_agent_protocol::AgentResolvedValue { name, value })
                .collect(),
        })
    }

    async fn update_agents(
        &self,
        _params: cookie_agent_protocol::AgentsUpdateParams,
    ) -> Result<cookie_agent_protocol::AgentsUpdateResult> {
        Ok(update_result(self.engine.refresh_official_agents().await))
    }

    async fn update_skills(
        &self,
        _params: cookie_agent_protocol::SkillsUpdateParams,
    ) -> Result<cookie_agent_protocol::SkillsUpdateResult> {
        let report = self.engine.refresh_official_skills().await;
        Ok(cookie_agent_protocol::SkillsUpdateResult {
            enabled: report.enabled,
            skills: report
                .skills
                .into_iter()
                .map(|(name, version)| cookie_agent_protocol::OfficialSkill { name, version })
                .collect(),
            updated: report.updated,
            removed: report.removed,
            error: report.error,
        })
    }

    async fn get_skill(&self, params: SkillsGetParams) -> Result<SkillsGetResult> {
        self.engine
            .get_skill(params.session, &params.name, &params.args)
            .map_err(protocol_fault)
    }

    async fn compact_session(
        &self,
        params: SessionCompactParams,
        context: &ServerContext,
    ) -> Result<SessionCompactResult> {
        self.engine
            .compact_session_result(
                params.session,
                params.focus.as_ref().map(|focus| focus.as_str()),
                context.client_origin(),
            )
            .await
            .map_err(protocol_fault)
    }

    async fn revert_session(
        &self,
        params: SessionRevertParams,
        context: &ServerContext,
    ) -> Result<SessionRevertResult> {
        self.engine
            .revert_session(
                params.session,
                params.through_seq,
                context.client_origin(),
                Some(params.expected_last_seq),
            )
            .await
            .map_err(protocol_fault)
    }

    async fn delete_session(
        &self,
        params: cookie_agent_protocol::SessionDeleteParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionDeleteResult> {
        self.engine
            .delete_session(params.session, params.expected_last_seq)
            .await
            .map(|deleted| cookie_agent_protocol::SessionDeleteResult { deleted })
            .map_err(protocol_fault)
    }

    async fn archive_session(
        &self,
        params: cookie_agent_protocol::SessionArchiveParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionArchiveResult> {
        self.engine
            .archive_session(params.session)
            .await
            .map(|archived| cookie_agent_protocol::SessionArchiveResult { archived })
            .map_err(protocol_fault)
    }

    async fn unarchive_session(
        &self,
        params: cookie_agent_protocol::SessionUnarchiveParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionUnarchiveResult> {
        self.engine
            .unarchive_session(params.session, cookie_agent_engine::UnarchivedBy::User)
            .await
            .map(|unarchived| cookie_agent_protocol::SessionUnarchiveResult { unarchived })
            .map_err(protocol_fault)
    }

    async fn cancel_compaction(
        &self,
        params: cookie_agent_protocol::SessionCompactCancelParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionCompactCancelResult> {
        Ok(cookie_agent_protocol::SessionCompactCancelResult {
            cancelled: self.engine.cancel_compaction(params.session),
        })
    }

    async fn resume_held_session(
        &self,
        params: cookie_agent_protocol::SessionHeldResumeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionHeldResumeResult> {
        self.engine
            .resume_held_session(params.session, context.client_origin())
            .await
            .map(|resumed| cookie_agent_protocol::SessionHeldResumeResult { resumed })
            .map_err(protocol_fault)
    }

    async fn dismiss_queue_item(
        &self,
        params: cookie_agent_protocol::SessionQueueDismissParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionQueueDismissResult> {
        self.engine
            .dismiss_queue_item(params.session, params.message, context.client_origin())
            .await
            .map(|dismissed| cookie_agent_protocol::SessionQueueDismissResult { dismissed })
            .map_err(protocol_fault)
    }

    async fn read_queue_item(
        &self,
        params: cookie_agent_protocol::SessionQueueReadParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionQueueReadResult> {
        self.engine
            .read_queue_item(params.session, params.message)
            .await
            .map_err(protocol_fault)
    }

    async fn fork_session(
        &self,
        params: SessionForkParams,
        context: &ServerContext,
    ) -> Result<SessionForkResult> {
        self.engine
            .fork_session(
                params.session,
                params.through_seq,
                context.client_origin(),
                Some(params.client_fork_id),
            )
            .await
            .map_err(protocol_fault)
    }

    async fn start_run(
        &self,
        params: RunStartParams,
        context: &ServerContext,
    ) -> Result<RunStartResult> {
        match self
            .engine
            .start_run(params.clone(), context.client_origin())
            .await
        {
            Ok(result) => Ok(result),
            Err(EngineError::RunIdempotencyConflict) => Err(RpcFault::run_idempotency_conflict(
                params.session,
                &params.client_run_id,
            )
            .into()),
            Err(EngineError::SessionRunning(_)) => {
                Err(RpcFault::session_running(params.session, &params.client_run_id).into())
            }
            Err(error) => Err(engine_fault(error).into()),
        }
    }

    async fn submit_input(
        &self,
        params: SessionSubmitInputParams,
        context: &ServerContext,
    ) -> Result<SessionSubmitInputResult> {
        let session_id = params.session;
        let client_run_id = params.client_run_id.clone();
        match self
            .engine
            .submit_input(params, context.client_origin())
            .await
        {
            Ok(result) => Ok(result),
            Err(EngineError::RunIdempotencyConflict) => {
                Err(RpcFault::run_idempotency_conflict(session_id, &client_run_id).into())
            }
            Err(EngineError::SessionRunning(_)) => {
                Err(RpcFault::session_running(session_id, &client_run_id).into())
            }
            Err(error) => Err(engine_fault(error).into()),
        }
    }

    async fn recall_input(
        &self,
        params: SessionRecallInputParams,
        context: &ServerContext,
    ) -> Result<SessionRecallInputResult> {
        self.engine
            .recall_input(params.session, params.seq, context.client_origin())
            .await
            .map_err(protocol_fault)
    }

    async fn cancel_run(
        &self,
        params: RunCancelParams,
        context: &ServerContext,
    ) -> Result<RunCancelResult> {
        self.engine
            .cancel_run(params.run_id, context.client_origin())
            .await
            .map_err(protocol_fault)
    }

    async fn subscribe_events(
        &self,
        params: EventsSubscribeParams,
        context: &ServerContext,
    ) -> Result<EventsSubscribeResult> {
        params.validate().map_err(ServerFault::invalid_params)?;
        // One tail per session per connection: a re-subscribe (a reselected
        // session, a recovery replay) replaces the tail rather than adding a
        // second copy of every live message.
        let owner = Some(TailOwner(context.connection_id()));
        let budget = cookie_agent_protocol::history_window_bytes(params.max_bytes);
        let tail = self.wants_tail(&params, budget);
        let subscribed = match tail {
            true => {
                self.engine
                    .subscribe_tail(params.session, params.view, budget, owner)
                    .await
            }
            false => {
                self.engine
                    .subscribe_page(
                        params.session,
                        params.cursor,
                        params.cursor_timestamp,
                        params.limit,
                        owner,
                    )
                    .await
            }
        };
        let (result, receiver) = match subscribed {
            Ok(subscription) => subscription,
            Err(EngineError::SessionOwnedByAnotherProcess(_)) => {
                // The protocol has no separate snapshot RPC. Return only the replay
                // half of this response and deliberately register no live tail.
                return self
                    .snapshot_subscription(&params, tail, budget)
                    .map_err(protocol_fault);
            }
            Err(error) => return Err(protocol_fault(error)),
        };
        let result = if tail {
            result
        } else {
            count_view_events(&self.engine, forward_view(result, params.view), &params)
                .map_err(protocol_fault)?
        };
        // A non-final page is only history; the final page goes live.
        let Some(receiver) = receiver else {
            return Ok(result);
        };
        context.register_session_subscription(params.session);
        context.forward_session_tail(params.session, receiver);
        self.replay_connection_failures(context, params.session);
        Ok(EventsSubscribeResult {
            live: true,
            ..result
        })
    }

    async fn events_page(
        &self,
        params: cookie_agent_protocol::EventsPageParams,
    ) -> Result<cookie_agent_protocol::EventsPageResult> {
        self.engine.events_page(params).map_err(protocol_fault)
    }

    async fn read_event(
        &self,
        params: cookie_agent_protocol::EventReadParams,
    ) -> Result<cookie_agent_protocol::EventReadResult> {
        self.engine
            .read_event(params.session, params.seq)
            .map(|event| cookie_agent_protocol::EventReadResult { event })
            .map_err(protocol_fault)
    }

    async fn select_model(
        &self,
        params: cookie_agent_protocol::SessionSelectModelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionSelectModelResult> {
        self.engine
            .select_model(params.session, params.selection, context.client_origin())
            .await
            .map(|changed| cookie_agent_protocol::SessionSelectModelResult { changed })
            .map_err(protocol_fault)
    }

    async fn unsubscribe_events(
        &self,
        params: cookie_agent_protocol::EventsUnsubscribeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::EventsUnsubscribeResult> {
        // The forwarder goes first so nothing more for the session reaches
        // the connection, then the engine forgets the tail.
        let forwarded = context.unregister_session_subscription(params.session);
        let tailed = self
            .engine
            .unsubscribe(params.session, TailOwner(context.connection_id()));
        Ok(cookie_agent_protocol::EventsUnsubscribeResult {
            unsubscribed: forwarded || tailed,
        })
    }

    async fn respond_approval(
        &self,
        params: ApprovalRespondParams,
        context: &ServerContext,
    ) -> Result<ApprovalRespondResult> {
        self.engine
            .approval_respond(params.clone(), context.client_origin())
            .await
            .map_err(|error| approval_fault(&params, error).into())
    }

    async fn list_approvals(&self, params: ApprovalListParams) -> Result<ApprovalListResult> {
        Ok(self
            .engine
            .list_approvals(params.session, params.status)
            .map_err(protocol_fault)?)
    }

    async fn respond_elicitation(
        &self,
        params: cookie_agent_protocol::ElicitationRespondParams,
    ) -> Result<cookie_agent_protocol::ElicitationRespondResult> {
        self.engine
            .respond_elicitation(params)
            .await
            .map_err(protocol_fault)
    }

    async fn begin_mcp_auth(&self, params: McpAuthBeginParams) -> Result<McpAuthBeginResult> {
        let authorization_url = self
            .engine
            .begin_mcp_auth(params.server.clone(), params.redirect_uri)
            .await
            .map_err(protocol_fault)?;
        Ok(McpAuthBeginResult {
            server: params.server,
            authorization_url,
        })
    }

    async fn complete_mcp_auth(
        &self,
        params: McpAuthCompleteParams,
    ) -> Result<McpAuthCompleteResult> {
        self.engine
            .complete_mcp_auth(params.server.clone(), params.callback_url)
            .await
            .map_err(protocol_fault)?;
        Ok(McpAuthCompleteResult {
            server: params.server,
        })
    }

    async fn cancel_mcp_auth(&self, params: McpAuthCancelParams) -> Result<McpAuthCancelResult> {
        self.engine
            .cancel_mcp_auth(params.server.clone())
            .await
            .map_err(protocol_fault)?;
        Ok(McpAuthCancelResult {
            server: params.server,
        })
    }

    async fn attach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeAttachParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionRuntimeAttachResult> {
        let attachment = self
            .engine
            .attach_runtime(
                params.session,
                params.runtime.as_str(),
                params.capability.as_ref().map(CapabilityName::as_str),
                params.workspace.map(std::path::PathBuf::from),
                context.client_origin(),
            )
            .await
            .map_err(protocol_fault)?;
        let runtimes = self
            .engine
            .session_runtimes(params.session)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SessionRuntimeAttachResult {
            attachment,
            runtimes,
        })
    }

    async fn detach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeDetachParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionRuntimeDetachResult> {
        self.engine
            .detach_runtime(params.session, params.name, context.client_origin())
            .await
            .map_err(protocol_fault)?;
        let runtimes = self
            .engine
            .session_runtimes(params.session)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SessionRuntimeDetachResult { runtimes })
    }

    async fn list_runtimes(
        &self,
        _params: cookie_agent_protocol::RuntimesListParams,
    ) -> Result<cookie_agent_protocol::RuntimesListResult> {
        Ok(crate::runtimes::runtimes_list(&self.engine))
    }

    async fn list_machines(
        &self,
        _params: cookie_agent_protocol::MachinesListParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        Ok(self.machines_list())
    }

    async fn runtime_token(
        &self,
        _params: cookie_agent_protocol::MachinesRuntimeTokenParams,
    ) -> Result<cookie_agent_protocol::MachinesRuntimeTokenResult> {
        Ok(cookie_agent_protocol::MachinesRuntimeTokenResult {
            token: self
                .shared
                .runtime_token
                .get()
                .map(|token| token.as_str().to_owned()),
        })
    }

    async fn rename_machine(
        &self,
        params: cookie_agent_protocol::MachinesRenameParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .rename_machine(params.machine, params.name)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn assign_machine(
        &self,
        params: cookie_agent_protocol::MachinesAssignParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .assign_machine(params.runtime, params.machine)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn unassign_machine(
        &self,
        params: cookie_agent_protocol::MachinesUnassignParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .unassign_machine(params.runtime)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn merge_machines(
        &self,
        params: cookie_agent_protocol::MachinesMergeParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .merge_machines(params.from, params.into)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn forget_machine(
        &self,
        params: cookie_agent_protocol::MachinesForgetParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .forget_machine(params.machine)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn forget_machine_runtime(
        &self,
        params: cookie_agent_protocol::MachinesForgetRuntimeParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult> {
        self.engine
            .forget_runtime_record(params.runtime)
            .await
            .map_err(protocol_fault)?;
        Ok(self.machines_list())
    }

    async fn list_projects(
        &self,
        _params: cookie_agent_protocol::ProjectsListParams,
    ) -> Result<cookie_agent_protocol::ProjectsListResult> {
        self.engine
            .list_projects()
            .await
            .map(|projects| cookie_agent_protocol::ProjectsListResult { projects })
            .map_err(protocol_fault)
    }

    async fn get_project(
        &self,
        params: cookie_agent_protocol::ProjectGetParams,
    ) -> Result<cookie_agent_protocol::ProjectGetResult> {
        self.engine
            .get_project(params.project)
            .await
            .map_err(protocol_fault)
    }

    async fn create_project(
        &self,
        params: cookie_agent_protocol::ProjectCreateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult> {
        self.engine
            .create_project(params)
            .await
            .map(|project| cookie_agent_protocol::ProjectResult { project })
            .map_err(protocol_fault)
    }

    async fn update_project(
        &self,
        params: cookie_agent_protocol::ProjectUpdateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult> {
        self.engine
            .update_project(params)
            .await
            .map(|project| cookie_agent_protocol::ProjectResult { project })
            .map_err(protocol_fault)
    }

    async fn delete_project(
        &self,
        params: cookie_agent_protocol::ProjectDeleteParams,
    ) -> Result<cookie_agent_protocol::ProjectDeleteResult> {
        self.engine
            .delete_project(params)
            .await
            .map_err(protocol_fault)
    }

    async fn set_session_project(
        &self,
        params: cookie_agent_protocol::SessionProjectSetParams,
    ) -> Result<cookie_agent_protocol::SessionProjectSetResult> {
        self.engine
            .set_session_project(params.session, params.project)
            .await
            .map(|session| cookie_agent_protocol::SessionProjectSetResult { session })
            .map_err(protocol_fault)
    }

    async fn set_session_agent_option(
        &self,
        params: cookie_agent_protocol::SessionAgentOptionSetParams,
    ) -> Result<cookie_agent_protocol::SessionAgentOptionSetResult> {
        self.engine
            .set_session_agent_option(params)
            .await
            .map_err(protocol_fault)
    }

    async fn list_crons(
        &self,
        _params: cookie_agent_protocol::CronsListParams,
    ) -> Result<cookie_agent_protocol::CronsListResult> {
        Ok(self.engine.list_crons())
    }

    async fn create_cron(
        &self,
        params: cookie_agent_protocol::CronCreateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult> {
        self.engine
            .create_cron(params)
            .await
            .map(|job| cookie_agent_protocol::CronJobResult { job })
            .map_err(protocol_fault)
    }

    async fn update_cron(
        &self,
        params: cookie_agent_protocol::CronUpdateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult> {
        self.engine
            .update_cron(params)
            .await
            .map(|job| cookie_agent_protocol::CronJobResult { job })
            .map_err(protocol_fault)
    }

    async fn get_notifications(
        &self,
        _params: cookie_agent_protocol::NotificationsGetParams,
    ) -> Result<cookie_agent_protocol::NotificationsGetResult> {
        self.push
            .get()
            .map_err(|error| RpcFault::push(error).into())
    }

    async fn subscribe_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsSubscribeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::NotificationsSubscribeResult> {
        let subscription = self
            .push
            .subscribe(params)
            .map_err(|error| ServerFault::from(RpcFault::push(error)))?;
        // The connection's device: it is not told of a restart it asks for.
        let connection = context.connection_id();
        if self
            .push
            .note_registered(connection, subscription.id.clone())
        {
            let push = std::sync::Arc::clone(&self.push);
            let shutdown = context.shutdown();
            tokio::spawn(async move {
                shutdown.cancelled().await;
                push.forget_connection(connection);
            });
        }
        Ok(cookie_agent_protocol::NotificationsSubscribeResult { subscription })
    }

    async fn unsubscribe_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsUnsubscribeParams,
    ) -> Result<cookie_agent_protocol::NotificationsUnsubscribeResult> {
        self.push
            .unsubscribe(&params.notification)
            .map(|()| cookie_agent_protocol::NotificationsUnsubscribeResult {})
            .map_err(|error| RpcFault::push(error).into())
    }

    async fn test_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsTestParams,
    ) -> Result<cookie_agent_protocol::NotificationsTestResult> {
        self.push
            .test(&params.notification)
            .await
            .map_err(|error| RpcFault::push(error).into())
    }

    async fn set_session_unread(
        &self,
        params: cookie_agent_protocol::SessionUnreadSetParams,
    ) -> Result<cookie_agent_protocol::SessionUnreadSetResult> {
        Ok(self.engine.set_session_unread(params))
    }

    async fn set_session_pinned(
        &self,
        params: cookie_agent_protocol::SessionPinSetParams,
    ) -> Result<cookie_agent_protocol::SessionPinSetResult> {
        Ok(self.engine.set_session_pinned(params))
    }

    async fn set_client_presence(
        &self,
        params: cookie_agent_protocol::ClientPresenceParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ClientPresenceResult> {
        let connection = context.connection_id();
        if self.push.set_presence(connection, params.session) {
            // The connection's presence ends with it.
            let push = std::sync::Arc::clone(&self.push);
            let shutdown = context.shutdown();
            tokio::spawn(async move {
                shutdown.cancelled().await;
                push.clear_presence(connection);
            });
        }
        Ok(cookie_agent_protocol::ClientPresenceResult {})
    }

    async fn delete_cron(
        &self,
        params: cookie_agent_protocol::CronDeleteParams,
    ) -> Result<cookie_agent_protocol::CronDeleteResult> {
        self.engine
            .delete_cron(params.cron)
            .await
            .map(|()| cookie_agent_protocol::CronDeleteResult {})
            .map_err(protocol_fault)
    }

    async fn run_cron(
        &self,
        params: cookie_agent_protocol::CronRunParams,
    ) -> Result<cookie_agent_protocol::CronRunResult> {
        self.engine
            .run_cron(params.cron)
            .await
            .map_err(protocol_fault)
    }

    async fn list_webhooks(
        &self,
        _params: cookie_agent_protocol::WebhooksListParams,
    ) -> Result<cookie_agent_protocol::WebhooksListResult> {
        Ok(self.engine.list_webhooks())
    }

    async fn list_forwards(
        &self,
        params: cookie_agent_protocol::ForwardsListParams,
    ) -> Result<cookie_agent_protocol::ForwardsListResult> {
        self.engine.list_forwards(params).map_err(protocol_fault)
    }

    async fn create_forward(
        &self,
        params: cookie_agent_protocol::ForwardCreateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult> {
        self.engine.create_forward(params).map_err(protocol_fault)
    }

    async fn update_forward(
        &self,
        params: cookie_agent_protocol::ForwardUpdateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult> {
        self.engine.update_forward(params).map_err(protocol_fault)
    }

    async fn delete_forward(
        &self,
        params: cookie_agent_protocol::ForwardDeleteParams,
    ) -> Result<cookie_agent_protocol::ForwardDeleteResult> {
        self.engine.delete_forward(params).map_err(protocol_fault)
    }

    async fn create_webhook(
        &self,
        params: cookie_agent_protocol::WebhookCreateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult> {
        self.engine
            .create_webhook(params)
            .await
            .map_err(protocol_fault)
    }

    async fn update_webhook(
        &self,
        params: cookie_agent_protocol::WebhookUpdateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult> {
        self.engine
            .update_webhook(params)
            .await
            .map_err(protocol_fault)
    }

    async fn delete_webhook(
        &self,
        params: cookie_agent_protocol::WebhookDeleteParams,
    ) -> Result<cookie_agent_protocol::WebhookDeleteResult> {
        self.engine
            .delete_webhook(params.webhook)
            .await
            .map(|()| cookie_agent_protocol::WebhookDeleteResult {})
            .map_err(protocol_fault)
    }

    async fn rotate_webhook(
        &self,
        params: cookie_agent_protocol::WebhookRotateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult> {
        self.engine
            .rotate_webhook(params.webhook, params.what)
            .await
            .map_err(protocol_fault)
    }

    async fn webhook_secret(
        &self,
        params: cookie_agent_protocol::WebhookSecretParams,
    ) -> Result<cookie_agent_protocol::WebhookSecretResult> {
        self.engine
            .webhook_secret(&params.webhook)
            .map(|secret| cookie_agent_protocol::WebhookSecretResult { secret })
            .map_err(protocol_fault)
    }

    async fn webhook_event(
        &self,
        params: cookie_agent_protocol::WebhookEventParams,
    ) -> Result<cookie_agent_protocol::WebhookEventResult> {
        self.engine
            .webhook_event(params)
            .await
            .map_err(protocol_fault)
    }

    async fn test_webhook(
        &self,
        params: cookie_agent_protocol::WebhookTestParams,
    ) -> Result<cookie_agent_protocol::WebhookTestResult> {
        self.engine
            .test_webhook(params)
            .await
            .map_err(protocol_fault)
    }

    async fn list_assets(
        &self,
        params: cookie_agent_protocol::AssetsListParams,
    ) -> Result<cookie_agent_protocol::AssetsListResult> {
        self.engine
            .list_assets(params)
            .await
            .map_err(protocol_fault)
    }

    async fn search_assets(
        &self,
        params: cookie_agent_protocol::AssetsSearchParams,
    ) -> Result<cookie_agent_protocol::AssetsSearchResult> {
        self.engine
            .search_assets(params)
            .await
            .map_err(protocol_fault)
    }

    async fn decide_attachment(
        &self,
        params: cookie_agent_protocol::AttachmentDecideParams,
    ) -> Result<cookie_agent_protocol::AttachmentDecideResult> {
        self.engine
            .decide_attachment(params)
            .await
            .map_err(protocol_fault)
    }

    async fn save_attachment_asset(
        &self,
        params: cookie_agent_protocol::AttachmentSaveAssetParams,
    ) -> Result<cookie_agent_protocol::AttachmentSaveAssetResult> {
        self.engine
            .save_attachment_asset(params)
            .await
            .map_err(protocol_fault)
    }

    async fn get_asset(
        &self,
        params: cookie_agent_protocol::AssetGetParams,
    ) -> Result<cookie_agent_protocol::AssetGetResult> {
        self.engine.get_asset(params).await.map_err(protocol_fault)
    }

    async fn read_asset(
        &self,
        params: cookie_agent_protocol::AssetReadParams,
    ) -> Result<cookie_agent_protocol::AssetReadResult> {
        self.engine.read_asset(params).await.map_err(protocol_fault)
    }

    async fn asset_manifest(
        &self,
        params: cookie_agent_protocol::AssetManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult> {
        self.engine
            .asset_manifest(params)
            .await
            .map_err(protocol_fault)
    }

    async fn asset_thumbnail(
        &self,
        params: cookie_agent_protocol::AssetThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult> {
        self.engine
            .asset_thumbnail(params)
            .await
            .map_err(protocol_fault)
    }

    async fn rename_asset(
        &self,
        params: cookie_agent_protocol::AssetRenameParams,
    ) -> Result<cookie_agent_protocol::AssetRenameResult> {
        self.engine
            .rename_asset(params)
            .await
            .map_err(protocol_fault)
    }

    async fn delete_asset(
        &self,
        params: cookie_agent_protocol::AssetDeleteParams,
    ) -> Result<cookie_agent_protocol::AssetDeleteResult> {
        self.engine
            .delete_asset(params)
            .await
            .map_err(protocol_fault)
    }

    async fn update_status(
        &self,
        _: cookie_agent_protocol::UpdateStatusParams,
    ) -> Result<cookie_agent_protocol::UpdateStatusResult> {
        Ok(self
            .update
            .get()
            .map(|hook| hook.status.borrow().clone())
            .unwrap_or_default())
    }

    async fn install_update(
        &self,
        params: cookie_agent_protocol::UpdateInstallParams,
    ) -> Result<cookie_agent_protocol::UpdateStatusResult> {
        self.update
            .get()
            .and_then(|hook| (hook.install)(params.tag))
            .ok_or_else(|| ServerFault::invalid_params("That update is no longer available."))
    }

    async fn star_status(
        &self,
        _: cookie_agent_protocol::StarStatusParams,
    ) -> Result<cookie_agent_protocol::StarStatusResult> {
        Ok(self.engine.star_status().await)
    }

    async fn star_answer(
        &self,
        params: cookie_agent_protocol::StarAnswerParams,
    ) -> Result<cookie_agent_protocol::StarAnswerResult> {
        if params.answer == cookie_agent_protocol::StarAnswer::Unknown {
            return Err(ServerFault::invalid_params("unknown star answer"));
        }
        Ok(self.engine.star_answer(params.answer).await)
    }

    async fn list_shares(
        &self,
        params: cookie_agent_protocol::SharesListParams,
    ) -> Result<cookie_agent_protocol::SharesListResult> {
        self.engine
            .list_shares(params)
            .await
            .map_err(protocol_fault)
    }

    async fn create_share(
        &self,
        params: cookie_agent_protocol::ShareCreateParams,
    ) -> Result<cookie_agent_protocol::ShareCreateResult> {
        self.engine
            .create_share(params)
            .await
            .map_err(protocol_fault)
    }

    async fn update_share(
        &self,
        params: cookie_agent_protocol::ShareUpdateParams,
    ) -> Result<cookie_agent_protocol::ShareUpdateResult> {
        self.engine
            .update_share(params)
            .await
            .map_err(protocol_fault)
    }

    async fn revoke_share(
        &self,
        params: cookie_agent_protocol::ShareRevokeParams,
    ) -> Result<cookie_agent_protocol::ShareRevokeResult> {
        self.engine
            .revoke_share(params)
            .await
            .map_err(protocol_fault)
    }

    async fn revoke_all_shares(
        &self,
        params: cookie_agent_protocol::SharesRevokeAllParams,
    ) -> Result<cookie_agent_protocol::SharesRevokeAllResult> {
        self.engine
            .revoke_all_shares(params)
            .await
            .map_err(protocol_fault)
    }

    async fn list_memory(
        &self,
        params: cookie_agent_protocol::MemoryListParams,
    ) -> Result<cookie_agent_protocol::MemoryListResult> {
        self.engine
            .list_memory(params)
            .await
            .map_err(protocol_fault)
    }

    async fn read_memory(
        &self,
        params: cookie_agent_protocol::MemoryReadParams,
    ) -> Result<cookie_agent_protocol::MemoryReadResult> {
        self.engine
            .read_memory(params)
            .await
            .map_err(protocol_fault)
    }

    async fn write_memory(
        &self,
        params: cookie_agent_protocol::MemoryWriteParams,
    ) -> Result<cookie_agent_protocol::MemoryWriteResult> {
        self.engine
            .write_memory(params)
            .await
            .map_err(protocol_fault)
    }

    async fn delete_memory(
        &self,
        params: cookie_agent_protocol::MemoryDeleteParams,
    ) -> Result<cookie_agent_protocol::MemoryDeleteResult> {
        self.engine
            .delete_memory(params)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::MemoryDeleteResult {})
    }

    async fn list_plugins(
        &self,
        _params: cookie_agent_protocol::PluginsListParams,
    ) -> Result<cookie_agent_protocol::PluginsListResult> {
        Ok(cookie_agent_protocol::PluginsListResult {
            plugins: self.engine.plugin_statuses(),
        })
    }

    async fn restart_plugin(
        &self,
        params: cookie_agent_protocol::PluginsRestartParams,
    ) -> Result<cookie_agent_protocol::PluginsRestartResult> {
        self.engine
            .restart_plugin(&params.name)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::PluginsRestartResult {})
    }

    async fn get_plugin_settings(
        &self,
        params: cookie_agent_protocol::PluginsSettingsGetParams,
    ) -> Result<cookie_agent_protocol::PluginsSettingsGetResult> {
        self.engine
            .plugin_settings(&params.name)
            .map_err(protocol_fault)
    }

    async fn set_plugin_settings(
        &self,
        params: cookie_agent_protocol::PluginsSettingsSetParams,
    ) -> Result<cookie_agent_protocol::PluginsSettingsSetResult> {
        self.engine
            .set_plugin_settings(&params.name, params.values)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::PluginsSettingsSetResult {})
    }

    async fn get_config(
        &self,
        _params: cookie_agent_protocol::ConfigGetParams,
    ) -> Result<cookie_agent_protocol::ConfigGetResult> {
        let documents = self
            .engine
            .configuration_documents()
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::ConfigGetResult {
            revision: documents.revision,
            documents: documents
                .documents
                .into_iter()
                .map(|document| cookie_agent_protocol::ConfigDocument {
                    path: document.path.as_str().to_owned(),
                    text: document.text,
                    fingerprint: document.fingerprint,
                })
                .collect(),
            empty_presets: documents.empty_presets,
            status: self.config_status().await,
        })
    }

    async fn apply_config(
        &self,
        params: cookie_agent_protocol::ConfigApplyParams,
    ) -> Result<cookie_agent_protocol::ConfigApplyResult> {
        let changes = params
            .changes
            .into_iter()
            .map(crate::config::change_from_wire)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| ServerFault::from(RpcFault::config_apply(error)))?;
        let revision = self
            .engine
            .apply_config_changes(params.expected_revision, changes)
            .await
            .map_err(|error| ServerFault::from(RpcFault::config_apply(error)))?;
        self.follow_public_listen().await;
        Ok(cookie_agent_protocol::ConfigApplyResult {
            revision,
            status: self.config_status().await,
        })
    }

    async fn reload_config(
        &self,
        _params: cookie_agent_protocol::ConfigReloadParams,
    ) -> Result<cookie_agent_protocol::ConfigReloadResult> {
        // A configuration that fails validation is reported in the status;
        // the daemon keeps running on the applied one.
        match self.engine.reload_configuration().await {
            Ok(_) | Err(cookie_agent_engine::EngineError::Config(_)) => {}
            Err(error) => return Err(protocol_fault(error)),
        }
        self.follow_public_listen().await;
        Ok(cookie_agent_protocol::ConfigReloadResult {
            status: self.config_status().await,
        })
    }

    async fn restart_daemon(
        &self,
        params: cookie_agent_protocol::DaemonRestartParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::DaemonRestartResult> {
        let scheduled = self
            .engine
            .schedule_restart(params.when)
            .map_err(protocol_fault)?;
        self.push.note_restart_requested(context.connection_id());
        Ok(cookie_agent_protocol::DaemonRestartResult {
            scheduled: scheduled.scheduled,
            active_runs: scheduled.active_runs,
            background_calls: scheduled.background_calls,
        })
    }

    async fn get_onboarding(
        &self,
        _params: cookie_agent_protocol::OnboardingGetParams,
    ) -> Result<cookie_agent_protocol::OnboardingStatus> {
        Ok(crate::onboarding::status_to_wire(
            self.engine.onboarding_state(),
        ))
    }

    async fn check_address(
        &self,
        params: cookie_agent_protocol::AddressCheckParams,
    ) -> Result<cookie_agent_protocol::AddressCheckResult> {
        self.run_address_check(params)
            .await
            .map_err(ServerFault::invalid_params)
    }

    async fn check_acp_agent(
        &self,
        params: cookie_agent_protocol::AcpCheckParams,
    ) -> Result<cookie_agent_protocol::AcpCheckResult> {
        Ok(self
            .engine
            .check_acp_agent(&params.runtime, &params.agent)
            .await)
    }

    async fn run_onboarding(
        &self,
        params: cookie_agent_protocol::OnboardingRunParams,
    ) -> Result<cookie_agent_protocol::OnboardingRunResult> {
        let request =
            crate::onboarding::request_from_wire(params).map_err(ServerFault::invalid_params)?;
        let outcome = self
            .engine
            .run_onboarding(request)
            .await
            .map_err(|error| match error {
                // A model value the configuration refuses, as `config.apply`
                // refuses it.
                error @ (cookie_agent_engine::EngineError::ConfigConflict(_)
                | cookie_agent_engine::EngineError::ConfigChangeRefused(_)
                | cookie_agent_engine::EngineError::Config(_)) => {
                    ServerFault::from(RpcFault::config_apply(error))
                }
                error => protocol_fault(error),
            })?;
        Ok(crate::onboarding::outcome_to_wire(outcome))
    }

    async fn list_session_runtimes(
        &self,
        params: cookie_agent_protocol::SessionRuntimesListParams,
    ) -> Result<cookie_agent_protocol::RuntimesListResult> {
        let session = self
            .engine
            .session_meta(params.session)
            .map_err(protocol_fault)?;
        let mut attachments = self.attachments_of(&session)?;
        attachments.extend(session.delegated_attachments);
        Ok(crate::runtimes::session_runtimes_list(
            crate::runtimes::runtimes_list(&self.engine),
            &attachments,
        ))
    }

    async fn reconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesReconnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesReconnectResult> {
        let instance = self
            .engine
            .reconnect_runtime(
                params.runtime.as_str(),
                params.capability.as_ref().map(CapabilityName::as_str),
                params.workspace.map(std::path::PathBuf::from),
            )
            .await
            .map_err(protocol_fault)?;
        let instance = crate::runtimes::instance_info(instance).ok_or_else(|| {
            protocol_fault(cookie_agent_engine::EngineError::Runtime(
                "the runtime instance reported an invalid identity".into(),
            ))
        })?;
        Ok(cookie_agent_protocol::RuntimesReconnectResult { instance })
    }

    async fn connect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult> {
        if params.session.is_some() {
            return Err(protocol_fault(cookie_agent_engine::EngineError::Runtime(
                "`session` names the process `runtime.disconnect` stops; a runtime connects \
                 without one"
                    .into(),
            )));
        }
        self.engine
            .connect_runtime(params.runtime.as_str())
            .await
            .map_err(protocol_fault)?;
        self.connect_result(&params.runtime)
    }

    async fn disconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult> {
        self.engine
            .disconnect_runtime(params.runtime.as_str(), params.session)
            .await
            .map_err(protocol_fault)?;
        self.connect_result(&params.runtime)
    }

    async fn list_runtime_agents(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsListParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult> {
        Ok(cookie_agent_protocol::RuntimesAgentsResult {
            agents: self.engine.runtime_agent_declarations(&params.runtime),
        })
    }

    async fn set_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsSetParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult> {
        self.engine
            .set_runtime_agent(params.runtime, params.agent, params.definition)
            .await
            .map(|agents| cookie_agent_protocol::RuntimesAgentsResult { agents })
            .map_err(protocol_fault)
    }

    async fn remove_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsRemoveParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult> {
        self.engine
            .remove_runtime_agent(params.runtime, params.agent)
            .await
            .map(|agents| cookie_agent_protocol::RuntimesAgentsResult { agents })
            .map_err(protocol_fault)
    }

    async fn rename_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsRenameParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsRenameResult> {
        self.engine
            .rename_runtime_agent(params.runtime, params.agent, params.new_agent)
            .await
            .map(|(agents, moved, stale_templates)| {
                cookie_agent_protocol::RuntimesAgentsRenameResult {
                    agents,
                    moved,
                    stale_templates,
                }
            })
            .map_err(protocol_fault)
    }

    async fn background_tool(
        &self,
        params: cookie_agent_protocol::RunToolBackgroundParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::RunToolBackgroundResult> {
        Ok(cookie_agent_protocol::RunToolBackgroundResult {
            accepted: self.engine.request_detach(params.run_id, params.call_id),
        })
    }

    async fn list_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundListParams,
    ) -> Result<cookie_agent_protocol::SessionBackgroundListResult> {
        Ok(cookie_agent_protocol::SessionBackgroundListResult {
            calls: self.engine.background_calls(params.session),
        })
    }

    async fn stop_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundStopParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionBackgroundStopResult> {
        self.engine
            .stop_background_as_user(params.session, &params.job)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SessionBackgroundStopResult {})
    }

    async fn forget_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundForgetParams,
    ) -> Result<cookie_agent_protocol::SessionBackgroundForgetResult> {
        self.engine
            .forget_agent_command(params.session, &params.job)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SessionBackgroundForgetResult {})
    }

    async fn list_mcp_servers(&self, _: McpServerListParams) -> Result<McpServerListResult> {
        Ok(McpServerListResult {
            servers: self.engine.list_mcp_servers(),
        })
    }

    async fn add_mcp_server(&self, params: McpServerAddParams) -> Result<McpServerMutationResult> {
        match table_runtime(params.runtime) {
            Some(runtime) => {
                self.engine
                    .add_runtime_mcp_server(runtime, params.name, params.definition)
                    .await
            }
            None => {
                self.engine
                    .add_mcp_server(params.name, params.definition)
                    .await
            }
        }
        .map(|server| McpServerMutationResult { server })
        .map_err(protocol_fault)
    }

    async fn edit_mcp_server(
        &self,
        params: McpServerEditParams,
    ) -> Result<McpServerMutationResult> {
        match table_runtime(params.runtime) {
            Some(runtime) => {
                self.engine
                    .edit_runtime_mcp_server(runtime, params.name, params.definition)
                    .await
            }
            None => {
                self.engine
                    .edit_mcp_server(params.name, params.definition)
                    .await
            }
        }
        .map(|server| McpServerMutationResult { server })
        .map_err(protocol_fault)
    }

    async fn remove_mcp_server(
        &self,
        params: McpServerNameParams,
    ) -> Result<McpServerMutationResult> {
        match table_runtime(params.runtime) {
            Some(runtime) => {
                self.engine
                    .remove_runtime_mcp_server(runtime, params.name)
                    .await
            }
            None => self.engine.remove_mcp_server(params.name).await,
        }
        .map(|server| McpServerMutationResult { server })
        .map_err(protocol_fault)
    }

    async fn rename_mcp_server(
        &self,
        params: cookie_agent_protocol::McpServerRenameParams,
    ) -> Result<McpServerMutationResult> {
        self.engine
            .rename_mcp_server(params.runtime, params.name, params.new_name)
            .await
            .map(|server| McpServerMutationResult { server })
            .map_err(protocol_fault)
    }

    async fn set_mcp_server_enabled(
        &self,
        params: McpServerSetEnabledParams,
    ) -> Result<McpServerMutationResult> {
        match table_runtime(params.runtime) {
            Some(runtime) => {
                self.engine
                    .set_runtime_mcp_server_enabled(runtime, params.name, params.enabled)
                    .await
            }
            None => {
                self.engine
                    .set_mcp_server_enabled(params.name, params.enabled)
                    .await
            }
        }
        .map(|server| McpServerMutationResult { server })
        .map_err(protocol_fault)
    }

    async fn reconnect_mcp_server(
        &self,
        params: McpServerReconnectParams,
    ) -> Result<McpServerMutationResult> {
        let runtime_id = params
            .runtime
            .as_ref()
            .map_or(cookie_agent_protocol::RuntimeId::GLOBAL, |id| id.as_str());
        self.engine
            .reconnect_runtime_mcp_server(runtime_id, params.workspace.as_deref(), params.name)
            .await
            .map(|server| McpServerMutationResult { server })
            .map_err(protocol_fault)
    }

    async fn persist_mcp_server(
        &self,
        params: McpServerPersistParams,
    ) -> Result<McpServerMutationResult> {
        self.engine
            .persist_mcp_server(params.name, params.target)
            .await
            .map(|server| McpServerMutationResult { server })
            .map_err(protocol_fault)
    }

    async fn begin_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadBeginParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadBeginResult> {
        let upload_id = self
            .engine
            .begin_upload_of_kind(
                context.connection_id(),
                params.session,
                params.byte_length,
                params.filename,
                params.kind,
            )
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::ArtifactUploadBeginResult {
            upload_id,
            chunk_bytes: cookie_agent_protocol::ARTIFACT_CHUNK_BYTES,
        })
    }

    async fn upload_chunk(
        &self,
        params: cookie_agent_protocol::ArtifactUploadChunkParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadChunkResult> {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD
            .decode(params.data.as_bytes())
            .map_err(|error| ServerFault::invalid_params(format!("data is not base64: {error}")))?;
        self.engine
            .upload_chunk(
                context.connection_id(),
                &params.upload_id,
                params.offset,
                data,
            )
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::ArtifactUploadChunkResult {})
    }

    async fn finish_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadFinishParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadFinishResult> {
        self.engine
            .finish_upload(context.connection_id(), &params.upload_id, &params.sha256)
            .await
            .map_err(protocol_fault)
    }

    async fn begin_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeBeginParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeBeginResult> {
        let transcription_id = self
            .engine
            .begin_transcription(
                context.connection_id(),
                params.byte_length,
                &params.media_type,
                params.session,
            )
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SpeechTranscribeBeginResult {
            transcription_id,
            chunk_bytes: cookie_agent_protocol::ARTIFACT_CHUNK_BYTES,
        })
    }

    async fn transcription_chunk(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeChunkParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeChunkResult> {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD
            .decode(params.data.as_bytes())
            .map_err(|error| ServerFault::invalid_params(format!("data is not base64: {error}")))?;
        self.engine
            .transcription_chunk(
                context.connection_id(),
                &params.transcription_id,
                params.offset,
                &data,
            )
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SpeechTranscribeChunkResult {})
    }

    async fn finish_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeFinishParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeFinishResult> {
        self.engine
            .finish_transcription(
                context.connection_id(),
                &params.transcription_id,
                &params.sha256,
            )
            .await
            .map_err(protocol_fault)
    }

    async fn cancel_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeCancelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeCancelResult> {
        self.engine
            .cancel_transcription(context.connection_id(), &params.transcription_id)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::SpeechTranscribeCancelResult {})
    }

    async fn cancel_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadCancelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadCancelResult> {
        self.engine
            .cancel_upload(context.connection_id(), &params.upload_id)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::ArtifactUploadCancelResult {})
    }

    async fn read_artifact(
        &self,
        params: cookie_agent_protocol::ArtifactReadParams,
    ) -> Result<cookie_agent_protocol::ArtifactReadResult> {
        use base64::Engine as _;
        let (data, total_bytes, media_type) = self
            .engine
            .read_artifact_range(
                params.session,
                &params.sha256,
                params.path.as_deref(),
                params.offset,
                params.length,
            )
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::ArtifactReadResult {
            data: base64::engine::general_purpose::STANDARD.encode(data),
            total_bytes,
            media_type,
        })
    }

    async fn files_list(
        &self,
        params: cookie_agent_protocol::FilesListParams,
    ) -> Result<cookie_agent_protocol::FilesListResult> {
        self.engine.files_list(params).await.map_err(protocol_fault)
    }

    async fn files_read(
        &self,
        params: cookie_agent_protocol::FilesReadParams,
    ) -> Result<cookie_agent_protocol::FilesReadResult> {
        self.engine.files_read(params).await.map_err(protocol_fault)
    }

    async fn files_urls(
        &self,
        params: cookie_agent_protocol::FilesUrlsParams,
    ) -> Result<cookie_agent_protocol::FilesUrlsResult> {
        let (runtime, home) = self
            .engine
            .files_runtime_id(
                params.machine.as_ref(),
                params.runtime.as_ref(),
                params.session,
            )
            .await
            .map_err(protocol_fault)?;
        // A per-session runtime's process is the session's tree's: its URLs
        // name the session too.
        let reach = super::files_pages::Reach {
            runtime,
            session: params.session.filter(|_| params.runtime.is_some()),
        };
        let Some(token) = self.shared.token.get().cloned() else {
            return Ok(cookie_agent_protocol::FilesUrlsResult {
                urls: vec![None; params.items.len()],
            });
        };
        Ok(cookie_agent_protocol::FilesUrlsResult {
            urls: params
                .items
                .iter()
                .map(|item| super::files_pages::url(token.as_str(), &reach, home.as_deref(), item))
                .collect(),
        })
    }

    async fn files_save_asset(
        &self,
        params: cookie_agent_protocol::FilesSaveAssetParams,
    ) -> Result<cookie_agent_protocol::FilesSaveAssetResult> {
        self.engine
            .files_save_asset(params)
            .await
            .map_err(protocol_fault)
    }

    async fn files_mkdir(
        &self,
        params: cookie_agent_protocol::FilesMkdirParams,
    ) -> Result<cookie_agent_protocol::FilesMkdirResult> {
        self.engine
            .files_mkdir(params)
            .await
            .map_err(protocol_fault)
    }

    async fn files_write(
        &self,
        params: cookie_agent_protocol::FilesWriteParams,
    ) -> Result<cookie_agent_protocol::FilesWriteResult> {
        self.engine
            .files_write(params)
            .await
            .map_err(protocol_fault)
    }

    async fn files_rename(
        &self,
        params: cookie_agent_protocol::FilesRenameParams,
    ) -> Result<cookie_agent_protocol::FilesRenameResult> {
        self.engine
            .files_rename(params)
            .await
            .map_err(protocol_fault)
    }

    async fn files_remove(
        &self,
        params: cookie_agent_protocol::FilesRemoveParams,
    ) -> Result<cookie_agent_protocol::FilesRemoveResult> {
        self.engine
            .files_remove(params)
            .await
            .map_err(protocol_fault)
    }

    async fn files_copy(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpResult> {
        self.engine
            .files_copy(params, false)
            .await
            .map_err(protocol_fault)
    }

    async fn files_move(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpResult> {
        self.engine
            .files_copy(params, true)
            .await
            .map_err(protocol_fault)
    }

    async fn files_upload_begin(
        &self,
        params: cookie_agent_protocol::FilesUploadBeginParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesUploadBeginResult> {
        let Some(token) = self.shared.token.get().cloned() else {
            return Err(ServerFault::internal());
        };
        let items = u32::try_from(params.items.len()).unwrap_or(u32::MAX);
        let op = self
            .engine
            .files_upload_begin(params, context.connection_id())
            .await
            .map_err(protocol_fault)?;
        let urls = (0..items)
            .map(|item| super::files_pages::upload_url(token.as_str(), &op.op, item))
            .collect();
        Ok(cookie_agent_protocol::FilesUploadBeginResult { op, urls })
    }

    async fn files_upload_chunk(
        &self,
        params: cookie_agent_protocol::FilesUploadChunkParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck> {
        self.engine
            .files_upload_chunk(&params.op, params.item, params.offset, &params.data)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::FilesAck {})
    }

    async fn files_upload_finish(
        &self,
        params: cookie_agent_protocol::FilesUploadFinishParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesUploadItemResult> {
        self.engine
            .files_upload_finish(&params.op, params.item)
            .await
            .map_err(protocol_fault)
    }

    async fn files_op_resolve(
        &self,
        params: cookie_agent_protocol::FilesOpResolveParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck> {
        self.engine
            .files_op_resolve(params)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::FilesAck {})
    }

    async fn files_op_cancel(
        &self,
        params: cookie_agent_protocol::FilesOpRef,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck> {
        self.engine
            .files_op_cancel(&params.op)
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::FilesAck {})
    }

    async fn files_ops(
        &self,
        _params: cookie_agent_protocol::FilesOpsParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpsResult> {
        Ok(self.engine.files_ops())
    }

    async fn content_urls(
        &self,
        params: cookie_agent_protocol::ContentUrlsParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ContentUrlsResult> {
        let Some(token) = self.shared.token.get().cloned() else {
            return Ok(cookie_agent_protocol::ContentUrlsResult {
                urls: vec![None; params.targets.len()],
            });
        };
        let mut urls = Vec::with_capacity(params.targets.len());
        for target in params.targets {
            urls.push(self.content_url(token.as_str(), target).await);
        }
        Ok(cookie_agent_protocol::ContentUrlsResult { urls })
    }

    async fn artifact_manifest(
        &self,
        params: cookie_agent_protocol::ArtifactManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult> {
        let manifest = self
            .engine
            .artifact_manifest(params.session, &params.sha256)
            .await
            .map_err(protocol_fault)?;
        Ok(cookie_agent_protocol::FolderManifestResult::of(
            params.sha256,
            manifest,
        ))
    }
    async fn artifact_thumbnail(
        &self,
        params: cookie_agent_protocol::ArtifactThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult> {
        self.engine
            .artifact_thumbnail(params.session, &params.sha256)
            .await
            .map_err(protocol_fault)
    }

    async fn attachment_delivery(
        &self,
        params: cookie_agent_protocol::AttachmentDeliveryParams,
    ) -> Result<cookie_agent_protocol::AttachmentDeliveryResult> {
        self.engine
            .attachment_delivery(params)
            .await
            .map_err(protocol_fault)
    }

    async fn runtime_snapshot(&self, _: RuntimeSnapshotGetParams) -> Result<RuntimeSnapshotResult> {
        self.engine.runtime_snapshot().map_err(protocol_fault)
    }

    async fn refresh_model_catalog(
        &self,
        _: cookie_agent_protocol::CatalogRefreshParams,
    ) -> Result<cookie_agent_protocol::CatalogRefreshResult> {
        if self.guest_status.is_some() {
            return Err(super::guest::refused(
                cookie_agent_protocol::CATALOG_REFRESH_METHOD,
            ));
        }
        Ok(self.engine.refresh_model_catalog().await)
    }

    async fn connect_provider(
        &self,
        params: ProviderConnectParams,
    ) -> Result<ProviderConnectResult> {
        // Provider connect takes the cross-process store lock; keep the
        // synchronous disk work off the async worker.
        let server = self.clone();
        tokio::task::spawn_blocking(move || Server::connect_provider(&server, params))
            .await
            .map_err(|_| ServerFault::from(RpcFault::internal()))?
            .map_err(Into::into)
    }

    async fn disconnect_provider(
        &self,
        params: ProviderDisconnectParams,
    ) -> Result<ProviderDisconnectResult> {
        // Provider disconnect takes the cross-process store lock; keep the
        // synchronous disk work off the async worker.
        let chatgpt = params.provider_id.as_str() == cookie_agent_models::chatgpt::PROVIDER_ID
            && self.engine.model_manager_chatgpt_enabled();
        let server = self.clone();
        let result: ProviderDisconnectResult =
            tokio::task::spawn_blocking(move || Server::disconnect_provider(&server, params))
                .await
                .map_err(|_| ServerFault::from(RpcFault::internal()))??;
        // The connection is gone; the sign-in's tokens go with it.
        if chatgpt && result.disconnected && !result.replayed {
            self.engine
                .sign_out_chatgpt()
                .await
                .map_err(protocol_fault)?;
        }
        Ok(result)
    }

    async fn begin_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthBeginParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthBeginResult> {
        self.engine
            .begin_provider_auth(params)
            .await
            .map_err(protocol_fault)
    }

    async fn complete_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthCompleteParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCompleteResult> {
        self.engine
            .complete_provider_auth(params)
            .await
            .map_err(protocol_fault)
    }

    async fn cancel_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthCancelParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCancelResult> {
        self.engine
            .cancel_provider_auth(params)
            .map_err(protocol_fault)
    }
}

impl Server {
    /// `session`'s attachments, in attach order. Metadata from before it listed
    /// them holds none.
    fn attachments_of(
        &self,
        session: &cookie_agent_protocol::SessionMeta,
    ) -> Result<Vec<cookie_agent_protocol::RuntimeAttachment>> {
        if session.attachments.is_empty() {
            self.engine
                .session_runtimes(session.session_id)
                .map_err(protocol_fault)
        } else {
            Ok(session.attachments.clone())
        }
    }

    /// The answer of `runtime.connect` and `runtime.disconnect`.
    fn connect_result(
        &self,
        runtime_id: &cookie_agent_protocol::RuntimeId,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult> {
        self.runtime_listing(runtime_id)
            .map(|runtime| cookie_agent_protocol::RuntimesConnectResult { runtime })
            .ok_or_else(|| {
                protocol_fault(EngineError::Runtime(format!(
                    "unknown runtime `{runtime_id}`"
                )))
            })
    }

    /// Drops the connection's uploads in progress once it closes.
    fn start_upload_cleanup(&self, context: &ServerContext) {
        let engine = self.engine.clone();
        let connection = context.connection_id();
        let shutdown = context.shutdown();
        tokio::spawn(async move {
            shutdown.cancelled().await;
            engine.drop_connection_uploads(connection);
            engine.drop_connection_file_uploads(connection);
            engine.drop_connection_transcriptions(connection);
        });
    }
}

/// A forward page in `view`: the display view of its events, keeping the
/// last so the next page, and the live tail, follow on from it.
fn forward_view(
    page: EventsSubscribeResult,
    view: cookie_agent_protocol::EventsView,
) -> EventsSubscribeResult {
    if view.is_full() || page.stale_cursor {
        return page;
    }
    let (events, cut) = cookie_agent_protocol::display_view::display_events(&page.events, true);
    EventsSubscribeResult {
        events,
        cut,
        ..page
    }
}

/// The answer to `agent.update` for a refresh's `report`. The report
/// keeps a template under `_<name>`, which is no agent ID: templates go in
/// fields of their own, by name.
fn update_result(
    report: cookie_agent_engine::OfficialAgentsReport,
) -> cookie_agent_protocol::AgentsUpdateResult {
    let id = |id: &str| cookie_agent_protocol::AgentId::new(id).ok();
    let template = |id: &str| {
        id.strip_prefix('_')
            .and_then(|name| cookie_agent_protocol::AgentId::new(name).ok())
    };
    let (templates, agents): (Vec<_>, Vec<_>) = report
        .agents
        .into_iter()
        .partition(|(agent, _)| agent.starts_with('_'));
    let (updated_templates, updated): (Vec<_>, Vec<_>) = report
        .updated
        .into_iter()
        .partition(|agent| agent.starts_with('_'));
    let (removed_templates, removed): (Vec<_>, Vec<_>) = report
        .removed
        .into_iter()
        .partition(|agent| agent.starts_with('_'));
    cookie_agent_protocol::AgentsUpdateResult {
        enabled: report.enabled,
        agents: agents
            .into_iter()
            .filter_map(|(agent, version)| {
                Some(cookie_agent_protocol::OfficialAgent {
                    id: id(&agent)?,
                    version,
                })
            })
            .collect(),
        updated: updated.iter().filter_map(|agent| id(agent)).collect(),
        removed: removed.iter().filter_map(|agent| id(agent)).collect(),
        error: report.error,
        templates: templates
            .into_iter()
            .filter_map(|(name, version)| {
                Some(cookie_agent_protocol::OfficialTemplate {
                    name: template(&name)?,
                    version,
                })
            })
            .collect(),
        updated_templates: updated_templates
            .iter()
            .filter_map(|name| template(name))
            .collect(),
        removed_templates: removed_templates
            .iter()
            .filter_map(|name| template(name))
            .collect(),
    }
}

/// `page`, the first of a forward history that has more pages, with how
/// many events its view holds in all (`view_events`).
fn count_view_events(
    engine: &cookie_agent_engine::Engine,
    page: EventsSubscribeResult,
    params: &EventsSubscribeParams,
) -> std::result::Result<EventsSubscribeResult, EngineError> {
    if !page.has_more || params.cursor.unwrap_or(0) != 0 {
        return Ok(page);
    }
    let view_events = engine.view_event_count(params.session, params.view)?;
    Ok(EventsSubscribeResult {
        view_events: Some(view_events),
        ..page
    })
}

impl Server {
    /// Whether `event.subscribe` answers `params` as a tail: it asks for one,
    /// or it has a `cursor` with `max_bytes` and the events after the cursor
    /// do not fit the budget (resume or tail).
    fn wants_tail(&self, params: &EventsSubscribeParams, budget: usize) -> bool {
        match params.from {
            Some(cookie_agent_protocol::EventsFrom::Tail) => true,
            None => {
                params.cursor.is_some()
                    && params.max_bytes.is_some()
                    && matches!(
                        self.engine.resume_fit(
                            params.session,
                            params.cursor,
                            params.cursor_timestamp,
                            params.view,
                            budget,
                        ),
                        Ok(cookie_agent_engine::session::ResumeFit::TooLarge)
                    )
            }
        }
    }

    /// The replay half of `event.subscribe`, read from the session's log
    /// alone: no live tail, no ownership.
    fn snapshot_subscription(
        &self,
        params: &EventsSubscribeParams,
        tail: bool,
        budget: usize,
    ) -> std::result::Result<EventsSubscribeResult, EngineError> {
        match tail {
            true => self
                .engine
                .snapshot_tail(params.session, params.view, budget),
            false => self
                .engine
                .snapshot_events(
                    params.session,
                    params.cursor,
                    params.cursor_timestamp,
                    params.limit,
                )
                .map(|page| forward_view(page, params.view))
                .and_then(|page| count_view_events(&self.engine, page, params)),
        }
    }

    /// What `event.subscribe` would answer `params` with, for the push
    /// events route (`docs/site/specs/offline-web-app.md` section 5.2):
    /// resume or tail within [`HISTORY_WINDOW_DEFAULT_BYTES`] with a
    /// `cursor`, a tail without. Registers no live tail. `None` when the
    /// session is archived, deleted, or unreadable.
    pub(crate) fn snapshot_for_push(
        &self,
        params: &EventsSubscribeParams,
    ) -> Option<EventsSubscribeResult> {
        if self.engine.archived_session(params.session).is_some() {
            return None;
        }
        let budget = cookie_agent_protocol::HISTORY_WINDOW_DEFAULT_BYTES as usize;
        let mut params = *params;
        if params.cursor.is_none() {
            params.cursor_timestamp = None;
            params.from = Some(cookie_agent_protocol::EventsFrom::Tail);
        } else {
            params.max_bytes =
                std::num::NonZeroU32::new(cookie_agent_protocol::HISTORY_WINDOW_DEFAULT_BYTES);
        }
        let tail = self.wants_tail(&params, budget);
        self.snapshot_subscription(&params, tail, budget).ok()
    }

    /// Where `target` is served on the `/f/` route, for the user's page;
    /// `None` when it does not resolve.
    async fn content_url(
        &self,
        token: &str,
        target: cookie_agent_protocol::ContentTarget,
    ) -> Option<cookie_agent_protocol::ContentUrl> {
        use cookie_agent_engine::{ContentEntry, ContentStore};
        let (store, sha256, name) = match target {
            cookie_agent_protocol::ContentTarget::Artifact {
                session: session_id,
                sha256,
                name,
            } => {
                self.engine.session_meta(session_id).ok()?;
                (
                    ContentStore::Artifacts(self.engine.root_session_of(session_id)),
                    sha256,
                    name,
                )
            }
            cookie_agent_protocol::ContentTarget::Asset { store, asset } => {
                let asset = self
                    .engine
                    .get_asset(cookie_agent_protocol::AssetGetParams {
                        store: store.clone(),
                        asset,
                    })
                    .await
                    .ok()?
                    .asset;
                let name = asset.filename.clone().unwrap_or(asset.title.clone());
                (ContentStore::Assets(store), asset.sha256, Some(name))
            }
        };
        let entry = self
            .engine
            .content_entry(store.clone(), sha256.clone())
            .await
            .ok()??;
        let main = match &entry {
            ContentEntry::Folder(manifest) => Some(manifest.main.clone()),
            ContentEntry::File(_) => None,
        };
        let path = super::content_pages::content_path(
            token,
            &store,
            &sha256,
            main.is_some(),
            name.as_deref().unwrap_or("file"),
        );
        Some(cookie_agent_protocol::ContentUrl { path, sha256, main })
    }
}

fn protocol_fault(error: EngineError) -> ServerFault {
    engine_fault(error).into()
}

fn rename_fault(request: &SessionRenameParams, error: EngineError) -> RpcFault {
    RpcFault::rename(request, error)
}

fn approval_fault(request: &ApprovalRespondParams, error: EngineError) -> RpcFault {
    RpcFault::approval(request, error)
}

/// The runtime whose `[runtimes.<id>]` table an `mcp.server.*` mutation
/// edits; `None` for `global`'s top-level servers.
fn table_runtime(
    runtime_id: Option<cookie_agent_protocol::RuntimeId>,
) -> Option<cookie_agent_protocol::RuntimeId> {
    runtime_id.filter(|runtime| runtime.as_str() != cookie_agent_protocol::RuntimeId::GLOBAL)
}

#[cfg(test)]
mod tests {
    use super::update_result;

    #[test]
    fn an_update_lists_templates_apart_by_name() {
        let report = cookie_agent_engine::OfficialAgentsReport {
            enabled: true,
            agents: [("primary", "4"), ("_acp", "3")]
                .into_iter()
                .map(|(id, version)| (id.to_owned(), version.to_owned()))
                .collect(),
            updated: vec!["_acp".into()],
            removed: vec!["explore".into(), "_old".into()],
            ..Default::default()
        };
        let result = update_result(report);
        let names = |ids: &[cookie_agent_protocol::AgentId]| {
            ids.iter().map(ToString::to_string).collect::<Vec<_>>()
        };
        assert_eq!(
            result
                .agents
                .iter()
                .map(|agent| (agent.id.to_string(), agent.version.as_str()))
                .collect::<Vec<_>>(),
            [("primary".to_owned(), "4")]
        );
        assert_eq!(
            result
                .templates
                .iter()
                .map(|template| (template.name.to_string(), template.version.as_str()))
                .collect::<Vec<_>>(),
            [("acp".to_owned(), "3")]
        );
        assert!(result.updated.is_empty());
        assert_eq!(names(&result.updated_templates), ["acp"]);
        assert_eq!(names(&result.removed), ["explore"]);
        assert_eq!(names(&result.removed_templates), ["old"]);
    }
}
