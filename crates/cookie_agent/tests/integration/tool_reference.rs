//! Renders the generated regions of `docs/site/reference/tools.md` from the
//! built-in tool specs: the local coding runtime's tools, the engine's base
//! layer, and the `global` runtime's memory tools, `list_runtimes`, the
//! machines tools,
//! `list_agents`, and cron tools.
//!
//! The page is written by hand around the regions. A region starts with a
//! `<!-- generated: KEY -->` line and ends with `<!-- /generated -->`: the key
//! `tool-table` holds the table of every tool and its permission, and the key
//! `tool NAME` shows that tool exactly as the engine publishes it to the model,
//! right under a heading naming it. Every tool has exactly one region.
//! Regenerate them after changing a tool's name, description, or parameters:
//! `COOKIE_UPDATE_TOOL_DOCS=1 cargo test -p cookie_agent --test integration tool_reference`.

use std::fmt::Write as _;

use cookie_agent_coding_runtime::{BuiltinTools, bash::bash_tool_description_for};
use cookie_agent_engine::{
    agents_tool_spec, asset_tool_specs, base_layer_tool_specs, builtin_tool_groups,
    cron_tool_specs, forward_tool_specs, machines_tool_specs, memory_tool_specs,
    runtimes_tool_spec, webhook_tool_specs,
};
use cookie_agent_protocol::SessionId;
use cookie_agent_runtime_api::{SessionToolContext, ToolProvider, ToolSpec, WorkspaceContext};
use serde_json::Value;

const DOC_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/site/reference/tools.md"
);
const REGION_START: &str = "<!-- generated: ";
const REGION_END: &str = "<!-- /generated -->";
const UPDATE_ENV: &str = "COOKIE_UPDATE_TOOL_DOCS";
/// Stands in for the session-specific `agent` enum of `delegate_subagent`.
const DELEGATE_TARGET_PLACEHOLDER: &str = "<subagent id>";

/// Every built-in tool, in the order the reference lists them.
fn documented_specs() -> Vec<ToolSpec> {
    let workspace = WorkspaceContext::new(&std::env::temp_dir()).expect("workspace");
    let mut specs = BuiltinTools::new(&workspace)
        .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
        .expect("built-in tool specs");
    specs.extend(base_layer_tool_specs(DELEGATE_TARGET_PLACEHOLDER));
    specs.extend(memory_tool_specs());
    specs.push(runtimes_tool_spec());
    specs.push(agents_tool_spec());
    specs.extend(machines_tool_specs());
    specs.extend(cron_tool_specs());
    specs.extend(webhook_tool_specs());
    specs.extend(forward_tool_specs());
    specs.extend(asset_tool_specs());
    specs
}

/// When the engine publishes a tool, beyond a visible permission.
fn availability(name: &str) -> Option<&'static str> {
    Some(match name {
        "list_background" | "stop_background" => {
            "Only while the model can see a tool that can run in the background."
        }
        "skill" => "Only when at least one skill is visible to the session.",
        "tool_search" => {
            "Only when a tool is deferred: when an MCP or plugin tool, or a tool of a \
             deferred built-in group, is offered to a model or to an ACP agent served its \
             tools on demand. On a model it stays until the session's next compaction. \
             Where nothing loads, its description says it gives definitions that \
             `tool_call` runs."
        }
        "tool_call" => {
            "Only where nothing loads a deferred tool: on a model that cannot load deferred \
             tools, and for an ACP agent served its tools on demand \
             (`tool_search = \"cookie\"`), beside `tool_search`."
        }
        "delegate_subagent" => {
            "Only when the agent can delegate to at least one subagent at this depth. The \
             `agent` enum lists those subagents; this page shows a placeholder. \
             `capabilities` exists only in a root session with the `global` runtime attached: \
             optional, as shown, when the root has other attachments too, and required when it \
             has only `global`. Each runtime it names is checked as `subagent@<runtime>`."
        }
        "list_subagents" => {
            "Only when the agent can delegate to at least one subagent at this depth, with \
             `delegate_subagent`. It lists the caller's own children and asks no permission."
        }
        "read_subagent_result" => {
            "Only when the agent can delegate to at least one subagent at this depth, or is a \
             subagent itself. It reads any session of the caller's tree but its own, and asks \
             no permission."
        }
        "goal_read" | "goal_create" | "goal_update" => {
            "Only in a root session. An ACP agent's root session has them only if a goal \
             is active, paused, or blocked when the run starts."
        }
        "memory_search" | "memory_read" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `memory` hides them (what no rule matches asks). `memory_search` needs \
             no rule of its own: each result is checked against the `memory` rules for its \
             URL instead."
        }
        "memory_write" | "memory_edit" | "memory_delete" => {
            "Only when `memory_read` is sent too and some memory URL is both readable and \
             writable (an `allow` or `ask` rule matches it, or no rule does, which asks). A \
             delegated run whose agent document has no memory keys gets its own agent's \
             memory, `agent://<agent>`, without asking by default."
        }
        "list_runtimes" => {
            "Only when the session has the `global` runtime attached and the run is offered \
             `attach_machine` or `delegate_subagent`. It needs no rule of its own and never \
             asks."
        }
        "list_agents" => {
            "Only when the session has the `global` runtime attached and the run is offered \
             `delegate_subagent`, a cron tool, or a webhook tool. It has no permission of its \
             own."
        }
        "cron_create" | "cron_update" | "cron_delete" | "cron_run" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `cron` hides them. A root run of any agent but an internal one is allowed them by \
             default; a delegated run asks."
        }
        "attach_machine" | "detach_machine" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `machine` hides them. A root run of any agent but an internal one is allowed them \
             by default; a delegated run asks. Each call is checked as `machine@<runtime>`, with \
             the workspace as resource (for `detach_machine`, the workspace of the attachment it \
             removes), or `<runtime_id>/<capability_id>` for a capability that takes no \
             workspace."
        }
        "transfer" => {
            "Only when the session has the `global` runtime and a machine whose runtime takes \
             transfers (runtime protocol 1.13.0) attached, and no `\"*\": deny` for `write` \
             hides it. The source is checked as \
             `read@<its runtime>` on its path and the destination as `write@<its runtime>` on \
             its own; an artifact source needs no rule. Both machines must be attached to the \
             session."
        }
        "cron_list" => {
            "Only next to the other cron tools. It needs no rule of its own: it lists the jobs \
             whose target kind the `cron` rules allow or ask for."
        }
        "asset_list" => {
            "Only next to the other asset tools. It needs no rule of its own and never asks: it \
             lists assets when the `asset` rules allow or ask for `read`, and none otherwise."
        }
        "asset_write" | "asset_read" | "asset_delete" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `asset` hides them. A root run of any agent but an internal one is allowed them by \
             default; a delegated run is denied them. Their resource is the tool's verb: `read`, \
             `write`, or `delete`. `asset_write` also checks its file as `read` on the machine \
             it reads it from."
        }
        "webhook_create" | "webhook_update" | "webhook_delete" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `webhook` hides them. A root run of any agent but an internal one asks the user by \
             default, since a webhook opens a public URL; a delegated run has no default, so \
             each of its calls asks. Their resource is the target kind."
        }
        "webhook_list" => {
            "Only next to the other webhook tools. It needs no rule of its own: it lists the \
             webhooks whose target kind the `webhook` rules allow or ask for."
        }
        "forward_list" => {
            "Only next to the other forward tools. It needs no rule of its own and never asks: \
             it lists forwards when the `forward` rules allow or ask for `read`, and none \
             otherwise."
        }
        "forward_create" | "forward_delete" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `forward` hides them. A root run of any agent but an internal one is asked about \
             them; a delegated run is denied them. Their resource is what the call does, in the \
             asset tools' words: `write` to make a forward, `delete` to remove one, and `read` \
             to list or show one. A \
             listener on an address that is not loopback is also checked as \
             `public <machine>:<bind>`, which no default allows."
        }
        "share_link" => {
            "Only when the session has the `global` runtime attached and no `\"*\": deny` for \
             `share` hides it. A root run of any agent but an internal one asks the user by \
             default; a delegated run is denied it. Its resource is what it shares: `asset` or \
             `forward`."
        }
        "read_artifact" => {
            "Always, whatever the agent's permission rules: it reads only output retained by \
             the session's own tree."
        }
        _ => return None,
    })
}

/// The table of every tool and its permission, linking to each tool's heading.
fn render_table(specs: &[ToolSpec]) -> String {
    let mut table = String::from("| Tool | Permission |\n|---|---|\n");
    for spec in specs {
        let permission = spec
            .permission_name
            .as_ref()
            .map_or_else(|| "*none*".to_owned(), |name| format!("`{name}`"));
        writeln!(table, "| [`{0}`](#{0}) | {permission} |", spec.name).unwrap();
    }
    table
}

/// The table of built-in tool groups: the name a group's deferred tools are
/// announced under, its tools, whether the deferral policy defers them, and
/// its summary.
fn render_groups() -> String {
    let mut groups = builtin_tool_groups(DELEGATE_TARGET_PLACEHOLDER);
    let coding =
        BuiltinTools::new(&WorkspaceContext::new(&std::env::temp_dir()).expect("workspace"));
    for spec in coding
        .tools_for_session(&SessionToolContext::new(SessionId::new_v7()))
        .expect("built-in tool specs")
    {
        let group = coding
            .tool_group(&spec.name)
            .expect("built-in tools have groups");
        match groups
            .iter_mut()
            .find(|(known, _)| known.name == group.name)
        {
            Some((_, tools)) => tools.push(spec.name),
            None => groups.push((group, vec![spec.name])),
        }
    }
    groups.sort_by(|(left, _), (right, _)| left.name.cmp(&right.name));
    let mut table = String::from(
        "| Group | Tools | Deferred | Summary sent to the model |
|---|---|---|---|
",
    );
    for (group, tools) in groups {
        let tools = tools
            .iter()
            .map(|tool| format!("[`{tool}`](#{tool})"))
            .collect::<Vec<_>>()
            .join(", ");
        let deferred =
            if cookie_agent_config::DEFERRED_BUILTIN_GROUPS.contains(&group.name.as_ref()) {
                "yes"
            } else {
                "no"
            };
        writeln!(
            table,
            "| `{}` | {tools} | {deferred} | {} |",
            group.name, group.summary
        )
        .unwrap();
    }
    table
}

/// Replaces the body of every generated region of `page`, checking that each
/// tool has exactly one region, under a heading that names it.
fn splice(page: &str, specs: &[ToolSpec]) -> Result<String, String> {
    let mut spliced = String::with_capacity(page.len());
    let mut rest = page;
    let mut keys = Vec::new();
    while let Some(start) = rest.find(REGION_START) {
        let key_start = start + REGION_START.len();
        let key_end = rest[key_start..]
            .find(" -->")
            .map(|offset| key_start + offset)
            .ok_or("a region marker is not closed")?;
        let key = &rest[key_start..key_end];
        let body_start = key_end + " -->".len();
        let body_end = rest[body_start..]
            .find(REGION_END)
            .map(|offset| body_start + offset)
            .ok_or_else(|| format!("region `{key}` has no `{REGION_END}`"))?;
        let body = if key == "tool-table" {
            render_table(specs)
        } else if key == "tool-groups" {
            render_groups()
        } else if let Some(name) = key.strip_prefix("tool ") {
            let spec = specs
                .iter()
                .find(|spec| spec.name == name)
                .ok_or_else(|| format!("region `{key}` names no built-in tool"))?;
            let heading = rest[..start].trim_end().rsplit('\n').next().unwrap_or("");
            if !(heading.starts_with('#') && heading.ends_with(&format!("`{name}`"))) {
                return Err(format!(
                    "region `{key}` must follow a heading naming `{name}`"
                ));
            }
            let mut body = String::new();
            render_tool(&mut body, spec);
            body
        } else {
            return Err(format!("unknown region `{key}`"));
        };
        spliced.push_str(&rest[..body_start]);
        spliced.push_str("\n\n");
        spliced.push_str(body.trim());
        spliced.push_str("\n\n");
        spliced.push_str(REGION_END);
        rest = &rest[body_end + REGION_END.len()..];
        keys.push(key.to_owned());
    }
    spliced.push_str(rest);
    let expected = ["tool-table".to_owned(), "tool-groups".to_owned()]
        .into_iter()
        .chain(specs.iter().map(|spec| format!("tool {}", spec.name)));
    for key in expected {
        let count = keys.iter().filter(|seen| **seen == key).count();
        if count != 1 {
            return Err(format!("region `{key}` appears {count} times, not once"));
        }
    }
    Ok(spliced)
}

fn render_tool(page: &mut String, spec: &ToolSpec) {
    let schema = &spec.parameters;
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();

    let signature = properties
        .iter()
        .map(|(name, property)| {
            let optional = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            format!("{name}{optional}: {}", type_label(schema, property))
        })
        .collect::<Vec<_>>()
        .join(", ");
    write!(page, "```text\n{}({signature})\n```\n", spec.name).unwrap();
    // The page must render identically on every platform, so tools whose
    // description depends on the host list each variant.
    if spec.name == "bash" {
        for (platform, description) in [
            ("Linux and macOS", bash_tool_description_for(false)),
            (
                "Windows, where commands run in Git Bash",
                bash_tool_description_for(true),
            ),
        ] {
            write!(
                page,
                "\nDescription sent to the model on {platform}:\n\n```text\n{description}\n```\n"
            )
            .unwrap();
        }
    } else {
        write!(
            page,
            "\nDescription sent to the model:\n\n```text\n{}\n```\n",
            spec.description
        )
        .unwrap();
    }
    if let Some(note) = availability(&spec.name) {
        write!(page, "\n{note}\n").unwrap();
    }
    if !properties.is_empty() {
        page.push_str("\n| Parameter | Type | Required | Description |\n|---|---|---|---|\n");
        for (name, property) in &properties {
            let resolved = resolve(schema, property);
            let mut description = resolved
                .get("description")
                .or_else(|| property.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if let Some(default) = property.get("default").or_else(|| resolved.get("default")) {
                if !description.is_empty() {
                    description.push(' ');
                }
                write!(description, "Default: `{default}`.").unwrap();
            }
            writeln!(
                page,
                "| `{name}` | `{}` | {} | {} |",
                type_label(schema, property).replace('|', "\\|"),
                if required.contains(&name.as_str()) {
                    "yes"
                } else {
                    "no"
                },
                description.replace('|', "\\|").replace('\n', " "),
            )
            .unwrap();
        }
    }
    let json = serde_json::to_string_pretty(schema).expect("schema serializes");
    page.push_str("\n??? note \"Parameters JSON Schema\"\n\n    ```json\n");
    for line in json.lines() {
        writeln!(page, "    {line}").unwrap();
    }
    page.push_str("    ```\n");
}

/// Follows a local `$ref` into `$defs` or `definitions`.
fn resolve<'a>(root: &'a Value, property: &'a Value) -> &'a Value {
    property
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer))
        .unwrap_or(property)
}

fn type_label(root: &Value, property: &Value) -> String {
    let property = resolve(root, property);
    if let Some(values) = property.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(variants) = property.get(key).and_then(Value::as_array) {
            let labels = variants
                .iter()
                .map(|variant| type_label(root, variant))
                .filter(|label| label != "null")
                .collect::<Vec<_>>();
            return labels.join(" | ");
        }
    }
    let types = match property.get("type") {
        Some(Value::String(name)) => vec![name.as_str()],
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| *name != "null")
            .collect(),
        _ => return "any".into(),
    };
    types
        .into_iter()
        .map(|name| match name {
            "array" => format!(
                "{}[]",
                property
                    .get("items")
                    .map_or_else(|| "any".into(), |items| type_label(root, items))
            ),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn tool_reference_page_matches_published_specs() {
    let current = std::fs::read_to_string(DOC_PATH).expect("read the tool reference");
    let rendered = splice(&current, &documented_specs())
        .unwrap_or_else(|error| panic!("docs/site/reference/tools.md: {error}"));
    if std::env::var_os(UPDATE_ENV).is_some() {
        std::fs::write(DOC_PATH, &rendered).expect("write tool reference");
        return;
    }
    assert!(
        current == rendered,
        "docs/site/reference/tools.md is stale; regenerate with \
         {UPDATE_ENV}=1 cargo test -p cookie_agent --test integration tool_reference"
    );
}

/// Every schema object below `schema`, `schema` included, with its JSON path.
fn schema_objects<'a>(
    path: String,
    schema: &'a Value,
    found: &mut Vec<(String, &'a serde_json::Map<String, Value>)>,
) {
    let Some(object) = schema.as_object() else {
        return;
    };
    found.push((path.clone(), object));
    for (keyword, value) in object {
        match keyword.as_str() {
            "properties" | "$defs" => {
                for (name, schema) in value.as_object().into_iter().flatten() {
                    schema_objects(format!("{path}/{keyword}/{name}"), schema, found);
                }
            }
            "oneOf" | "anyOf" | "allOf" | "prefixItems" => {
                for (index, schema) in value.as_array().into_iter().flatten().enumerate() {
                    schema_objects(format!("{path}/{keyword}/{index}"), schema, found);
                }
            }
            "items" | "additionalProperties" | "not" => {
                schema_objects(format!("{path}/{keyword}"), value, found);
            }
            _ => {}
        }
    }
}

/// The rules every built-in tool's parameters keep, whichever way the schema
/// is written: unknown arguments refused, nothing a model need not read (the
/// meta-schema, Rust type names, extension keywords), every argument
/// described at every depth, descriptions without the line breaks of wrapped doc comments,
/// 1-based paging offsets, and limits where 0 or less means no limit.
#[test]
fn built_in_tool_schemas_keep_one_shape() {
    let mut faults = Vec::new();
    for spec in documented_specs() {
        let name = &spec.name;
        let root = spec.parameters.as_object().expect("an object schema");
        if root.get("additionalProperties") != Some(&Value::Bool(false)) {
            faults.push(format!("{name}: unknown arguments are not refused"));
        }
        for keyword in ["$schema", "title", "description"] {
            if root.contains_key(keyword) {
                faults.push(format!("{name}: `{keyword}` at the root"));
            }
        }
        for (argument, schema) in root
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if schema.get("description").and_then(Value::as_str).is_none() {
                faults.push(format!("{name}: `{argument}` has no description"));
            }
            // A limit is an integer where 0 or less means no limit (tool
            // naming spec, rule 8).
            if argument == "limit"
                && (schema.get("type").and_then(Value::as_str) != Some("integer")
                    || schema.get("minimum").is_some())
            {
                faults.push(format!(
                    "{name}: `{argument}` does not take 0 or less for no limit"
                ));
            }
            // A line `offset` counts back from the end when negative.
            if argument == "offset" && schema.get("minimum").is_some() {
                faults.push(format!("{name}: `{argument}` refuses negative offsets"));
            }
        }
        let mut objects = Vec::new();
        schema_objects(String::new(), &spec.parameters, &mut objects);
        for (path, object) in objects {
            if let Some(keyword) = object.keys().find(|keyword| keyword.starts_with("x-")) {
                faults.push(format!("{name}{path}: extension keyword `{keyword}`"));
            }
            let description = object.get("description").and_then(Value::as_str);
            if description.is_some_and(|text| text.replace("\n\n", "").contains('\n')) {
                faults.push(format!("{name}{path}: a wrapped line in its description"));
            }
            // Every parameter is described at every depth (rule 12); the
            // root's are checked above.
            if path.is_empty() {
                continue;
            }
            for (member, schema) in object
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                if schema.get("description").and_then(Value::as_str).is_none() {
                    faults.push(format!("{name}{path}: `{member}` has no description"));
                }
            }
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}
