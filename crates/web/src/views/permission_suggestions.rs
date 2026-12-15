//! Permission presets only offer a rule. The approval card offers it as one
//! of its answers, "Always allow `<pattern>` in this session", which sends
//! the rule (edited behind its pencil) with an approve-once answer; the
//! permissions sheet edits the offers.

use cookie_agent_client_state::{
    ApprovalState,
    permissions::{parse_rule_key, permission_actions, rule_runtimes, takes_runtime},
};
use cookie_agent_protocol::{
    ApprovalUserDecision, PermissionAction, PermissionRuleKey, PermissionRuleSuggestion, RuntimeId,
    WildcardPattern,
};
use leptos::prelude::*;

use super::{BUTTON, ICON_BUTTON, INLINE_CODE, NOTE, PRIMARY, depth::FIELD, empty_state, loading};
use crate::{
    icons::Glyph,
    workspace::{ApprovalAnswer, Workspace},
};

fn resource_pattern(pattern: &str) -> Result<WildcardPattern, String> {
    if pattern.trim().is_empty() {
        return Err("Enter a resource pattern.".into());
    }
    if WildcardPattern::MEMORY_VARIABLES
        .iter()
        .any(|variable| pattern.contains(variable))
    {
        return Err("Memory variables are for agent presets, not session rules.".into());
    }
    WildcardPattern::new(pattern).map_err(|_| "Enter a valid resource pattern.".into())
}

fn machine_scope(workspace: Workspace, runtime: &RuntimeId) -> String {
    let machine = workspace.runtime_machines.with(|listing| {
        listing
            .as_ref()
            .map(|listing| listing.machine_name(runtime))
    });
    match machine {
        Some(machine) if machine != runtime.as_str() => format!("{machine} ({runtime})"),
        _ => runtime.to_string(),
    }
}

fn action_fits_approval_scope(action: &PermissionAction, runtime: Option<&RuntimeId>) -> bool {
    // A daemon approval must not save a rule that spans all machines. The
    // server also requires a runtime for an approval-saved rule when the
    // action may take a runtime selector.
    action.takes_runtime_selector() == runtime.is_some()
}

/// The approval card's suggested session rule: its answer button, which
/// approves the call and saves the rule, and the rule's editor behind the
/// button's pencil. `answer` is the card's answer on its way, if any.
pub(super) fn approval_rule(
    workspace: Workspace,
    approval: &ApprovalState,
    place: &'static str,
    answer: Memo<Option<ApprovalAnswer>>,
) -> Option<(AnyView, AnyView)> {
    // ACP replies must use the agent's own options. Guests cannot save rules.
    if !approval.agent_options.is_empty() || workspace.is_guest() {
        return None;
    }
    let first = approval.constraints.suggested_session_rules.first()?;
    let action = RwSignal::new(first.action.to_string());
    let pattern = RwSignal::new(first.resource.to_string());
    let runtime = StoredValue::new(first.runtime.clone());
    let editing = RwSignal::new(false);
    let alternatives = approval
        .constraints
        .suggested_session_rules
        .iter()
        .filter(|key| key.runtime == first.runtime);
    let mut actions = Vec::new();
    for choice in alternatives
        .clone()
        .map(|key| key.action.clone())
        .chain(
            approval
                .evaluations
                .iter()
                .map(|evaluation| evaluation.trace.action.clone()),
        )
        .chain(PermissionAction::BUILT_IN)
    {
        if action_fits_approval_scope(&choice, first.runtime.as_ref()) && !actions.contains(&choice)
        {
            actions.push(choice);
        }
    }
    let mut patterns = Vec::new();
    for key in alternatives {
        let pattern = key.resource.to_string();
        if !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }
    let action_list = format!("{place}-{}-suggested-actions", approval.approval_id);
    let resource_list = format!("{place}-{}-suggested-resources", approval.approval_id);
    let help = format!("{place}-{}-session-rule-help", approval.approval_id);
    let editor_id = format!("{place}-{}-session-rule", approval.approval_id);
    let session_id = approval.session_id;
    let can_save = move || {
        workspace.configurable()
            && !workspace
                .read_only
                .with(|sessions| sessions.contains_key(&session_id))
    };
    let approval = StoredValue::new(approval.clone());
    let read_rule = move || {
        let runtime = runtime.get_value();
        let (action, runtime) = parse_rule_key(
            &action.get(),
            runtime.as_ref().map_or("", RuntimeId::as_str),
        )?;
        if !action_fits_approval_scope(&action, runtime.as_ref()) {
            return Err(
                "That action needs a machine, but this approval runs in the daemon.".into(),
            );
        }
        let resource = resource_pattern(&pattern.get())?;
        Ok::<_, String>(PermissionRuleKey {
            action,
            runtime,
            resource,
        })
    };
    let rule = Memo::new(move |_| read_rule());
    let hint = Memo::new(move |_| match rule.get() {
        Err(error) => error,
        Ok(rule) => {
            approval.with_value(|approval| String::from(approval_rule_hint(approval, &rule)))
        }
    });
    let busy = move || answer.with(|answer| answer.as_ref().is_some_and(|a| a.failed.is_none()));
    let sending = move || {
        answer.with(|answer| {
            answer
                .as_ref()
                .is_some_and(|a| a.failed.is_none() && a.button == "approve_rule")
        })
    };
    let submit = move || {
        if can_save()
            && let Ok(rule) = rule.get_untracked()
        {
            workspace.respond(
                approval.get_value(),
                ApprovalUserDecision::ApproveOnce,
                None,
                None,
                Some(rule),
                "approve_rule",
            );
        }
    };
    let title = move || {
        format!(
            "Approve this call and allow {} {} for the rest of this session",
            action.get(),
            pattern.get()
        )
    };
    let button = view! {
        <span class="inline-flex min-w-0 max-w-full rounded-lg bg-raised shadow-[0_0_0_1px_var(--color-line-2),0_1px_2px_rgb(0_0_0/0.04)]" class:hidden=move || !can_save() data-suggested-session-rules>
            <button
                type="button"
                class="inline-flex min-h-11 min-w-0 items-center gap-2 rounded-l-lg px-3 text-left text-[0.8125rem] font-medium text-fg transition-colors hover:bg-sunken active:bg-press disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent lg:min-h-9"
                data-decision="approve_rule"
                title=title
                disabled=move || busy() || !can_save() || rule.with(Result::is_err)
                on:click=move |_| submit()
            >
                {move || if sending() {
                    view! { <span class="inline-flex shrink-0 animate-spin"><Glyph icon=icondata::LuLoaderCircle /></span> }.into_any()
                } else {
                    view! { <span class="inline-flex shrink-0"><Glyph icon=icondata::LuShieldCheck /></span> }.into_any()
                }}
                {move || if sending() {
                    view! { <span>"Approving…"</span> }.into_any()
                } else {
                    view! {
                        <span class="min-w-0">
                            "Always allow "
                            <code class=format!("{INLINE_CODE} break-all") data-rule-pattern>{move || pattern.get()}</code>
                            " in this session"
                        </span>
                    }.into_any()
                }}
            </button>
            <button
                type="button"
                class="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-r-lg border-l border-line-2 text-muted transition-colors hover:bg-sunken hover:text-fg active:bg-press aria-expanded:bg-accent-soft aria-expanded:text-accent disabled:cursor-not-allowed disabled:opacity-50 lg:min-h-9 lg:min-w-9"
                aria-label="Edit the rule"
                title="Edit the rule"
                aria-expanded=move || editing.get().to_string()
                aria-controls=editor_id.clone()
                data-edit-rule
                disabled=busy
                on:click=move |_| editing.update(|open| *open = !*open)
            >
                <Glyph icon=icondata::LuPencil />
            </button>
        </span>
    }
    .into_any();
    let machine = move || {
        runtime.with_value(|runtime| {
            runtime
                .as_ref()
                .map(|runtime| format!(" on {}", machine_scope(workspace, runtime)))
        })
    };
    let editor = view! {
        <form
            id=editor_id
            class="flex flex-col gap-2 border-t border-line pt-3"
            class:hidden=move || !editing.get() || !can_save()
            data-rule-editor
            on:submit=move |event| {
                event.prevent_default();
                submit();
            }
        >
            <div class="flex flex-wrap items-end gap-2">
                <label class="flex min-w-0 flex-1 basis-28 flex-col gap-1 text-xs font-semibold">
                    "Action"
                    <input
                        class=format!("{FIELD} w-full min-w-0 font-normal") type="text"
                        list=action_list.clone() required autocomplete="off" autocapitalize="off" spellcheck="false"
                        disabled=busy
                        prop:value=move || action.get() on:input=move |event| action.set(event_target_value(&event))
                    />
                </label>
                <datalist id=action_list>
                    {actions.into_iter().map(|action| view! { <option value=action.to_string()></option> }).collect_view()}
                </datalist>
                <label class="flex min-w-0 flex-[2] basis-44 flex-col gap-1 text-xs font-semibold">
                    "Pattern"
                    <input
                        class=format!("{FIELD} w-full min-w-0 font-mono font-normal") type="text"
                        list=resource_list.clone() required autocomplete="off" autocapitalize="off" spellcheck="false"
                        aria-describedby=help.clone()
                        disabled=busy
                        prop:value=move || pattern.get() on:input=move |event| pattern.set(event_target_value(&event))
                    />
                </label>
                <datalist id=resource_list>
                    {patterns.into_iter().map(|pattern| view! { <option value=pattern></option> }).collect_view()}
                </datalist>
            </div>
            <p id=help class=format!("flex items-start gap-1.5 {NOTE}") aria-live="polite">
                <span class="inline-flex h-4 shrink-0 items-center"><Glyph icon=icondata::LuInfo /></span>
                <span>
                    {move || hint.get()}
                    " Saved for this session"
                    <span data-suggested-rule-machine>{machine}</span>
                    "; the button above approves and saves it."
                </span>
            </p>
        </form>
    }
    .into_any();
    Some((button, editor))
}

fn approval_rule_hint(approval: &ApprovalState, rule: &PermissionRuleKey) -> &'static str {
    // Suggestions from the daemon already match. For edits, compare with
    // the evaluated resources, not with the displayed tool arguments.
    let resources = approval.evaluations.iter().filter_map(|evaluation| {
        let trace = &evaluation.trace;
        (trace.action == rule.action).then_some(trace.normalized_resource.as_str())
    });
    let pattern = rule.resource.as_str();
    if approval.constraints.suggested_session_rules.contains(rule)
        || resources
            .clone()
            .any(|resource| matches_resource(pattern, resource))
    {
        "Matches this call."
    } else if pattern.contains(WildcardPattern::WORKSPACE_DIR_EXPRESSION) && resources.count() > 0 {
        // The approval carries resource labels, not the runtime's path
        // context for expanding workspace expressions at preparation.
        "The rule may match this call once its workspace is known; this call is approved once."
    } else {
        "This rule doesn’t match the pending call: it is approved once, and only the rule shown is saved."
    }
}

// Compare the edited pattern with the resource label the approval evaluated.
// The daemon remains authoritative. Like permission matching, `*` spans
// slashes, `?` matches one character, and `cmd *` includes bare `cmd`.
fn matches_resource(pattern: &str, resource: &str) -> bool {
    if resource == "<permission-name-only>" {
        return pattern == "*";
    }
    fn wildcard(pattern: &str, resource: &str) -> bool {
        let pattern = pattern.chars().collect::<Vec<_>>();
        let resource = resource.chars().collect::<Vec<_>>();
        let (mut p, mut r, mut star, mut retry) = (0, 0, None, 0);
        while r < resource.len() {
            match pattern.get(p) {
                Some('*') => {
                    star = Some(p);
                    p += 1;
                    retry = r;
                }
                Some(&character) if character == '?' || character == resource[r] => {
                    p += 1;
                    r += 1;
                }
                _ => {
                    let Some(index) = star else { return false };
                    p = index + 1;
                    retry += 1;
                    r = retry;
                }
            }
        }
        pattern[p..].iter().all(|character| *character == '*')
    }
    wildcard(pattern, resource)
        || pattern
            .strip_suffix(" *")
            .is_some_and(|prefix| wildcard(prefix, resource))
}

fn add_suggestion(suggestions: &mut Vec<PermissionRuleSuggestion>, key: PermissionRuleKey) {
    if let Some(suggestion) = suggestions.iter_mut().find(|preset| preset.key == key) {
        suggestion.enabled = true;
    } else {
        suggestions.push(PermissionRuleSuggestion { key, enabled: true });
    }
}

pub(super) fn sheet(workspace: Workspace) -> impl IntoView {
    let new = RwSignal::new(false);
    let busy = move || workspace.saving_permission_suggestions();
    let can_add = move || {
        workspace.configurable()
            && workspace
                .permission_suggestions
                .with(|state| matches!(state, Some(Ok(_))))
    };
    view! {
        <div class="flex flex-col gap-3" data-permission-suggestions>
            <div class="flex flex-wrap items-center justify-between gap-2">
                <div>
                    <h3 class="text-sm font-bold">"Suggestion presets"</h3>
                    <p class=NOTE>"Offer a rule when an approval request matches."</p>
                </div>
                <Show when=can_add>
                    <button type="button" class=BUTTON aria-expanded=move || new.get().to_string() on:click=move |_| new.update(|open| *open = !*open)>
                        <Glyph icon=icondata::LuPlus />
                        "New suggestion"
                    </button>
                </Show>
            </div>
            <Show when=move || new.get() && can_add()>
                {move || suggestion_form(workspace, new)}
            </Show>
            {move || match workspace.permission_suggestions.get() {
                None => loading("Reading suggestions…").into_any(),
                Some(Err(error)) => view! { <p class=super::ERROR>{error}</p> }.into_any(),
                Some(Ok(suggestions)) if suggestions.is_empty() => empty_state(icondata::LuSparkles, "No suggestion presets.").into_any(),
                Some(Ok(suggestions)) => suggestions.into_iter().map(|suggestion| suggestion_row(workspace, suggestion)).collect_view().into_any(),
            }}
            <Show when=busy>
                <p class=NOTE role="status">"Saving suggestions…"</p>
            </Show>
            <p class=format!("flex items-start gap-2 rounded-lg border border-line bg-sunken p-3 {NOTE}")>
                <Glyph icon=icondata::LuInfo />
                <span>"Suggestions don’t grant access. On a matching approval, a rule takes effect only if you choose its Always allow answer."</span>
            </p>
        </div>
    }
}

fn suggestion_row(workspace: Workspace, suggestion: PermissionRuleSuggestion) -> impl IntoView {
    let title = format!("{} {}", suggestion.key.action, suggestion.key.resource);
    let key = suggestion.key.clone();
    let editable = workspace.configurable();
    let enabled = suggestion.enabled;
    let runtime = suggestion.key.runtime;
    let takes = takes_runtime(key.action.as_str());
    let state_label = if enabled { "On" } else { "Off" };
    let disabled = move || workspace.saving_permission_suggestions();
    view! {
        <div class="flex min-w-0 flex-wrap items-center gap-2 border-b border-line pb-2" data-suggestion=title.clone()>
            <div class="min-w-0 flex-1 basis-36 wrap-anywhere">
                <p class="font-mono text-xs">{title.clone()}</p>
                <p class=NOTE>{move || runtime.as_ref().map_or_else(
                    || if takes { "Any machine".into() } else { "Daemon".into() },
                    |runtime| machine_scope(workspace, runtime),
                )}</p>
            </div>
            {if editable {
                let toggle = key.clone();
                view! {
                    <button
                        type="button" class=BUTTON disabled=disabled aria-pressed=enabled.to_string()
                        aria-label=format!("Offer {title} on matching approvals")
                        on:click=move |_| {
                            workspace.edit_permission_suggestions(|suggestions| {
                                if let Some(preset) = suggestions.iter_mut().find(|preset| preset.key == toggle) {
                                    preset.enabled = !preset.enabled;
                                }
                            });
                        }
                    >{state_label}</button>
                    <button
                        type="button" class=ICON_BUTTON disabled=disabled aria-label="Remove suggestion" title="Remove suggestion"
                        on:click=move |_| {
                            workspace.edit_permission_suggestions(|suggestions| suggestions.retain(|preset| preset.key != key));
                        }
                    ><Glyph icon=icondata::LuTrash2 /></button>
                }.into_any()
            } else {
                view! { <span class=NOTE>{state_label}</span> }.into_any()
            }}
        </div>
    }
}

fn suggestion_form(workspace: Workspace, new: RwSignal<bool>) -> impl IntoView {
    let default_runtime = workspace
        .selected
        .get_untracked()
        .and_then(|session| {
            untrack(|| {
                workspace.with_store(|store| {
                    let state = store.sessions.get(&session)?;
                    state
                        .runtime_attachments
                        .attachments()
                        .iter()
                        .map(|attachment| &attachment.runtime_id)
                        .chain(state.acp.runtime_id.as_ref())
                        .find(|runtime| runtime.as_str() != RuntimeId::GLOBAL)
                        .map(ToString::to_string)
                })
            })
        })
        .unwrap_or_default();
    let action = RwSignal::new(PermissionAction::READ.to_string());
    let runtime = RwSignal::new(default_runtime);
    let pattern = RwSignal::new(String::new());
    let actions = move || {
        workspace.permissions.with(|state| {
            permission_actions(
                state
                    .as_ref()
                    .and_then(|state| state.as_ref().ok())
                    .map(Vec::as_slice),
            )
        })
    };
    let runtimes = move || {
        workspace
            .runtimes
            .with(|listing| listing.as_ref().map(rule_runtimes).unwrap_or_default())
    };
    let takes = move || takes_runtime(&action.get());
    let rule = Memo::new(move |_| {
        let (action, runtime) = parse_rule_key(&action.get(), &runtime.get())?;
        let resource = resource_pattern(&pattern.get())?;
        Ok::<_, String>(PermissionRuleKey {
            action,
            runtime,
            resource,
        })
    });
    view! {
        <form class="flex flex-col gap-2 rounded-lg border border-line bg-sunken p-3" on:submit=move |event| {
            event.prevent_default();
            if let Ok(key) = rule.get_untracked() {
                workspace.edit_permission_suggestions(|suggestions| add_suggestion(suggestions, key));
                new.set(false);
            }
        }>
            <div class="flex flex-wrap gap-2">
                <label class="flex min-w-0 flex-1 basis-28 flex-col gap-1 text-xs font-semibold">
                    "Action"
                    <input class=format!("{FIELD} w-full min-w-0 font-normal") type="text" list="suggestion-action-options" required
                        autocomplete="off" autocapitalize="off" spellcheck="false"
                        prop:value=move || action.get() on:input=move |event| {
                            let value = event_target_value(&event);
                            if !takes_runtime(&value) { runtime.set(String::new()); }
                            action.set(value);
                        }
                    />
                </label>
                <datalist id="suggestion-action-options">
                    {move || actions().into_iter().map(|action| view! { <option value=action.to_string()></option> }).collect_view()}
                </datalist>
                <label class="flex min-w-0 flex-1 basis-28 flex-col gap-1 text-xs font-semibold">
                    "Machine (runtime ID)"
                    <input class=format!("{FIELD} w-full min-w-0 font-normal disabled:opacity-50") type="text" list="suggestion-runtime-options"
                        autocomplete="off" autocapitalize="off" spellcheck="false" disabled=move || !takes()
                        placeholder=move || if takes() { "Any machine" } else { "Daemon" }
                        prop:value=move || runtime.get() on:input=move |event| runtime.set(event_target_value(&event))
                    />
                </label>
                <datalist id="suggestion-runtime-options">
                    {move || runtimes().into_iter().map(|runtime| view! { <option value=runtime.to_string() label=machine_scope(workspace, &runtime)></option> }).collect_view()}
                </datalist>
            </div>
            <label class="flex min-w-0 flex-col gap-1 text-xs font-semibold">
                "Resource pattern"
                <input class=format!("{FIELD} w-full min-w-0 font-normal") type="text" placeholder="/tmp/123/*" required
                    autocomplete="off" autocapitalize="off" spellcheck="false"
                    prop:value=move || pattern.get() on:input=move |event| pattern.set(event_target_value(&event))
                />
            </label>
            {move || (!pattern.with(|pattern| pattern.is_empty())).then(|| rule.get().err()).flatten()
                .map(|error| view! { <p class=NOTE>{error}</p> })}
            <button type="submit" class=format!("{PRIMARY} self-end")
                disabled=move || rule.with(Result::is_err) || workspace.saving_permission_suggestions()
            >"Save suggestion"</button>
        </form>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_pending_resource_uses_permission_wildcards() {
        assert!(matches_resource("/tmp/123/*", "/tmp/123/456"));
        assert!(matches_resource("/tmp/*", "/tmp/123/456"));
        assert!(!matches_resource("/tmp/124/*", "/tmp/123/456"));
        assert!(matches_resource("git status *", "git status"));
        assert!(matches_resource("file?.txt", "fileé.txt"));
        assert!(matches_resource("*", "<permission-name-only>"));
        assert!(!matches_resource("<*>", "<permission-name-only>"));
    }

    #[test]
    fn approval_edits_cannot_escape_the_machine_scope() {
        let machine = RuntimeId::new("labpc").unwrap();
        assert!(action_fits_approval_scope(
            &PermissionAction::WRITE,
            Some(&machine)
        ));
        assert!(!action_fits_approval_scope(&PermissionAction::WRITE, None));
        assert!(action_fits_approval_scope(&PermissionAction::MESSAGE, None));
        assert!(!action_fits_approval_scope(
            &PermissionAction::MESSAGE,
            Some(&machine)
        ));
    }

    #[test]
    fn adding_an_existing_suggestion_reenables_only_the_exact_key() {
        let key = |runtime| PermissionRuleKey {
            action: PermissionAction::READ,
            runtime: RuntimeId::new(runtime).ok(),
            resource: resource_pattern("/tmp/*").unwrap(),
        };
        let mut suggestions = vec![PermissionRuleSuggestion {
            key: key("labpc"),
            enabled: false,
        }];
        add_suggestion(&mut suggestions, key("otherpc"));
        assert!(!suggestions[0].enabled);
        add_suggestion(&mut suggestions, key("labpc"));
        assert_eq!(suggestions.len(), 2);
        assert!(suggestions.iter().all(|suggestion| suggestion.enabled));
    }
}
