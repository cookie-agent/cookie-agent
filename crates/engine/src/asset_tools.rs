//! The asset tools of the `global` runtime (`docs/site/specs/assets.md`
//! section 5): `asset_write`, `asset_read`, `asset_list`, and
//! `asset_delete`, provider `builtin.assets`, group `assets`. An agent shows
//! an asset with `<attach asset="…"/>` in its reply
//! (`docs/site/specs/message-attachments.md`).
//!
//! Every tool is checked under the `asset` action with what the call does
//! as its resource (`read`, `write`, or `delete`); `asset_write` also checks
//! its file as `read@<runtime>` on the machine it reads it from, as
//! `transfer` checks its source. A session reaches its tree's assets and
//! its project's (the shared store for a session in no project); a handle
//! resolves in the tree's first.
//!
//! Like the cron tools, the provider is built with the `global` runtime,
//! before the engine exists, and holds the engine through a handle bound
//! once the engine is made.

use std::{
    collections::HashSet,
    sync::{Arc, OnceLock, Weak},
};

use async_trait::async_trait;
use cookie_agent_protocol::{
    ASSET_MAX_BYTES, ApprovalResourceSource, Asset, AssetHandle, AssetId, AssetScope, AssetStamp,
    DisplayBlock, Open, PermissionAction, PersistedToolResult as ToolResult,
    PreparedBindingLifetime, RuntimeId, TITLE_MAX_CHARS, ToolHint, human_bytes,
    runtime_protocol::{FsDirection, FsKind, FsPrepareResult, MAX_FS_CHUNK_BYTES},
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, ResourceScope, SessionToolContext, ToolCall, ToolCompletion,
    ToolConcurrency, ToolError, ToolExecutionContext, ToolPreparationContext, ToolProvider,
    ToolResultTruncationPolicy, ToolSpec,
    authoring::{parse_args, prepared_operation, prepared_resource, safe_title, schema},
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{
    Engine,
    cron_tools::{expiry_text, unknown_address},
    runtime::{Inner, assets::SessionAssetStores},
    runtimes::RuntimeClient,
};

/// The provider's ID.
pub(crate) const PROVIDER_ID: &str = "builtin.assets";

pub(crate) const WRITE: &str = "asset_write";
pub(crate) const READ: &str = "asset_read";
pub(crate) const LIST: &str = "asset_list";
pub(crate) const DELETE: &str = "asset_delete";
pub(crate) const SHARE: &str = "share_link";

/// How many assets an unresolved handle's error lists.
const LISTED_ON_ERROR: usize = 20;
/// The most assets `asset_list` lists.
const LIST_MAX: usize = 100;

const WRITE_DESCRIPTION: &str = "Save a file as an asset, a file you give the user, or replace an asset you saved before. The file is read from a machine of this session: `path` resolves as `read` resolves it, against the machine's working directory or under `~`, and `machine` names the machine as the machines block and `list_runtimes` do; omitted, it is the first machine there that takes file transfers, normally the one marked default. Any file up to 25 MiB works, or a folder of up to 200 MiB and 2000 files. Images, SVG, video, and audio are shown as they are, and a Markdown file (`.md`) as a rendered document, for reports and notes. An HTML page is rendered live, with its scripts and network access; to give it images, scripts, or data as separate files, save the folder that holds them and its relative paths will work. A folder shows as its `index.html`, else its `README.md` or `index.md`, else its only file; `main` names another file of it to show. Anything else is offered as a download. Without `asset` this saves a new asset and returns its handle, such as `asset_3f9a1c2e`. With a handle it replaces that asset's content, and every place it was shown updates, so revise something you saved before by its handle rather than saving it again. `scope` is `session` by default: the asset belongs to this conversation and its subagents, and is deleted with it. Use `project` for something to keep after this conversation, which every session of the project can use. Saving does not show the asset: write `<attach asset=\"asset_3f9a1c2e\"/>` in your reply where it should show.";

const READ_DESCRIPTION: &str = "Read an asset's content by its handle, as `read` reads a file: text with `offset` and `limit` in 1-based lines (a negative `offset` counts back from the end), an image as an image when you take images, and anything else as its type and size with an artifact of its bytes that `transfer` copies to a machine. A folder asset lists its files and then reads its main file; `path` reads another file of it.";

const LIST_DESCRIPTION: &str = "List the assets you can use: this conversation's and the project's, newest first, each with its handle, title, type, size, scope, and which session last saved it and when. At most 100 are listed.";

const SHARE_DESCRIPTION: &str = "Make a public link to an asset (`asset`), or to a web forward (`forward`), whose app the link opens, for the user to send to people outside cookie: anyone with the link can open it in a browser, without signing in, until the link expires. Give exactly one of `asset` and `forward`. The link always shows the asset's current content. The user is usually asked to approve the call. `expires_in_hours` is 168 (7 days) by default; 0 or less never ends. Something that already has a live link gets that link back, with its own expiry. Only share what the user asked to share.";

const DELETE_DESCRIPTION: &str = "Delete an asset by its handle. Every place it was shown then says it was deleted, and it cannot be brought back.";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// The file to save: relative to the machine's working directory,
    /// absolute, or under `~`.
    path: String,
    /// Machine to read the file from, by its name in the machines block.
    /// Default: the first machine there that takes file transfers,
    /// normally the one marked default.
    #[serde(default)]
    machine: Option<String>,
    /// The handle of an asset to replace, such as `asset_3f9a1c2e`; omit it
    /// to save a new asset.
    #[serde(default)]
    asset: Option<String>,
    /// A short title, at most 96 characters, shown with the asset; the
    /// file name for a new asset, and the current title when replacing,
    /// when omitted.
    #[serde(default)]
    #[schemars(length(max = TITLE_MAX_CHARS))]
    title: Option<String>,
    /// `session`: this conversation's, deleted with it. `project`: kept in
    /// the project's assets. Only for a new asset.
    #[serde(default)]
    #[schemars(with = "Option<ScopeArg>", extend("default" = "session"))]
    scope: Option<AssetScope>,
    /// For a folder: the file it shows as, by its path in the folder;
    /// `index.html`, then `README.md`, then `index.md`, then its only file
    /// at its top, when omitted.
    #[serde(default)]
    main: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// The asset's handle, such as `asset_3f9a1c2e`.
    asset: String,
    /// For a folder asset: the file to read, by its path in the folder.
    /// Omitted, the folder's files are listed and its main file read.
    #[serde(default)]
    path: Option<String>,
    /// The 1-based line to start at, for text; a negative one counts back from the end, so -50 starts at the 50th line from the end. Defaults to 1.
    #[serde(default)]
    #[schemars(extend("default" = 1))]
    offset: Option<i64>,
    /// The most lines to return, for text; 0 or less returns as many as fit in one page. Defaults to 2000.
    #[serde(default)]
    #[schemars(extend("default" = cookie_agent_runtime_api::text_tools::DEFAULT_LIMIT))]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Only that scope; both when omitted.
    #[serde(default)]
    #[schemars(with = "Option<ScopeArg>")]
    scope: Option<AssetScope>,
}

/// [`AssetScope`] as the tools' schemas list it, without its documentation.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum ScopeArg {
    Session,
    Project,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    /// The asset's handle, such as `asset_3f9a1c2e`.
    asset: String,
}

/// How long a link `share_link` makes lasts, in hours; 0 or less never
/// ends.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq)]
#[serde(transparent)]
struct ShareLifetime(i64);

/// A link's lifetime when the call names none: 7 days.
const DEFAULT_SHARE_HOURS: i64 = 7 * 24;

impl Default for ShareLifetime {
    fn default() -> Self {
        Self(DEFAULT_SHARE_HOURS)
    }
}

impl ShareLifetime {
    fn expiry(self, now: jiff::Timestamp) -> Result<Option<jiff::Timestamp>, ToolError> {
        cookie_agent_protocol::share_expiry(self.0, now)
            .map_err(|_| refused(format!("expires_in_hours {} is too far away", self.0)))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShareArgs {
    /// The asset to share, by its handle, such as `asset_3f9a1c2e`; give
    /// this or `forward`.
    #[serde(default)]
    asset: Option<String>,
    /// The web forward to share, by its handle, such as `fw_3f9a1c2e`; give
    /// this or `asset`.
    #[serde(default)]
    forward: Option<String>,
    /// Hours the link works; 0 or less never ends.
    #[serde(default)]
    #[schemars(extend("default" = DEFAULT_SHARE_HOURS))]
    expires_in_hours: ShareLifetime,
}

fn spec(name: &str, description: &str, parameters: serde_json::Value) -> ToolSpec {
    ToolSpec {
        background: false,
        background_default: false,
        collision: Default::default(),
        output: Default::default(),
        concurrency: if matches!(name, READ | LIST) {
            ToolConcurrency::Parallel
        } else {
            ToolConcurrency::default()
        },
        result_truncation: ToolResultTruncationPolicy::Bounded,
        name: name.into(),
        // `asset_list` comes with the other asset tools and declares no
        // permission of its own (tool naming spec, rule 15).
        permission_name: (name != LIST).then(|| permission_action(name).as_str().to_owned()),
        description: description.into(),
        parameters,
    }
}

/// The asset tools as the `global` runtime publishes them, built once.
pub(crate) fn specs() -> Vec<ToolSpec> {
    static SPECS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    SPECS.get_or_init(build_specs).clone()
}

fn build_specs() -> Vec<ToolSpec> {
    vec![
        spec(WRITE, WRITE_DESCRIPTION, schema::<WriteArgs>()),
        spec(READ, READ_DESCRIPTION, schema::<ReadArgs>()),
        spec(LIST, LIST_DESCRIPTION, schema::<ListArgs>()),
        spec(DELETE, DELETE_DESCRIPTION, schema::<DeleteArgs>()),
        spec(SHARE, SHARE_DESCRIPTION, schema::<ShareArgs>()),
    ]
}

/// The action a tool's calls are checked under: `share` for `share_link`,
/// `asset` for the rest.
fn permission_action(tool: &str) -> PermissionAction {
    if tool == SHARE {
        PermissionAction::SHARE
    } else {
        PermissionAction::ASSET
    }
}

/// The asset tools, for the tool reference.
#[must_use]
pub fn asset_tool_specs() -> Vec<ToolSpec> {
    specs()
}

/// The resource a tool's calls have: what the call does, or for
/// `share_link`, what kind of thing it shares (`asset` or `forward`, from
/// `arguments`).
fn resource(tool: &str, arguments: &serde_json::Value) -> Result<&'static str, ToolError> {
    match tool {
        READ | LIST => Ok("read"),
        WRITE => Ok("write"),
        DELETE => Ok("delete"),
        SHARE
            if arguments
                .get("forward")
                .is_some_and(|value| !value.is_null()) =>
        {
            Ok("forward")
        }
        SHARE => Ok("asset"),
        other => Err(ToolError::execution(format!(
            "the assets provider received another tool, `{other}`"
        ))),
    }
}

fn refused(message: impl Into<String>) -> ToolError {
    ToolError::execution(message.into())
}

/// Checks a title or caption the model wrote: one line of at most `max`
/// characters, with no control characters.
fn check_line(value: &str, what: &str, max: usize) -> Result<(), ToolError> {
    if value.trim().is_empty() {
        return Err(refused(format!("{what} is empty")));
    }
    if value.chars().count() > max {
        return Err(refused(format!("{what} has more than {max} characters")));
    }
    if value.chars().any(char::is_control) {
        return Err(refused(format!(
            "{what} must be one line without control characters"
        )));
    }
    Ok(())
}

/// The asset tools, holding the engine once it is bound.
#[derive(Default)]
pub(crate) struct AssetTools {
    engine: OnceLock<Weak<Inner>>,
}

impl AssetTools {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "assets",
        "Assets: files you give the user, such as charts, diagrams, HTML pages, and reports, shown in the conversation and kept for this session or the project.",
    );

    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Gives the provider its engine. Later calls are ignored.
    pub(crate) fn bind(&self, engine: &Engine) {
        let _ = self.engine.set(Arc::downgrade(&engine.inner));
    }

    fn engine(&self) -> Result<Engine, ToolError> {
        self.engine
            .get()
            .and_then(Weak::upgrade)
            .map(|inner| Engine { inner })
            .ok_or_else(|| ToolError::execution("the engine is gone"))
    }
}

/// Runs `call` on `engine`'s asset stores off the async workers, with the
/// stores `session` reaches.
async fn blocking<T: Send + 'static>(
    engine: &Engine,
    session: cookie_agent_protocol::SessionId,
    call: impl FnOnce(&Engine, &SessionAssetStores) -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    let engine = engine.clone();
    tokio::task::spawn_blocking(move || {
        let stores = engine.session_asset_stores(session);
        call(&engine, &stores)
    })
    .await
    .map_err(|error| refused(format!("the asset request did not finish: {error}")))?
}

fn store_failed(error: crate::assets::AssetError) -> ToolError {
    refused(error.to_string())
}

/// The asset `reference` names among the assets `stores` reach: a handle,
/// or an asset's full ID, the tree's first. A reference that names none
/// fails with the assets listed.
pub(crate) fn resolve(
    engine: &Engine,
    stores: &SessionAssetStores,
    reference: &str,
) -> Result<Asset, ToolError> {
    let reference = reference.trim();
    let assets = engine.session_assets(stores).map_err(store_failed)?;
    let found = match reference.parse::<AssetId>() {
        Ok(id) => assets.iter().find(|asset| asset.id == id),
        Err(_) => assets
            .iter()
            .find(|asset| asset.handle.as_str() == reference),
    };
    if let Some(asset) = found {
        return Ok(asset.clone());
    }
    let mut known = assets;
    known.sort_by_key(|asset| std::cmp::Reverse(asset.updated.at));
    let listed = known
        .iter()
        .take(LISTED_ON_ERROR)
        .map(|asset| format!("- {}", asset.summary()))
        .collect::<Vec<_>>();
    Err(refused(if listed.is_empty() {
        format!("there is no asset {reference:?}: this session has no assets yet")
    } else {
        format!(
            "there is no asset {reference:?}; the assets you can use, newest first:\n{}{}",
            listed.join("\n"),
            if known.len() > LISTED_ON_ERROR {
                format!(
                    "\n({} more; call `asset_list`)",
                    known.len() - LISTED_ON_ERROR
                )
            } else {
                String::new()
            }
        )
    }))
}

/// `asset_3f9a1c2e "Loss curves" (text/html, 48 KB, session scope)`, or
/// for a folder `(folder, 14 files, 3.2 MB, main index.html, session
/// scope)`.
fn scoped_summary(asset: &Asset) -> String {
    format!(
        "{} {:?} ({}, {} scope)",
        asset.handle,
        asset.title,
        kind_and_size(asset),
        asset.store.scope().as_str()
    )
}

/// `text/html, 48 KB`, or `folder, 14 files, 3.2 MB, main index.html`.
fn kind_and_size(asset: &Asset) -> String {
    match &asset.folder {
        Some(folder) => format!(
            "folder, {} files, {}, main {}",
            folder.files,
            human_bytes(folder.bytes),
            folder.main
        ),
        None => format!("{}, {}", asset.media_type, human_bytes(asset.byte_length)),
    }
}

fn text_result(title: &str, output: String, display: Vec<Open<DisplayBlock>>) -> ToolCompletion {
    ToolCompletion::single(ToolResult {
        title: safe_title(title),
        display: if display.is_empty() {
            crate::base_tools::markdown_display(&format!("```text\n{output}\n```"))
        } else {
            display
        },
        output,
        background: None,
        retained_output: None,
        metadata: serde_json::json!({}),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    })
}

/// What a prepared asset call does.
enum AssetCall {
    Write(Box<WriteCall>),
    Read {
        asset: Asset,
        path: Option<String>,
        request: cookie_agent_runtime_api::text_tools::LineRequest,
    },
    /// `visible`: whether the rules let the call see assets at all.
    List {
        scope: Option<AssetScope>,
        visible: bool,
    },
    Delete(Asset),
    Share(Asset, ShareLifetime),
    /// A link to the web forward with this handle.
    ShareForward(String, ShareLifetime),
}

/// A prepared `asset_write`: the file's route on its machine, and where it
/// goes.
struct WriteCall {
    client: RuntimeClient,
    route: u64,
    armed: bool,
    machine: String,
    prepared: FsPrepareResult,
    stores: SessionAssetStores,
    store: cookie_agent_protocol::AssetStore,
    replace: Option<Asset>,
    title: Option<String>,
    /// A folder's main file, as the call named it.
    main: Option<String>,
}

impl Drop for WriteCall {
    /// A route the call never opened is closed on its runtime.
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let route = self.route;
            handle.spawn(async move { client.fs_close(route).await });
        }
    }
}

impl Engine {
    /// The machine `asset_write` reads from when it names none: the
    /// machine of the session's first attachment whose runtime takes
    /// transfers.
    pub(crate) fn default_asset_machine(
        &self,
        session: cookie_agent_protocol::SessionId,
    ) -> Result<String, ToolError> {
        let attachments = self
            .session_runtimes(session)
            .map_err(|error| refused(error.to_string()))?;
        let root = self.root_session_of(session);
        attachments
            .iter()
            .filter(|attachment| attachment.runtime_id.as_str() != RuntimeId::GLOBAL)
            .find(|attachment| {
                self.inner
                    .runtimes
                    .instance(root, attachment)
                    .and_then(|instance| instance.connection())
                    .is_some_and(|connection| connection.client.files())
            })
            .map(|attachment| {
                self.runtime_machine(attachment.runtime_id.as_str())
                    .map_or_else(
                        || attachment.runtime_id.to_string(),
                        |name| name.to_string(),
                    )
            })
            .ok_or_else(|| {
                refused(
                    "this session has no machine to read a file from: attach one with \
                     attach_machine, or name one with `machine`",
                )
            })
    }
}

#[async_trait]
impl ToolProvider for AssetTools {
    fn provider_id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(specs())
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        resource(tool_name, &serde_json::Value::Null)?;
        Ok(match tool_name {
            LIST => None,
            SHARE => Some("share"),
            _ => Some("asset"),
        })
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let resource = resource(name, arguments)?.to_owned();
        Ok(match name {
            LIST => (None, None),
            SHARE => (Some("share"), Some(resource)),
            _ => (Some("asset"), Some(resource)),
        })
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        resource(name, arguments)?;
        let text = |member: &str| arguments.get(member).and_then(serde_json::Value::as_str);
        Ok(match name {
            WRITE => text("path").unwrap_or_default().to_owned(),
            LIST => text("scope").unwrap_or_default().to_owned(),
            _ => text("asset")
                .or_else(|| text("forward"))
                .unwrap_or_default()
                .to_owned(),
        })
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        let text = |member: &str| {
            call.arguments
                .get(member)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let primary = self
            .get_display_argument(&call.name, &call.arguments)
            .unwrap_or_default();
        let title = match call.name.as_str() {
            WRITE => match (text("asset"), text("title")) {
                (Some(asset), _) => format!("Replace asset {asset}"),
                (None, Some(title)) => format!("Save asset {title}"),
                (None, None) => "Save an asset".to_owned(),
            },
            READ => "Read an asset".to_owned(),
            LIST => "List assets".to_owned(),
            DELETE => "Delete an asset".to_owned(),
            SHARE if text("forward").is_some() => "Share a web forward publicly".to_owned(),
            SHARE => "Share an asset publicly".to_owned(),
            _ => return cookie_agent_runtime_api::tool_title_only(&call.name),
        };
        let mut entries = Vec::new();
        for member in ["machine", "asset", "forward", "title", "scope"] {
            if let Some(value) = text(member) {
                entries.push((member, value));
            }
        }
        if let Some(hours) = call
            .arguments
            .get("expires_in_hours")
            .and_then(serde_json::Value::as_i64)
        {
            entries.push(("expires_in_hours", hours.to_string()));
        }
        crate::base_tools::base_presentation(&title, ToolHint::GENERIC, &primary, entries)
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let engine = self.engine()?;
        let label = resource(&call.name, &call.arguments)?;
        let session = ctx.session;
        let (asset_call, path) = match call.name.as_str() {
            WRITE => {
                let args: WriteArgs = parse_args(WRITE, call.arguments.clone())?;
                if let Some(title) = &args.title {
                    check_line(title, "title", TITLE_MAX_CHARS)?;
                }
                if args.asset.is_some() && args.scope.is_some() {
                    return Err(refused(
                        "`scope` is only for a new asset: a replaced asset keeps its scope",
                    ));
                }
                let reference = args.asset.clone();
                let (stores, replace) = blocking(&engine, session, move |engine, stores| {
                    let replace = reference
                        .map(|reference| resolve(engine, stores, &reference))
                        .transpose()?;
                    Ok((stores.clone(), replace))
                })
                .await?;
                let machine = match &args.machine {
                    Some(machine) => machine.clone(),
                    None => engine.default_asset_machine(session)?,
                };
                let endpoint = engine
                    .transfer_endpoint(session, &machine, None)
                    .map_err(refused)?;
                let prepared = endpoint
                    .connection
                    .fs_prepare(&args.path, FsDirection::Read)
                    .await
                    .map_err(refused)?;
                let client = endpoint.connection.client.clone();
                let write = WriteCall {
                    route: prepared.route,
                    armed: true,
                    client,
                    machine: endpoint.machine.clone(),
                    store: match &replace {
                        Some(asset) => asset.store.clone(),
                        None => stores.of(args.scope.unwrap_or_default()).clone(),
                    },
                    stores,
                    replace,
                    title: args.title,
                    main: args.main,
                    prepared,
                };
                // Refused before anyone is asked to approve it.
                match write.prepared.kind {
                    None => {
                        return Err(refused(format!(
                            "{} on {} does not exist",
                            write.prepared.path, write.machine
                        )));
                    }
                    Some(FsKind::File) if write.main.is_some() => {
                        return Err(refused(format!(
                            "{} on {} is a file; `main` is only for a folder",
                            write.prepared.path, write.machine
                        )));
                    }
                    Some(_) => {}
                }
                if let Some(size) = write.prepared.size
                    && size > ASSET_MAX_BYTES
                {
                    return Err(ToolError::resource_limit(format!(
                        "{} holds {}, more than an asset's {}",
                        write.prepared.path,
                        human_bytes(size),
                        human_bytes(ASSET_MAX_BYTES)
                    )));
                }
                let path = (
                    write.prepared.label.clone(),
                    write.prepared.binding.clone(),
                    endpoint.scope,
                );
                (AssetCall::Write(Box::new(write)), Some(path))
            }
            READ => {
                let args: ReadArgs = parse_args(READ, call.arguments.clone())?;
                let request = cookie_agent_runtime_api::text_tools::LineRequest::new(
                    args.offset,
                    args.limit,
                )?;
                let reference = args.asset;
                let asset = blocking(&engine, session, move |engine, stores| {
                    resolve(engine, stores, &reference)
                })
                .await?;
                (
                    AssetCall::Read {
                        asset,
                        path: args.path,
                        request,
                    },
                    None,
                )
            }
            LIST => {
                let args: ListArgs = parse_args(LIST, call.arguments.clone())?;
                // Rules that neither allow nor ask for `read` hide every
                // asset: the list is empty, not refused (rule 17).
                let visible = engine.global_action_visible(
                    session,
                    ctx.run,
                    &PermissionAction::ASSET,
                    "read",
                );
                (
                    AssetCall::List {
                        scope: args.scope,
                        visible,
                    },
                    None,
                )
            }
            DELETE => {
                let args: DeleteArgs = parse_args(DELETE, call.arguments.clone())?;
                let reference = args.asset;
                let asset = blocking(&engine, session, move |engine, stores| {
                    resolve(engine, stores, &reference)
                })
                .await?;
                (AssetCall::Delete(asset), None)
            }
            SHARE => {
                let args: ShareArgs = parse_args(SHARE, call.arguments.clone())?;
                if !engine.shares_enabled() {
                    return Err(refused(
                        "share links are turned off on this daemon ([share] enabled = false)",
                    ));
                }
                match (args.asset, args.forward) {
                    (Some(_), Some(_)) | (None, None) => {
                        return Err(refused(
                            "give exactly one of `asset` (an asset's handle) and `forward` (a web forward's handle)",
                        ));
                    }
                    (None, Some(handle)) => {
                        let forwards = engine.session_forwards(session);
                        if !forwards.iter().any(|forward| {
                            forward.handle == handle
                                && forward.kind == cookie_agent_protocol::ForwardKind::Http
                        }) {
                            return Err(crate::forward_tools::unknown_forward(
                                &engine, &forwards, &handle, true,
                            ));
                        }
                        (AssetCall::ShareForward(handle, args.expires_in_hours), None)
                    }
                    (Some(reference), None) => {
                        let asset = blocking(&engine, session, move |engine, stores| {
                            resolve(engine, stores, &reference)
                        })
                        .await?;
                        (AssetCall::Share(asset, args.expires_in_hours), None)
                    }
                }
            }
            _ => unreachable!("checked by resource"),
        };
        let action = permission_action(&call.name);
        let asset_resource = prepared_resource(
            action.clone(),
            "asset",
            label.as_bytes(),
            label.as_bytes(),
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let executor = Box::new(AssetExecutor {
            engine,
            session,
            call: asset_call,
        });
        let Some((path_label, binding, scope)) = path else {
            let operation = prepared_operation(
                &call.name,
                &call.arguments,
                vec![(action, label)],
                vec![asset_resource],
                &ctx.context_bytes(),
            )?;
            return PreparedTool::new(operation, call.arguments, None, executor)?
                .with_policy_labels(vec![label.to_owned()]);
        };
        // The file is checked as `read` on its machine, and the asset as
        // `asset` on the daemon.
        let path_resource = prepared_resource(
            PermissionAction::READ,
            "path",
            path_label.as_bytes(),
            binding.as_bytes(),
            PreparedBindingLifetime::ProcessLocal,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            &call.name,
            &call.arguments,
            vec![
                (PermissionAction::READ, "read"),
                (PermissionAction::ASSET, label),
            ],
            vec![path_resource, asset_resource],
            &ctx.context_bytes(),
        )?;
        PreparedTool::new(operation, call.arguments, None, executor)?
            .with_policy_labels(vec![path_label, label.to_owned()])?
            .with_resource_scopes(vec![
                scope,
                ResourceScope {
                    runtime: RuntimeId::GLOBAL.to_owned(),
                    ..ResourceScope::default()
                },
            ])
    }
}

struct AssetExecutor {
    engine: Engine,
    session: cookie_agent_protocol::SessionId,
    call: AssetCall,
}

#[async_trait]
impl PreparedExecutor for AssetExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        if context.session != self.session {
            return Err(ToolError::operation_changed("session changed"));
        }
        let engine = self.engine;
        let session = self.session;
        match self.call {
            AssetCall::Write(write) => execute_write(engine, context, *write).await,
            AssetCall::Read {
                asset,
                path,
                request,
            } => execute_read(engine, context, asset, path, request).await,
            AssetCall::List { scope, visible } => {
                let assets = blocking(&engine, session, move |engine, stores| {
                    if !visible {
                        return Ok(Vec::new());
                    }
                    let mut assets = engine.session_assets(stores).map_err(store_failed)?;
                    assets.retain(|asset| scope.is_none_or(|scope| asset.store.scope() == scope));
                    assets.sort_by_key(|asset| std::cmp::Reverse(asset.updated.at));
                    Ok(assets)
                })
                .await?;
                let tree = engine.root_session_of(session);
                let now = jiff::Timestamp::now();
                let mut lines = assets
                    .iter()
                    .take(LIST_MAX)
                    .map(|asset| list_line(&engine, tree, asset, now))
                    .collect::<Vec<_>>();
                if assets.len() > LIST_MAX {
                    lines.push(format!(
                        "({} more; pass `scope` to list one scope)",
                        assets.len() - LIST_MAX
                    ));
                }
                let output = if !visible {
                    "No assets: your permission rules neither allow nor ask for `asset` on `read`, so none are shown.".to_owned()
                } else if lines.is_empty() {
                    "No assets yet.".to_owned()
                } else {
                    lines.join("\n")
                };
                Ok(text_result(
                    &format!(
                        "Listed {} asset{}",
                        assets.len(),
                        if assets.len() == 1 { "" } else { "s" }
                    ),
                    output,
                    Vec::new(),
                ))
            }
            AssetCall::Share(asset, lifetime) => {
                execute_share(engine, &context, asset, lifetime).await
            }
            AssetCall::ShareForward(handle, lifetime) => {
                let now = jiff::Timestamp::now();
                let (share, created) = engine
                    .make_forward_share(
                        handle.clone(),
                        lifetime.expiry(now)?,
                        true,
                        cookie_agent_protocol::ShareCreated {
                            at: now,
                            session: Some(context.session),
                            agent: Some(context.turn_context.agent.clone()),
                        },
                    )
                    .await
                    .map_err(|error| refused(error.to_string()))?;
                let address = share_address(share.url.as_deref(), &share.path);
                let expiry = expiry_text(share.expires_at);
                let output = format!(
                    "{} {handle}: {address} ({expiry}{}). Anyone with the link reaches the app, which may have no login of its own.",
                    if created { "Shared" } else { "Already shared" },
                    if created { "" } else { ", the existing link" }
                );
                Ok(text_result(&format!("Shared {handle}"), output, Vec::new()))
            }
            AssetCall::Delete(asset) => {
                let (store, id) = (asset.store.clone(), asset.id);
                engine
                    .assets_blocking(move |engine, stores| {
                        stores.delete(&store, id)?;
                        engine.forget_shares_of_asset(id);
                        Ok(())
                    })
                    .await
                    .map_err(|error| refused(error.to_string()))?;
                Ok(text_result(
                    &format!("Deleted {}", asset.handle),
                    format!(
                        "Deleted {} {:?}; every place it was shown now says it was deleted.",
                        asset.handle, asset.title
                    ),
                    Vec::new(),
                ))
            }
        }
    }
}

/// Makes `asset`'s link, or returns the live one it has.
async fn execute_share(
    engine: Engine,
    context: &ToolExecutionContext,
    asset: Asset,
    lifetime: ShareLifetime,
) -> Result<ToolCompletion, ToolError> {
    let now = jiff::Timestamp::now();
    let expires_at = lifetime.expiry(now)?;
    let created = cookie_agent_protocol::ShareCreated {
        at: now,
        session: Some(context.session),
        agent: Some(context.turn_context.agent.clone()),
    };
    let engine_for_call = engine.clone();
    let store = asset.store.clone();
    let id = asset.id;
    let (share, new) = tokio::task::spawn_blocking(move || {
        engine_for_call.make_share(&store, id, expires_at, true, created)
    })
    .await
    .map_err(|error| refused(format!("the share request did not finish: {error}")))?
    .map_err(|error| refused(error.to_string()))?;
    let address = share_address(share.url.as_deref(), &share.path);
    let expiry = expiry_text(share.expires_at);
    let output = format!(
        "{} {}: {address} ({expiry}{}).",
        if new { "Shared" } else { "Already shared" },
        asset.summary(),
        if new { "" } else { ", the existing link" }
    );
    Ok(text_result(
        &format!("Shared {}", asset.handle),
        output,
        Vec::new(),
    ))
}

/// Where a share link opens: its URL, or its path when the daemon does not
/// know its own address.
fn share_address(url: Option<&str>, path: &str) -> String {
    url.map_or_else(
        || unknown_address(path, "[public] url or [server] page_url"),
        str::to_owned,
    )
}

/// The most files `asset_read` lists of a folder.
const FOLDER_LISTED: usize = 200;

/// A folder's files, one a line after its header, then where its main
/// file starts.
fn folder_listing(manifest: &cookie_agent_protocol::FolderManifest) -> String {
    let mut listing = String::from("\nFiles:");
    for entry in manifest.entries.iter().take(FOLDER_LISTED) {
        listing.push_str(&format!(
            "\n  {} ({}, {})",
            entry.path,
            entry.media_type,
            human_bytes(entry.byte_length)
        ));
    }
    if manifest.entries.len() > FOLDER_LISTED {
        listing.push_str(&format!(
            "\n  … {} more; read one with `path`",
            manifest.entries.len() - FOLDER_LISTED
        ));
    }
    listing.push_str(&format!("\nMain file {}:", manifest.main));
    listing
}

/// One `asset_list` line: the asset, its scope, and who saved it when.
fn list_line(
    engine: &Engine,
    tree: cookie_agent_protocol::SessionId,
    asset: &Asset,
    now: jiff::Timestamp,
) -> String {
    let saved_by = if engine.root_session_of(asset.updated.session) == tree {
        "this session".to_owned()
    } else {
        match engine.inner.store.get(asset.updated.session) {
            Ok(projection) => match projection.meta.title.as_ref().map(|title| title.as_str()) {
                Some(title) => format!("session {title:?} ({})", asset.updated.session),
                None => format!("session {}", asset.updated.session),
            },
            Err(_) => "a deleted session".to_owned(),
        }
    };
    format!(
        "{} {:?} {} · {} · saved by {saved_by} {} ago",
        asset.handle,
        asset.title,
        match &asset.folder {
            Some(folder) => format!(
                "folder, {} files, {}",
                folder.files,
                human_bytes(folder.bytes)
            ),
            None => format!("{} {}", asset.media_type, human_bytes(asset.byte_length)),
        },
        asset.store.scope().as_str(),
        cookie_agent_protocol::memory_age(asset.updated.at, now),
    )
}

/// What a write read from its machine, before it is stored.
enum Pending {
    File(crate::assets::AssetContent),
    /// A folder's tar stream, unpacked into the store as it is written.
    Folder(std::fs::File),
}

/// Reads the file of `write` from its machine, at most
/// [`ASSET_MAX_BYTES`].
async fn read_file(write: &mut WriteCall) -> Result<Vec<u8>, String> {
    write.armed = false;
    read_route(&write.client, write.route).await
}

/// Reads the file `client` prepared as `route`, at most
/// [`ASSET_MAX_BYTES`]; the route is used up either way.
pub(crate) async fn read_route(client: &RuntimeClient, route: u64) -> Result<Vec<u8>, String> {
    use base64::Engine as _;

    let opened = client.fs_read_open(route).await?;
    if opened.kind != FsKind::File {
        client.fs_close(opened.handle).await;
        return Err("it is not a file".into());
    }
    let mut bytes = Vec::with_capacity(opened.size.unwrap_or(0).min(ASSET_MAX_BYTES) as usize);
    loop {
        let chunk = match client
            .fs_read_chunk(opened.handle, MAX_FS_CHUNK_BYTES)
            .await
        {
            Ok(chunk) => chunk,
            Err(error) => {
                client.fs_close(opened.handle).await;
                return Err(error);
            }
        };
        let data = base64::engine::general_purpose::STANDARD
            .decode(chunk.data.as_bytes())
            .map_err(|error| format!("the runtime sent data that does not decode: {error}"))?;
        bytes.extend_from_slice(&data);
        if bytes.len() as u64 > ASSET_MAX_BYTES {
            client.fs_close(opened.handle).await;
            return Err(format!(
                "it holds more than {}",
                human_bytes(ASSET_MAX_BYTES)
            ));
        }
        if chunk.summary.is_some() {
            return Ok(bytes);
        }
    }
}

async fn execute_write(
    engine: Engine,
    context: ToolExecutionContext,
    mut write: WriteCall,
) -> Result<ToolCompletion, ToolError> {
    let shown = format!("{} on {}", write.prepared.path, write.machine);
    let folder = write.prepared.kind == Some(FsKind::Folder);
    let filename = std::path::Path::new(write.prepared.path.trim_end_matches(['/', '\\']))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty());
    let content = if folder {
        write.armed = false;
        let tar = tokio::select! {
            read = crate::folders::read_tar(&write.client, write.route) => read,
            () = context.cancellation.cancelled() => Err("the call was stopped".into()),
        }
        .map_err(|error| refused(format!("reading {shown} failed: {error}")))?;
        Pending::Folder(tar)
    } else {
        let bytes = tokio::select! {
            read = read_file(&mut write) => read,
            () = context.cancellation.cancelled() => Err("the call was stopped".into()),
        }
        .map_err(|error| refused(format!("reading {shown} failed: {error}")))?;
        let media_type = crate::assets::media_type(filename.as_deref().unwrap_or_default(), &bytes);
        Pending::File(crate::assets::AssetContent::File {
            media_type: media_type.to_owned(),
            bytes,
        })
    };
    let stamp = AssetStamp {
        at: jiff::Timestamp::now(),
        session: context.session,
        agent: Some(context.turn_context.agent.clone()),
    };
    let store = write.store.clone();
    let replace = write.replace.as_ref().map(|asset| asset.id);
    let stores = write.stores.clone();
    let title = write.title.clone();
    let main = write.main.clone();
    let (asset, new) = engine
        .assets_blocking(move |_, assets| {
            // A folder's files are stored first, then the folder names them.
            let content = match content {
                Pending::File(content) => content,
                Pending::Folder(tar) => {
                    let manifest = crate::folders::unpack(tar, main.as_deref(), |bytes| {
                        assets
                            .stage_blob(&store, bytes)
                            .map_err(|error| error.to_string())
                    })
                    .map_err(|error| {
                        crate::assets::AssetError::InvalidRequest(error.describe("`main`"))
                    })?;
                    crate::assets::AssetContent::Folder(manifest)
                }
            };
            let request = crate::assets::AssetWrite {
                replace,
                title,
                filename,
                content,
                stamp,
            };
            // A new asset's handle is clear of both stores the session
            // reaches, so a handle names one asset there.
            let other = if store == stores.session {
                &stores.project
            } else {
                &stores.session
            };
            let avoid = assets
                .list(other)?
                .into_iter()
                .map(|asset| asset.handle)
                .collect::<HashSet<AssetHandle>>();
            Ok(assets.write(&store, request, &avoid)?)
        })
        .await
        .map_err(|error| refused(error.to_string()))?;
    let output = format!(
        "Saved {}, {}.",
        scoped_summary(&asset),
        if new { "new" } else { "replaced" }
    );
    let title = format!("Saved {}", asset.handle);
    let display = crate::base_tools::markdown_display(&output);
    Ok(text_result(&title, output, display))
}

async fn execute_read(
    engine: Engine,
    context: ToolExecutionContext,
    asset: Asset,
    path: Option<String>,
    request: cookie_agent_runtime_api::text_tools::LineRequest,
) -> Result<ToolCompletion, ToolError> {
    use cookie_agent_runtime_api::text_tools::{MAX_PAGE_BYTES, page_text};

    if path.is_some() && asset.folder.is_none() {
        return Err(refused(format!(
            "{} is a file; `path` is only for a folder asset",
            asset.handle
        )));
    }
    let mut header = scoped_summary(&asset);
    let (store, id) = (asset.store.clone(), asset.id);
    let listing = asset.folder.is_some() && path.is_none();
    let wanted = path.clone();
    let (bytes, media_type, listed, asset) = engine
        .assets_blocking(move |_, stores| {
            // The whole file, read in one go: at most an asset's limit.
            let part = stores.read(&store, id, wanted.as_deref(), 0, ASSET_MAX_BYTES)?;
            let listed = if listing {
                Some(stores.manifest(&store, id)?.1)
            } else {
                None
            };
            Ok((part.bytes, part.media_type, listed, part.asset))
        })
        .await
        .map_err(|error| refused(error.to_string()))?;
    if let Some(path) = &path {
        header.push_str(&format!(
            ", file {path} ({media_type}, {})",
            human_bytes(bytes.len() as u64)
        ));
    }
    if let Some(manifest) = &listed {
        header.push_str(&folder_listing(manifest));
    }
    let accepted = context.turn_context.input_media.iter().find(|media| {
        media.delivery == cookie_agent_protocol::runtime_protocol::MediaDelivery::ToolResult
            && media.mime_types.iter().any(|accepted| {
                cookie_agent_protocol::media_sniff::mime_type_matches(accepted, &media_type)
            })
            && bytes.len() as u64 <= media.max_bytes
    });
    if accepted.is_some()
        && let Ok(mime_type) = cookie_agent_protocol::MimeType::new(media_type.clone())
    {
        let (reference, sha256) = context.artifacts.retain(context.session, &bytes)?;
        let attachment = cookie_agent_protocol::ToolAttachment {
            mime_type,
            filename: asset.filename.clone(),
            byte_length: bytes.len() as u64,
            sha256: cookie_agent_protocol::Sha256Digest::new(sha256)
                .map_err(|error| refused(error.to_string()))?,
            reference,
        };
        return Ok(ToolCompletion::single(ToolResult {
            title: safe_title(format!("Read {}", asset.handle)),
            display: vec![Open::Known(DisplayBlock::Media {
                artifact: attachment.artifact_ref(),
                alt: Some(asset.title.clone()),
            })],
            output: format!("{header}: attached."),
            background: None,
            retained_output: None,
            metadata: serde_json::json!({}),
            attachments: vec![attachment],
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        }));
    }
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|text| !text.contains('\0'));
    let Some(text) = text else {
        // Binary content the model does not take: its bytes as an artifact
        // `transfer` copies, with the advice `read_artifact` gives.
        let (_, sha256) = context.artifacts.retain(context.session, &bytes)?;
        let offers_transfer = engine
            .inner
            .store
            .get(context.session)
            .is_ok_and(|session| {
                session
                    .log
                    .last_model_offers_tool(crate::machines_tool::TRANSFER)
            });
        return Ok(text_result(
            &format!("Read {}", asset.handle),
            format!(
                "{header}: not text, and not a kind you take. Its bytes are artifact {}. {}",
                &sha256[..sha256.len().min(8)],
                crate::base_tools::work_on_it_elsewhere(Some(&media_type), offers_transfer)
            ),
            Vec::new(),
        ));
    };
    let page = page_text(text, request.resolve_text(text), MAX_PAGE_BYTES);
    page.check_in_range(asset.handle.as_str())?;
    let output = format!("{header}\n{}", page.text_with_continuation());
    let display = vec![Open::Known(
        page.excerpt_block(
            asset
                .filename
                .clone()
                .unwrap_or_else(|| asset.handle.to_string()),
            None,
        ),
    )];
    Ok(text_result(
        &format!("Read {}", asset.handle),
        output,
        display,
    ))
}

#[cfg(test)]
mod tests {
    use super::{SHARE, ShareArgs, resource};

    #[test]
    fn a_share_is_checked_as_the_kind_of_thing_it_shares() {
        let asset = serde_json::json!({"asset": "asset_3f9a1c2e"});
        let forward = serde_json::json!({"forward": "fw_3f9a1c2e", "expires_in_hours": 0});
        assert_eq!(resource(SHARE, &asset).unwrap(), "asset");
        assert_eq!(resource(SHARE, &forward).unwrap(), "forward");
        let args: ShareArgs = serde_json::from_value(forward).expect("a forward share");
        assert_eq!(args.forward.as_deref(), Some("fw_3f9a1c2e"));
        assert!(args.asset.is_none());
        serde_json::from_value::<ShareArgs>(serde_json::json!({"asset": "a", "link": "b"}))
            .expect_err("an unknown member");
    }
}
