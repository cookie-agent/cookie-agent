//! `tool_search` and `tool_call`, the tools that stand in for deferred ones
//! (`docs/site/specs/stable-prefix.md` section 2,
//! `docs/site/specs/acp-tools-on-demand.md`).
//!
//! Base-layer tools that declare no permission: they see and load only the
//! tools the session's latest request already offers. The engine publishes
//! them only when that request defers a tool. Where the model loads
//! deferred tools, `tool_search` loads them. Where nothing can, it gives
//! their definitions instead, and `tool_call` runs one: the call it names
//! is prepared, approved, and run in its place ([`call_request`] and
//! [`resolve_call_name`]), so `tool_call` is never prepared itself.

use async_trait::async_trait;
use cookie_agent_protocol::{
    ApprovalResourceSource, PermissionAction, PersistedToolResult as ToolResult,
    PreparedBindingLifetime,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolError, ToolExecutionContext,
    ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    base_presentation, parse_args, prepared_operation, prepared_resource, safe_title, schema,
    tool_error,
};
use crate::Engine;
use crate::deferred_tools::{
    DeferralView, DeferredEntry, ProviderKey, TOOL_CALL, TOOL_SEARCH, provider_label,
};

/// How many matches a keyword query loads when the call sets no `limit`.
const DEFAULT_SEARCH_LIMIT: usize = 5;

/// How a call with an empty query is named where one is shown or checked.
const EVERY_GROUP: &str = "every group";

/// How many more matches than the described ones a search names.
const ALSO_MATCHING: usize = 15;

/// Room left in the output budget for what ends a result.
const BUDGET_RESERVE: usize = 1024;

/// `tool_search`'s description where the model loads what it finds.
const SEARCH_DESCRIPTION: &str = "Load deferred tools so you can call them. Use \"select:<name>,<name>\" to load tools by the exact names an announcement lists, or keywords to find and load the best matches by name, group, description, and parameters; \"+word\" requires the word in a tool's name. An empty query lists every group and its tools. Loaded tools stay callable.";

/// `tool_search`'s description where nothing can load a tool.
pub(crate) const SEARCH_DESCRIPTION_CALL: &str = "Find deferred tools. They are not in your tool list: this gives their definitions, and `tool_call` runs one. Use \"select:<name>,<name>\" for tools by exact name, or keywords to get the best matches by name, group, description, and parameters; \"+word\" requires the word in a tool's name. An empty query lists every group and its tools.";

const CALL_DESCRIPTION: &str = "Run a deferred tool, one `tool_search` found or an announcement lists: give its name and the arguments its input schema describes. Its permissions and approvals apply as for a direct call.";

/// The prefix of a query that names the tools to load exactly.
const SELECT_PREFIX: &str = "select:";

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ToolSearchArgs {
    /// "select:<name>,<name>" loads those tools by exact name; any other text is keywords, such as "browser click", and loads the best matches. "+word" requires the word in a tool's name, as in "+slack send".
    query: String,
    /// At most how many keyword matches to load; every match when 0 or less. A `select:` query loads every name it lists. Defaults to 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = DEFAULT_SEARCH_LIMIT))]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ToolCallArgs {
    /// The tool's name, as `tool_search` or an announcement gives it.
    name: String,
    /// The tool's arguments, as its input schema describes them; leave out for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The loader tools.
pub struct LoaderTools {
    engine: Engine,
}

impl LoaderTools {
    pub(crate) fn new(engine: Engine) -> Self {
        Self { engine }
    }

    #[must_use]
    pub fn search_spec() -> ToolSpec {
        Self::spec(TOOL_SEARCH, SEARCH_DESCRIPTION, schema::<ToolSearchArgs>())
    }

    #[must_use]
    pub fn call_spec() -> ToolSpec {
        Self::spec(TOOL_CALL, CALL_DESCRIPTION, schema::<ToolCallArgs>())
    }

    fn spec(name: &str, description: &str, parameters: serde_json::Value) -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: Default::default(),
            name: name.into(),
            permission_name: None,
            description: description.into(),
            parameters,
        }
    }

    fn check(name: &str) -> Result<(), ToolError> {
        if matches!(name, TOOL_SEARCH | TOOL_CALL) {
            Ok(())
        } else {
            Err(ToolError::execution(
                "loader provider received another tool",
            ))
        }
    }

    fn argument(name: &str, arguments: &serde_json::Value) -> Result<String, ToolError> {
        Self::check(name)?;
        if name == TOOL_CALL {
            return Ok(call_request(arguments).map_err(ToolError::execution)?.0);
        }
        let query = parse_args::<ToolSearchArgs>(TOOL_SEARCH, arguments.clone())?.query;
        // An empty query lists every group.
        Ok(if query.trim().is_empty() {
            EVERY_GROUP.to_owned()
        } else {
            query
        })
    }
}

#[async_trait]
impl ToolProvider for LoaderTools {
    fn provider_id(&self) -> &'static str {
        "builtin.loader"
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::search_spec(), Self::call_spec()])
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        Self::check(tool_name)?;
        Ok(None)
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        Ok((None, Some(Self::argument(name, arguments)?)))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Self::argument(name, arguments)
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        if call.name == TOOL_CALL {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        }
        match Self::argument(&call.name, &call.arguments) {
            Ok(argument) => match selected(&argument) {
                Some(names) => {
                    let names = names.join(", ");
                    base_presentation(
                        &format!("Load {names}"),
                        cookie_agent_protocol::ToolHint::GENERIC,
                        &names,
                        vec![("query", argument.clone())],
                    )
                }
                None => base_presentation(
                    &format!("Search tools: {argument}"),
                    cookie_agent_protocol::ToolHint::GENERIC,
                    &argument,
                    vec![("query", argument.clone())],
                ),
            },
            Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
        }
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Self::check(&call.name)?;
        if call.name == TOOL_CALL {
            // The engine prepares the call it names in its place.
            return Err(ToolError::execution(
                "`tool_call` runs a deferred tool only where `tool_search` offers it",
            ));
        }
        let args: ToolSearchArgs = parse_args(TOOL_SEARCH, call.arguments)?;
        let request = match selected(&args.query) {
            Some(names) if names.is_empty() => {
                return Err(ToolError::execution("select: must name at least one tool"));
            }
            Some(names) => LoaderRequest::Select { names },
            None => LoaderRequest::Search {
                query: args.query.clone(),
                limit: match args.limit {
                    Some(limit) if limit <= 0 => usize::MAX,
                    Some(limit) => usize::try_from(limit).unwrap_or(usize::MAX),
                    None => DEFAULT_SEARCH_LIMIT,
                },
            },
        };
        let normalized = serde_json::to_value(&args).map_err(tool_error)?;
        // No rule is evaluated; the capability only names the operation.
        let action = PermissionAction::new(TOOL_SEARCH).map_err(tool_error)?;
        let binding = serde_json::to_vec(&normalized).map_err(tool_error)?;
        let resource = prepared_resource(
            action.clone(),
            "deferred-tools",
            TOOL_SEARCH.as_bytes(),
            &binding,
            PreparedBindingLifetime::ProcessLocal,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            TOOL_SEARCH,
            &normalized,
            vec![(action, "load")],
            vec![resource],
            ctx.session.to_string().as_bytes(),
        )?;
        // Where nothing loads, the call only looks tools up.
        let looked_up = self.engine.deferral_view(ctx.session).via_call;
        let presented = looked_up.then(|| match &request {
            LoaderRequest::Select { names } => base_presentation(
                &format!("Look up {}", names.join(", ")),
                cookie_agent_protocol::ToolHint::GENERIC,
                &names.join(", "),
                vec![("query", args.query.clone())],
            ),
            LoaderRequest::Search { query, .. } if query.trim().is_empty() => base_presentation(
                "List deferred tools",
                cookie_agent_protocol::ToolHint::GENERIC,
                EVERY_GROUP,
                Vec::new(),
            ),
            LoaderRequest::Search { query, .. } => base_presentation(
                &format!("Search tools: {query}"),
                cookie_agent_protocol::ToolHint::GENERIC,
                query,
                vec![("query", query.clone())],
            ),
        });
        let prepared = PreparedTool::new(
            operation,
            normalized,
            None,
            Box::new(LoaderExecutor {
                engine: self.engine.clone(),
                request,
            }),
        )?;
        Ok(match presented {
            Some(presented) => prepared.with_presentation(presented),
            None => prepared,
        })
    }
}

/// The names a `select:` query lists, or `None` for a keyword query.
fn selected(query: &str) -> Option<Vec<String>> {
    let names = query.trim_start().strip_prefix(SELECT_PREFIX)?;
    Some(
        names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

enum LoaderRequest {
    Search { query: String, limit: usize },
    Select { names: Vec<String> },
}

struct LoaderExecutor {
    engine: Engine,
    request: LoaderRequest,
}

#[async_trait]
impl PreparedExecutor for LoaderExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        let view = self.engine.deferral_view(context.session);
        let result = if view.via_call {
            let output = &self.engine.inner.config.load().runtime.tool_output;
            let budget = OutputBudget {
                bytes: output.max_bytes.saturating_sub(BUDGET_RESERVE),
                lines: output.max_lines,
            };
            match self.request {
                LoaderRequest::Search { query, limit } => {
                    describe_search(&view, &query, limit, budget)
                }
                LoaderRequest::Select { names } => describe_selected(&view, &names, budget),
            }
        } else {
            match self.request {
                LoaderRequest::Search { query, limit } => search_result(&view, &query, limit),
                LoaderRequest::Select { names } => load_result(&view, &names, None),
            }
        };
        Ok(cookie_agent_runtime_api::ToolCompletion::single(result))
    }
}

fn result(title: &str, output: String, loaded_tools: Vec<String>) -> ToolResult {
    ToolResult {
        title: safe_title(title),
        output,
        display: Vec::new(),
        background: None,
        retained_output: None,
        metadata: serde_json::Value::Null,
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools,
    }
}

/// The first sentence of a description, on one line.
fn first_sentence(description: &str) -> String {
    let line = description.lines().next().unwrap_or_default();
    let end = line
        .char_indices()
        .find(|(index, character)| {
            *character == '.'
                && line[index + 1..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .map_or(line.len(), |(index, _)| index + 1);
    line[..end].trim().to_owned()
}

/// The text a tool is found by (deferred tools in cookie, section 5.1).
fn haystack(entry: &DeferredEntry) -> String {
    let mut text = format!(
        "{} {} {} {}",
        entry.name,
        entry.group.name,
        entry.group.summary.as_deref().unwrap_or_default(),
        entry.description
    );
    if let Some(properties) = entry
        .parameters
        .get("properties")
        .and_then(serde_json::Value::as_object)
    {
        for (name, property) in properties {
            text.push(' ');
            text.push_str(name);
            if let Some(description) = property
                .get("description")
                .and_then(serde_json::Value::as_str)
            {
                text.push(' ');
                text.push_str(description);
            }
        }
    }
    text
}

/// Words that say nothing of a tool.
const STOP_WORDS: [&str; 33] = [
    "a", "all", "an", "and", "any", "are", "as", "at", "be", "by", "can", "do", "for", "from",
    "how", "in", "into", "is", "it", "me", "my", "of", "on", "or", "please", "some", "that", "the",
    "this", "to", "want", "with", "your",
];

/// Whether `character` belongs to a script written without spaces between
/// words (Han and kana).
fn spaceless(character: char) -> bool {
    matches!(character,
        '\u{3040}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}')
}

/// The words of `text`, lowercased: split at anything but letters and
/// digits, where a lower case letter meets an upper case one (`getUser`), and
/// where text written without spaces meets other text.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous = None::<char>;
    for character in text.chars() {
        let splits = previous.is_some_and(|previous| {
            (previous.is_lowercase() && character.is_uppercase())
                || spaceless(previous) != spaceless(character)
        });
        if (!character.is_alphanumeric() || splits) && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        if character.is_alphanumeric() {
            word.extend(character.to_lowercase());
            previous = Some(character);
        } else {
            previous = None;
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The words of `query` that say what is looked for: stop words and single
/// ASCII letters left out.
fn keywords(query: &str) -> Vec<String> {
    let mut keywords = Vec::new();
    for word in query.split_whitespace().flat_map(words) {
        let single = word.len() == 1 && word.is_ascii();
        if !single && !STOP_WORDS.contains(&word.as_str()) && !keywords.contains(&word) {
            keywords.push(word);
        }
    }
    keywords
}

/// Whether `keyword` is in a text of `words`: as a whole word, as the start
/// of one when it has 4 letters or more (`issue` in `issues`), or as its
/// plural. Text written without spaces holds it anywhere.
fn holds(keyword: &str, words: &[String], text: &str) -> bool {
    if keyword.chars().any(spaceless) {
        return text.contains(keyword);
    }
    let long = keyword.chars().count() >= 4;
    words.iter().any(|word| {
        word == keyword
            || (long && word.starts_with(keyword))
            || keyword.strip_suffix('s') == Some(word.as_str())
    })
}

/// The deferred tools keyword `query` matches, best first: a tool whose name
/// is the query, else one that holds two thirds of the keywords or more, one
/// of them in its name unless it holds them all. A keyword in the name
/// counts three times one elsewhere, and `+word` must be in the name.
fn keyword_matches<'a>(view: &'a DeferralView, query: &str) -> Vec<&'a DeferredEntry> {
    let required = query
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('+'))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let keywords = keywords(query);
    let exact = query.trim().to_lowercase();
    let mut matches = view
        .deferred
        .iter()
        .filter(|entry| {
            let name = entry.name.to_lowercase();
            required.iter().all(|word| name.contains(word.as_str()))
        })
        .filter_map(|entry| {
            let name = entry.name.to_lowercase();
            if name == exact {
                return Some((true, 0, entry));
            }
            let name_words = words(&entry.name);
            let text = haystack(entry);
            let (text_words, text) = (words(&text), text.to_lowercase());
            let mut found = 0;
            let mut named = false;
            let mut score = 0;
            for keyword in &keywords {
                if holds(keyword, &name_words, &name) {
                    named = true;
                    score += 3;
                } else if holds(keyword, &text_words, &text) {
                    score += 1;
                } else {
                    continue;
                }
                found += 1;
            }
            let enough = !keywords.is_empty()
                && found * 3 >= keywords.len() * 2
                && (named || found == keywords.len());
            enough.then_some((false, score, entry))
        })
        .collect::<Vec<_>>();
    matches.sort_by(
        |(left_exact, left_score, left), (right_exact, right_score, right)| {
            right_exact
                .cmp(left_exact)
                .then_with(|| right_score.cmp(left_score))
                .then_with(|| left.name.cmp(&right.name))
        },
    );
    matches
        .into_iter()
        .map(|(_, _, entry)| entry.as_ref())
        .collect()
}

/// A result saying nothing is deferred.
fn nothing_deferred() -> ToolResult {
    result(
        "No loadable tools",
        "No tools are loadable in this session.".into(),
        Vec::new(),
    )
}

/// Loads the best keyword matches for `query`, at most `limit` of them; an
/// empty query lists every group instead.
pub(crate) fn search_result(view: &DeferralView, query: &str, limit: usize) -> ToolResult {
    if view.deferred.is_empty() {
        return nothing_deferred();
    }
    if query.trim().is_empty() {
        return group_listing(view, usize::MAX);
    }
    let matches = keyword_matches(view, query);
    if matches.is_empty() {
        return result(
            "No matching tools",
            no_match(view, query, "loadable", usize::MAX),
            Vec::new(),
        );
    }
    let total = matches.len();
    let names = matches
        .into_iter()
        .take(limit)
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    let more = (names.len() < total).then(|| {
        format!(
            "{} more match; raise limit or select them by name.",
            total - names.len()
        )
    });
    load_result(view, &names, more)
}

/// How much text a result that carries definitions may hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutputBudget {
    pub(crate) bytes: usize,
    pub(crate) lines: usize,
}

impl OutputBudget {
    fn fits(self, text: &str, more: &str) -> bool {
        text.len() + more.len() <= self.bytes
            && text.lines().count() + more.lines().count() <= self.lines
    }
}

/// A deferred tool's definition as a result gives it.
fn definition_block(entry: &DeferredEntry) -> String {
    format!(
        "## {} [{}]\n{}\nInput schema: {}\n",
        entry.name,
        entry.group.name,
        entry.description.trim_end(),
        entry.parameters
    )
}

/// A line naming a tool and what it does.
fn tool_line(entry: &DeferredEntry) -> String {
    format!(
        "- {} [{}]: {}",
        entry.name,
        entry.group.name,
        first_sentence(&entry.description)
    )
}

/// The groups of the deferred tools, each with its summary and tool names,
/// as many lines as `budget` bytes hold.
fn listing_text(view: &DeferralView, budget: usize) -> String {
    let mut groups = std::collections::BTreeMap::<&str, (Option<&str>, Vec<&str>)>::new();
    for entry in &view.deferred {
        let group = groups
            .entry(entry.group.name.as_str())
            .or_insert_with(|| (entry.group.summary.as_deref(), Vec::new()));
        group.1.push(entry.name.as_str());
    }
    let total = view.deferred.len();
    let mut text = String::new();
    let mut listed = 0;
    for (name, (summary, tools)) in groups {
        let mut line = name.to_owned();
        if let Some(summary) = summary {
            line.push_str(&format!(" ({})", first_sentence(summary)));
        }
        line.push_str(&format!(": {}", tools.join(", ")));
        if text.len().saturating_add(line.len()) > budget {
            break;
        }
        listed += tools.len();
        text.push_str(&line);
        text.push('\n');
    }
    if listed < total {
        text.push_str(&format!(
            "... and {} more tools; search for them with keywords.\n",
            total - listed
        ));
    }
    text.trim_end().to_owned()
}

/// What an empty query lists: every group and its tools.
fn group_listing(view: &DeferralView, budget: usize) -> ToolResult {
    let header = if view.via_call {
        "Deferred tools by group. Read a definition with \"select:<name>\", then run it with `tool_call`."
    } else {
        "Loadable tools by group. Load them with \"select:<name>\"."
    };
    result(
        "Deferred tools",
        format!("{header}\n{}", listing_text(view, budget)),
        Vec::new(),
    )
}

/// What a query that matches nothing says: not to guess, and what there is.
fn no_match(view: &DeferralView, query: &str, kind: &str, budget: usize) -> String {
    format!(
        "No {kind} tools match \"{query}\". Try other words, a group's name, or select:<name>. Do not call a tool whose name only sounds like what you need. These are the tools there are:\n{}",
        listing_text(view, budget)
    )
}

/// The definitions of `entries` as far as `budget` goes, at least the first,
/// with the instructions of the providers they come from the first time;
/// `also` names more matches.
fn described(
    view: &DeferralView,
    entries: &[&DeferredEntry],
    also: &[&DeferredEntry],
    notes: Vec<String>,
    budget: OutputBudget,
) -> ToolResult {
    let mut output = String::new();
    let mut shown = Vec::new();
    let mut left = Vec::new();
    for entry in entries {
        let block = definition_block(entry);
        if shown.is_empty() || (left.is_empty() && budget.fits(&output, &block)) {
            output.push_str(&block);
            output.push('\n');
            shown.push(*entry);
        } else {
            left.push(*entry);
        }
    }
    let mut providers = Vec::<&ProviderKey>::new();
    for entry in &shown {
        if view.sections.contains_key(&entry.provider) && !providers.contains(&&entry.provider) {
            providers.push(&entry.provider);
        }
    }
    for provider in &providers {
        if let Some(section) = view.sections.get(*provider) {
            output.push_str(section);
            output.push_str("\n\n");
        }
    }
    let count = shown.len();
    let mut head = match count {
        0 => String::new(),
        1 => "1 tool. Run it with `tool_call` (its name and arguments).\n\n".to_owned(),
        count => format!("{count} tools. Run one with `tool_call` (its name and arguments).\n\n"),
    };
    head.push_str(&output);
    let mut output = head;
    if !left.is_empty() {
        output.push_str("Not shown, to keep this result short; select them by name:\n");
        for entry in &left {
            output.push_str(&tool_line(entry));
            output.push('\n');
        }
    }
    if !also.is_empty() {
        output.push_str("Also matching (select them by name to read them):\n");
        for entry in also {
            output.push_str(&tool_line(entry));
            output.push('\n');
        }
    }
    for note in notes {
        output.push_str(&note);
        output.push('\n');
    }
    let mut result = result(
        if count == 0 {
            "No tools"
        } else {
            "Tool definitions"
        },
        output.trim_end().to_owned(),
        Vec::new(),
    );
    if !providers.is_empty() {
        let labels = providers
            .into_iter()
            .map(provider_label)
            .collect::<Vec<_>>();
        result.metadata = serde_json::json!({
            cookie_agent_protocol::TOOL_RESULT_INSTRUCTED_PROVIDERS: labels,
        });
    }
    result
}

/// The best keyword matches for `query` where nothing loads: the first
/// `limit` in full, the next by name.
pub(crate) fn describe_search(
    view: &DeferralView,
    query: &str,
    limit: usize,
    budget: OutputBudget,
) -> ToolResult {
    if view.deferred.is_empty() {
        return nothing_deferred();
    }
    if query.trim().is_empty() {
        return group_listing(view, budget.bytes);
    }
    let matches = keyword_matches(view, query);
    if matches.is_empty() {
        return result(
            "No matching tools",
            no_match(view, query, "deferred", budget.bytes),
            Vec::new(),
        );
    }
    let (full, rest) = matches.split_at(limit.min(matches.len()));
    let also = &rest[..rest.len().min(ALSO_MATCHING)];
    let notes = (rest.len() > also.len())
        .then(|| format!("... and {} more.", rest.len() - also.len()))
        .into_iter()
        .collect();
    described(view, full, also, notes, budget)
}

/// The definitions of the tools `names` selects where nothing loads, and
/// what the others are.
pub(crate) fn describe_selected(
    view: &DeferralView,
    names: &[String],
    budget: OutputBudget,
) -> ToolResult {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            continue;
        }
        match view.deferred.iter().find(|entry| &entry.name == name) {
            Some(entry) => entries.push(entry.as_ref()),
            None if view.eager.contains(name) => {
                notes.push(format!(
                    "{name}: in your tool list already, call it directly"
                ));
            }
            None => notes.push(format!("{name}: no tool has this name")),
        }
    }
    described(view, &entries, &[], notes, budget)
}

/// What a `tool_call` of `arguments` asks for: the name it gives and the
/// arguments it passes, a string holding an object included.
pub(crate) fn call_request(
    arguments: &serde_json::Value,
) -> Result<(String, serde_json::Value), String> {
    let name = arguments
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or("`tool_call` needs the `name` of the tool to run")?;
    let passed = match arguments.get("arguments") {
        None | Some(serde_json::Value::Null) => serde_json::json!({}),
        Some(object @ serde_json::Value::Object(_)) => object.clone(),
        Some(serde_json::Value::String(text)) => serde_json::from_str(text)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or("`arguments` of `tool_call` must be a JSON object")?,
        Some(_) => return Err("`arguments` of `tool_call` must be a JSON object".into()),
    };
    Ok((name.to_owned(), passed))
}

/// The tool of `offered` (the request's tools, deferred ones included) that
/// `requested` names: exactly, else ignoring case, else without the prefix
/// a harness gives cookie's MCP server.
pub(crate) fn resolve_call_name<'a>(
    requested: &str,
    offered: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    let offered = offered
        .into_iter()
        .filter(|name| *name != TOOL_CALL)
        .collect::<std::collections::BTreeSet<_>>();
    let server = crate::runtime::acp::mcp::BRIDGE_SERVER;
    let prefixes = [
        format!("mcp__{server}__"),
        format!("mcp_{server}_"),
        format!("{server}__"),
    ];
    let unprefixed = prefixes
        .iter()
        .find_map(|prefix| requested.strip_prefix(prefix.as_str()));
    for candidate in std::iter::once(requested).chain(unprefixed) {
        if offered.contains(candidate) {
            return Ok(candidate.to_owned());
        }
        let mut same = offered
            .iter()
            .filter(|name| name.eq_ignore_ascii_case(candidate));
        if let (Some(name), None) = (same.next(), same.next()) {
            return Ok((*name).to_owned());
        }
    }
    let words = |name: &str| {
        name.split(['_', '-'])
            .filter(|word| word.len() > 1)
            .map(str::to_lowercase)
            .collect::<std::collections::HashSet<_>>()
    };
    let asked = words(unprefixed.unwrap_or(requested));
    let near = offered
        .iter()
        .filter(|name| **name != TOOL_SEARCH && !words(name).is_disjoint(&asked))
        .take(10)
        .copied()
        .collect::<Vec<_>>();
    Err(if near.is_empty() {
        format!("no tool is named `{requested}`; find one with `tool_search`")
    } else {
        format!(
            "no tool is named `{requested}`; tools with similar names: {}. Read one with `tool_search` before running it",
            near.join(", ")
        )
    })
}

/// Loads `names`, recording the tools that newly load, and says why the
/// others did not; `more` ends the output.
pub(crate) fn load_result(
    view: &DeferralView,
    names: &[String],
    more: Option<String>,
) -> ToolResult {
    let mut loaded = Vec::new();
    let mut lines = Vec::new();
    let mut notes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            continue;
        }
        let entry = view.deferred.iter().find(|entry| &entry.name == name);
        match entry {
            _ if view.eager.contains(name) => {
                notes.push(format!("{name}: already callable, no need to load it"));
            }
            None => notes.push(format!("{name}: no loadable tool has this name")),
            Some(entry) => {
                let already = if view.loaded.contains(name) {
                    " (already loaded)"
                } else {
                    loaded.push(name.clone());
                    ""
                };
                lines.push(format!(
                    "- {} [{}]{already}: {}",
                    entry.name,
                    entry.group.name,
                    first_sentence(&entry.description)
                ));
            }
        }
    }
    let mut output = match loaded.len() {
        0 => "Loaded no new tools.".to_owned(),
        1 => "Loaded 1 tool:".to_owned(),
        count => format!("Loaded {count} tools:"),
    };
    for line in lines {
        output.push('\n');
        output.push_str(&line);
    }
    for note in notes.into_iter().chain(more) {
        output.push('\n');
        output.push_str(&note);
    }
    let instructions = provider_instructions(view, &loaded);
    let mut result = result(
        if loaded.is_empty() {
            "No tools loaded"
        } else {
            "Tools loaded"
        },
        output,
        loaded,
    );
    result.additional_messages.extend(instructions);
    result
}

/// The prompt sections of the deferred providers whose tools `loaded`
/// loads first, as one message after the result (deferred tools in cookie,
/// section 7.3). Stored with the result, so history never shifts.
fn provider_instructions(
    view: &DeferralView,
    loaded: &[String],
) -> Option<cookie_agent_protocol::ToolEmittedMessage> {
    let mut providers = Vec::new();
    for name in loaded {
        if let Some(entry) = view.deferred.iter().find(|entry| &entry.name == name)
            && view.sections.contains_key(&entry.provider)
            && !providers.contains(&&entry.provider)
        {
            providers.push(&entry.provider);
        }
    }
    let blocks = providers
        .into_iter()
        .filter_map(|provider| view.sections.get(provider))
        .cloned()
        .collect::<Vec<_>>();
    if blocks.is_empty() {
        return None;
    }
    cookie_agent_protocol::ToolEmittedMessage::new(
        cookie_agent_protocol::ToolEmittedMessageRole::System,
        vec![cookie_agent_protocol::ToolEmittedContent::Text(
            blocks.join("\n\n"),
        )],
    )
    .ok()
}

#[cfg(test)]
mod tests;
