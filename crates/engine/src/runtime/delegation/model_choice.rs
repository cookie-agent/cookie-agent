//! The `model` and `effort` of a delegation
//! (`docs/site/specs/delegate-model-effort.md` sections 4 and 5): the chain
//! a native child runs on, the level each of its models runs at, and what an
//! ACP child's own options take.

use cookie_agent_config::ModelField;
use cookie_agent_identity::ModelKey;
use cookie_agent_protocol::{
    AcpConfigOption, AvailableModelDescriptor, ModelSelection, effort_level_index,
};

use crate::policy::pick_first;
use crate::runtime_snapshot::{ModelVariables, PublishedRuntime, selection_available};

/// The three names a `model` may be besides a model key.
const NAMES: &str = "`default_model`, `small_model`, or `utility_model`";

fn descriptor<'a>(
    runtime: &'a PublishedRuntime,
    model: &ModelKey,
) -> Option<&'a AvailableModelDescriptor> {
    runtime
        .result
        .snapshot
        .models
        .iter()
        .find(|descriptor| &descriptor.key == model)
}

/// The model `key` names when it is live: any enabled, available model of
/// any connected provider.
fn live_descriptor<'a>(
    runtime: &'a PublishedRuntime,
    key: &ModelKey,
) -> Option<&'a AvailableModelDescriptor> {
    descriptor(runtime, key).filter(|_| {
        runtime.models.model(key).is_some_and(|model| {
            model.model.status == cookie_agent_models::compiler::CompiledModelStatus::Available
        })
    })
}

/// The chain a native child runs on: `base`, the agent's own (or its
/// parent's inherited) chain, with what `model` names moved to its front,
/// first wins (section 4.3). `Err` says what was wrong and what is taken.
pub(crate) fn native_chain(
    runtime: &PublishedRuntime,
    variables: ModelVariables<'_>,
    base: Vec<ModelSelection>,
    model: Option<&str>,
) -> Result<Vec<ModelSelection>, String> {
    let Some(written) = model.map(str::trim) else {
        return Ok(base);
    };
    if let Some(field) = ModelField::from_name(written) {
        let mut unset = Vec::new();
        let named = variables.selections(&runtime.models, field, None, &mut unset);
        if !unset.is_empty() {
            return Err(format!(
                "`{}` is not set in config.toml, so it names no model. Pass a model key instead (`list_agents` lists every model), or leave `model` out.",
                unset[0]
            ));
        }
        let named = named
            .into_iter()
            .filter(|selection| selection_available(&runtime.models, selection))
            .collect::<Vec<_>>();
        if named.is_empty() {
            return Err(format!(
                "none of the models `{written}` lists is available now. Pass a model key instead (`list_agents` lists every model)."
            ));
        }
        let rest = base
            .into_iter()
            .filter(|candidate| !named.iter().any(|front| front.model == candidate.model));
        return Ok(named.iter().cloned().chain(rest).collect());
    }
    let Some((key, live)) = written
        .parse::<ModelKey>()
        .ok()
        .and_then(|key| live_descriptor(runtime, &key).map(|live| (key.clone(), live)))
    else {
        return Err(unknown_model(runtime, written));
    };
    let front = base
        .iter()
        .find(|candidate| candidate.model == key)
        .cloned()
        .unwrap_or_else(|| ModelSelection {
            model: key,
            variant: live.default_variant.clone(),
        });
    Ok(pick_first(&front, base.into_iter()))
}

/// The error for a `model` that is no connected model: the closest ones and
/// where the rest are listed (section 7.3).
fn unknown_model(runtime: &PublishedRuntime, written: &str) -> String {
    let closest = closest_models(runtime, written);
    let closest = if closest.is_empty() {
        String::new()
    } else {
        format!(" Closest: {}.", closest.join(", "))
    };
    format!(
        "`{written}` is not a connected model.{closest} Pass one of them, {NAMES}; `list_agents` lists every model."
    )
}

/// The live models nearest to `written`: those of the same provider, or of
/// the same model name under another provider, the ones whose names relate
/// to it first.
fn closest_models(runtime: &PublishedRuntime, written: &str) -> Vec<String> {
    const MOST: usize = 6;
    let (provider, name) = match written.split_once('/') {
        Some((provider, name)) => (Some(provider), name),
        None => (None, written),
    };
    let name = name.to_ascii_lowercase();
    let mut found = runtime
        .result
        .snapshot
        .models
        .iter()
        .filter(|candidate| live_descriptor(runtime, &candidate.key).is_some())
        .filter_map(|candidate| {
            let key = candidate.key.to_string();
            let (candidate_provider, candidate_name) = key.split_once('/')?;
            let candidate_name = candidate_name.to_ascii_lowercase();
            let same_provider = provider == Some(candidate_provider);
            let same_name = !name.is_empty() && candidate_name == name;
            let related = !name.is_empty()
                && (candidate_name.contains(&name) || name.contains(&candidate_name));
            if !(same_provider || same_name) {
                return None;
            }
            let rank = match (same_name, related) {
                (true, _) => 0,
                (false, true) => 1,
                (false, false) => 2,
            };
            Some((rank, key))
        })
        .collect::<Vec<_>>();
    found.sort();
    found.into_iter().map(|(_, key)| key).take(MOST).collect()
}

/// Maps `effort` over each model of `chain` on that model's own levels
/// (section 5.1). A negative effort, a model with fewer than two levels, or
/// an effort out of range leaves a selection as it is.
pub(crate) fn apply_effort(runtime: &PublishedRuntime, chain: &mut [ModelSelection], effort: i64) {
    for selection in chain {
        if let Some(variant) = level_for(runtime, &selection.model, effort) {
            selection.variant = Some(variant);
        }
    }
}

/// The variant `effort` picks on `model`'s own levels, in the order the
/// clients' effort control lists them.
fn level_for(
    runtime: &PublishedRuntime,
    model: &ModelKey,
    effort: i64,
) -> Option<cookie_agent_protocol::VariantId> {
    let levels = descriptor(runtime, model)?.ordered_variants();
    let index = effort_level_index(effort, levels.len())?;
    levels.get(index).map(|level| level.id.clone())
}

/// The levels of `model`, least thinking first, by their IDs.
pub(crate) fn level_names(runtime: &PublishedRuntime, model: &ModelKey) -> Vec<String> {
    descriptor(runtime, model).map_or_else(Vec::new, |descriptor| {
        descriptor
            .ordered_variants()
            .into_iter()
            .map(|level| level.id.to_string())
            .collect()
    })
}

/// Why `model` is not a value an ACP agent takes, from the values its model
/// option offers (`options`, empty when none are known yet, when anything
/// else is accepted and tried at start): a cookie model or one of the three
/// names is refused, as is a value the agent's own list lacks (section 4.2).
pub(crate) fn check_acp_model(
    runtime: &PublishedRuntime,
    agent: &str,
    model: &str,
    options: &[AcpConfigOption],
) -> Result<(), String> {
    let written = model.trim();
    let cookie_model = ModelField::from_name(written).is_some()
        || written
            .parse::<ModelKey>()
            .ok()
            .is_some_and(|key| live_descriptor(runtime, &key).is_some());
    let offered = crate::runtime::acp::options::model_option(options);
    let values = || {
        offered.map_or_else(String::new, |option| {
            option
                .values
                .iter()
                .map(|value| value.value.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
    };
    if cookie_model {
        let own = if options.is_empty() {
            "its own model values, which `list_agents` lists".to_owned()
        } else {
            format!("only its own model values: {}", values())
        };
        return Err(format!(
            "`{written}` is a cookie model, which ACP agent `{agent}` cannot run; it takes {own}."
        ));
    }
    if options.is_empty() {
        return Ok(());
    }
    match offered {
        None => Err(format!(
            "ACP agent `{agent}` offers no model option, so `model` cannot be set for it; leave it out."
        )),
        Some(option) if option.values.iter().any(|value| value.value == written) => Ok(()),
        Some(_) => Err(format!(
            "ACP agent `{agent}` takes no model `{written}`. Its models: {}.",
            values()
        )),
    }
}

/// The values of an ACP agent's effort option that are levels: all but one
/// named `default`, the agent's own default (section 5.1).
pub(crate) fn acp_levels(option: &AcpConfigOption) -> Vec<&str> {
    option
        .values
        .iter()
        .map(|value| value.value.as_str())
        .filter(|value| *value != "default")
        .collect()
}

/// The ACP effort value `effort` picks; `None` for a negative effort or
/// fewer than two levels, which leave the agent's own default.
pub(crate) fn acp_effort_value(option: &AcpConfigOption, effort: i64) -> Option<String> {
    let levels = acp_levels(option);
    let index = effort_level_index(effort, levels.len())?;
    levels.get(index).map(|level| (*level).to_owned())
}

impl crate::runtime::Engine {
    /// The line a delegation's result and its background acknowledgement
    /// open with: the model and level the child started on, and the effort
    /// number with the level list when one was given (section 7.4). `None`
    /// when the child cannot be read.
    pub(crate) fn delegate_started_line(
        &self,
        handle: &crate::delegation_api::DelegateHandle,
        model: Option<&str>,
        effort: Option<i64>,
    ) -> Option<String> {
        let child = self.inner.store.get(handle.child_session_id).ok()?;
        let label = child
            .meta
            .short_id
            .clone()
            .unwrap_or_else(|| handle.child_session_id.to_string());
        let started = handle.child_run_id.is_some() || child.log.last_run_started().is_some();
        let (verb, tense) = if started {
            ("started", "started")
        } else {
            ("is queued to start", "starts")
        };
        let first = child
            .creation_agent
            .selected_suffix()
            .first()?
            .selection
            .clone();
        if first.model.provider_id().as_str() == cookie_agent_protocol::ACP_MODEL_PROVIDER {
            // An ACP agent's session answers for itself once it started.
            let outcome = self
                .inner
                .delegation
                .acp_choices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&handle.child_session_id)
                .cloned();
            return Some(match (outcome, model, effort) {
                (Some(outcome), _, _) => format!("Subagent {label} {verb} {outcome}"),
                (None, None, None | Some(..0)) => format!("Subagent {label} {verb}."),
                (None, model, effort) => format!(
                    "Subagent {label} {verb}. When its agent {tense} it tries{}{}.",
                    model.map_or_else(String::new, |model| format!(" model `{model}`")),
                    effort
                        .filter(|effort| *effort >= 0)
                        .map_or_else(String::new, |effort| format!(" effort {effort}")),
                ),
            });
        }
        let runtime = self.current_runtime();
        let level = first
            .variant
            .as_ref()
            .map_or_else(String::new, |variant| format!(" at {variant}"));
        let asked = match effort.filter(|effort| *effort >= 0) {
            None => String::new(),
            Some(effort) => {
                let levels = level_names(&runtime, &first.model);
                if levels.len() < 2 {
                    format!(
                        " (effort {effort}; the model has {} level, so it runs as it would without effort)",
                        if levels.is_empty() { "no" } else { "one" }
                    )
                } else {
                    format!(" (effort {effort} of {})", levels.join(", "))
                }
            }
        };
        Some(format!(
            "Subagent {label} {verb} on {}{level}{asked}.",
            first.model
        ))
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::AcpConfigValue;

    use super::*;

    fn option(values: &[&str]) -> AcpConfigOption {
        AcpConfigOption {
            kind: Default::default(),
            id: "effort".to_owned(),
            name: "effort".to_owned(),
            description: None,
            category: Some("thought_level".to_owned()),
            current_value: values.first().copied().unwrap_or_default().to_owned(),
            values: values
                .iter()
                .map(|value| AcpConfigValue {
                    value: (*value).to_owned(),
                    name: (*value).to_owned(),
                    description: None,
                })
                .collect(),
        }
    }

    #[test]
    fn an_acp_list_leaves_out_default_and_maps_over_the_rest() {
        let option = option(&["default", "low", "medium", "high", "xhigh", "max"]);
        assert_eq!(
            acp_levels(&option),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(acp_effort_value(&option, 0).as_deref(), Some("low"));
        assert_eq!(acp_effort_value(&option, 75).as_deref(), Some("xhigh"));
        assert_eq!(acp_effort_value(&option, 100).as_deref(), Some("max"));
        assert_eq!(acp_effort_value(&option, -1), None);
    }

    #[test]
    fn an_acp_agent_with_one_level_or_none_is_left_alone() {
        assert_eq!(acp_effort_value(&option(&["default", "high"]), 50), None);
        assert_eq!(acp_effort_value(&option(&["default"]), 50), None);
        assert_eq!(acp_effort_value(&option(&[]), 50), None);
    }
}
