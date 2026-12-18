//! A cron job's or webhook's model and effort as an editor shows them
//! (`docs/site/specs/delegate-model-effort.md` section 8.4): the model's
//! choices, the levels of the model a template resolves to now, and the
//! level the stored effort number lands on. The user sees level names only;
//! picking one saves the middle of its band.

use cookie_agent_protocol::{
    AcpConfigOption, AgentDescriptor, AvailableModelDescriptor, JobModel, ModelKey,
    OnboardingModelEntry, OnboardingModelField, OnboardingStatus, effort_band_middle,
    effort_level_index,
};

use crate::acp;
use crate::effort::{self, Level, Levels};

/// The three names that stand for a configured model, in the order editors
/// list them.
pub const DEFAULT_MODEL_NAMES: [&str; 3] = ["default_model", "small_model", "utility_model"];

/// The ACP value that is the agent's own default effort, not a level.
const ACP_DEFAULT: &str = "default";

/// What `default_model`, `small_model`, and `utility_model` point to now:
/// each field's first model, for a client that has the configuration.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DefaultModels {
    entries: Vec<(&'static str, ModelKey)>,
}

impl DefaultModels {
    /// The fields' first models as `status` reports them; a field that is
    /// unset, or only refers to others in a loop, is left out.
    pub fn from_status(status: &OnboardingStatus) -> Self {
        let entries = [
            (OnboardingModelField::DefaultModel, "default_model"),
            (OnboardingModelField::SmallModel, "small_model"),
            (OnboardingModelField::UtilityModel, "utility_model"),
        ]
        .into_iter()
        .filter_map(|(field, name)| Some((name, first_model(status, &field, 0)?)))
        .collect();
        Self { entries }
    }

    /// The model `name` points to.
    pub fn get(&self, name: &str) -> Option<&ModelKey> {
        self.entries
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, key)| key)
    }
}

fn first_model(
    status: &OnboardingStatus,
    field: &OnboardingModelField,
    depth: usize,
) -> Option<ModelKey> {
    if depth > 4 {
        return None;
    }
    let entries: &Vec<OnboardingModelEntry> = match field {
        OnboardingModelField::DefaultModel => status.default_model.as_ref()?,
        OnboardingModelField::SmallModel => status.small_model.as_ref()?,
        OnboardingModelField::UtilityModel => status.utility_model.as_ref()?,
        OnboardingModelField::Unknown => return None,
    };
    let entry = entries.first()?;
    match (&entry.model, &entry.field) {
        (Some(model), _) => Some(model.clone()),
        (None, Some(field)) => first_model(status, field, depth + 1),
        (None, None) => None,
    }
}

/// One entry of a model picker: the text a template stores, and the line
/// that shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    /// The model text; empty for the agent's own models.
    pub value: String,
    pub label: String,
}

/// What a client knows to resolve a template's model: the models offered,
/// the agents, and what the default-model names point to.
#[derive(Clone, Copy, Debug, Default)]
pub struct JobModels<'a> {
    pub models: &'a [AvailableModelDescriptor],
    pub agents: &'a [AgentDescriptor],
    pub defaults: Option<&'a DefaultModels>,
}

impl<'a> JobModels<'a> {
    fn agent(&self, id: &str) -> Option<&'a AgentDescriptor> {
        self.agents.iter().find(|agent| agent.id.as_str() == id)
    }

    /// The options an ACP agent last offered, from the first runtime that
    /// has any.
    fn acp_options(agent: &'a AgentDescriptor) -> &'a [AcpConfigOption] {
        acp::offering_runtimes(agent)
            .into_iter()
            .find(|runtime| !runtime.options.is_empty())
            .map_or(&[], |runtime| runtime.options.as_slice())
    }

    fn model(&self, key: &ModelKey) -> Option<&'a AvailableModelDescriptor> {
        self.models.iter().find(|model| model.key == *key)
    }

    /// The model picker for `agent`: the agent's own models, then for a
    /// native agent the three names (with what each points to, when
    /// known) and the model keys, or for an ACP agent its own model values.
    /// A `current` value the list does not know stays, first, as it is.
    pub fn choices(&self, agent: &str, current: &str) -> Vec<ModelChoice> {
        let mut choices = vec![ModelChoice {
            value: String::new(),
            label: "the agent's own models".to_owned(),
        }];
        match self.agent(agent).filter(|agent| acp::is_acp(agent)) {
            Some(agent) => {
                if let Some(option) = acp::model_option(Self::acp_options(agent)) {
                    choices.extend(option.values.iter().map(|value| ModelChoice {
                        value: value.value.clone(),
                        label: if value.name.is_empty() {
                            value.value.clone()
                        } else {
                            value.name.clone()
                        },
                    }));
                }
            }
            None => {
                for name in DEFAULT_MODEL_NAMES {
                    let label = match self.defaults.and_then(|defaults| defaults.get(name)) {
                        Some(key) => format!("{name} ({key})"),
                        None => name.to_owned(),
                    };
                    choices.push(ModelChoice {
                        value: name.to_owned(),
                        label,
                    });
                }
                choices.extend(self.models.iter().map(|model| ModelChoice {
                    value: model.key.to_string(),
                    label: model.key.to_string(),
                }));
            }
        }
        if !current.is_empty() && !choices.iter().any(|choice| choice.value == current) {
            choices.insert(
                1,
                ModelChoice {
                    value: current.to_owned(),
                    label: current.to_owned(),
                },
            );
        }
        choices
    }

    /// The levels of the model `model` resolves to for `agent` now: an ACP
    /// agent's effort values; for a native one the levels of the model key,
    /// of the model a name points to, or, with no model, of the agent's
    /// first. `None` when nothing is known, such as an ACP agent that has
    /// not offered any.
    pub fn levels(&self, agent: &str, model: &str) -> Option<JobLevels> {
        let agent = self.agent(agent)?;
        if acp::is_acp(agent) {
            let option = acp::effort_option(Self::acp_options(agent))?;
            return Some(JobLevels {
                levels: effort::acp(option),
                acp: true,
            });
        }
        let model = model.trim();
        let key = if model.is_empty() {
            agent.resolved_fallback.first()?.model.clone()
        } else if DEFAULT_MODEL_NAMES.contains(&model) {
            self.defaults?.get(model)?.clone()
        } else {
            model.parse().ok()?
        };
        Some(JobLevels {
            levels: effort::native(self.model(&key)?),
            acp: false,
        })
    }

    /// The `level:` line of a text form for a template of `agent` with
    /// `model` text and stored `effort`: the level the number lands on, by
    /// ID, empty for the default level or when no levels are known.
    pub fn level_line(&self, agent: &str, model: &str, effort: Option<i64>) -> String {
        let (Some(effort), Some(levels)) = (effort, self.levels(agent, model)) else {
            return String::new();
        };
        levels
            .selected(Some(effort))
            .filter(|level| !levels.is_default(level))
            .map_or_else(String::new, |level| level.id.clone())
    }

    /// The effort a form's `level:` line says. A line left as
    /// [`Self::level_line`] showed it for the form as opened (`shown`)
    /// keeps the stored number, which maps onto whatever model the form
    /// now names; any other is looked up by name on that model's levels and
    /// saved as its band's middle, and refused, listing the levels, when it
    /// is none.
    pub fn effort_from_line(
        &self,
        agent: &str,
        model: &str,
        line: &str,
        shown: &str,
        stored: Option<i64>,
    ) -> Result<Option<i64>, String> {
        let line = line.trim();
        if line == shown.trim() {
            return Ok(stored);
        }
        if line.is_empty() {
            return Ok(None);
        }
        match self.levels(agent, model) {
            Some(levels) => levels.effort_named(line),
            None => Err(format!(
                "`{line}` is not a level: no levels are known for this model"
            )),
        }
    }

    /// The comment lines a text form shows above `model:` and `level:`:
    /// what each takes, with the model's levels.
    pub fn form_help(&self, agent: &str, model: &str) -> String {
        let choices = self.choices(agent, model);
        let values: Vec<&str> = choices
            .iter()
            .map(|choice| choice.value.as_str())
            .filter(|value| !value.is_empty())
            .collect();
        let shown = if values.len() > 8 {
            format!("{}, ...", values[..8].join(", "))
        } else {
            values.join(", ")
        };
        let levels = match self.levels(agent, model) {
            Some(levels) if levels.choosable() => levels.names().join(", "),
            _ => "none known".to_owned(),
        };
        format!(
            "model is empty for the agent's own models, or one of: {shown}.\n\
             #   level is one of this model's levels ({levels}); empty is its default.",
        )
    }

    /// A template's model as lists show it: the model, then the level its
    /// effort lands on (`small_model · medium`); never the number. `None`
    /// with neither.
    pub fn reading(&self, agent: &str, model: &JobModel) -> Option<String> {
        let text = model.model.as_deref().unwrap_or("").trim();
        let level = model.effort.and_then(|effort| {
            let levels = self.levels(agent, text)?;
            Some(levels.selected(Some(effort))?.label.clone())
        });
        match (text.is_empty(), level) {
            (true, None) => None,
            (true, Some(level)) => Some(level),
            (false, None) => Some(text.to_owned()),
            (false, Some(level)) => Some(format!("{text} · {level}")),
        }
    }
}

/// The levels a template's model offers, with what the effort number means
/// on them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobLevels {
    pub levels: Levels,
    acp: bool,
}

impl JobLevels {
    /// Whether `level` is the default one: a native model's default
    /// variant, or an ACP agent's `default`. It saves no effort.
    fn is_default(&self, level: &Level) -> bool {
        if self.acp {
            level.id == ACP_DEFAULT
        } else {
            self.levels.default.as_deref() == Some(level.id.as_str())
        }
    }

    /// The levels the number is laid over, from least to most thinking.
    fn scale(&self) -> Vec<&Level> {
        self.levels
            .levels
            .iter()
            .filter(|level| !(self.acp && level.id == ACP_DEFAULT))
            .collect()
    }

    /// Whether there is anything to choose: two levels or more on the
    /// scale.
    pub fn choosable(&self) -> bool {
        self.scale().len() >= 2
    }

    /// The level to show selected for `effort`: the one the number lands
    /// on, else the default level. `None` when neither is known.
    pub fn selected(&self, effort: Option<i64>) -> Option<&Level> {
        let scale = self.scale();
        let landed = effort
            .and_then(|effort| effort_level_index(effort, scale.len()))
            .and_then(|index| scale.get(index).copied());
        landed.or_else(|| {
            self.levels
                .levels
                .iter()
                .find(|level| self.is_default(level))
        })
    }

    /// The effort to save when the user picks the level with `id`: the
    /// middle of its band, or none for the default level. `None` for an id
    /// that is not a level too, so callers check it with [`Self::named`] first.
    pub fn effort_of(&self, id: &str) -> Option<i64> {
        let level = self.levels.levels.iter().find(|level| level.id == id)?;
        if self.is_default(level) {
            return None;
        }
        let scale = self.scale();
        let index = scale.iter().position(|candidate| candidate.id == id)?;
        effort_band_middle(index, scale.len())
    }

    /// The level named `name`, by ID or label, ignoring case.
    pub fn named(&self, name: &str) -> Option<&Level> {
        let name = name.trim();
        self.levels.levels.iter().find(|level| {
            level.id.eq_ignore_ascii_case(name) || level.label.eq_ignore_ascii_case(name)
        })
    }

    /// The level names, for a refusal.
    pub fn names(&self) -> Vec<&str> {
        self.levels
            .levels
            .iter()
            .map(|level| level.id.as_str())
            .collect()
    }

    /// The effort for the level named `name`, saved as its band's middle;
    /// an error listing the levels for a name that is none. An empty name
    /// is the default level.
    pub fn effort_named(&self, name: &str) -> Result<Option<i64>, String> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        if !self.choosable() {
            return Err(format!(
                "`{name}` is not a level: this model has no levels to choose from"
            ));
        }
        let Some(level) = self.named(name) else {
            return Err(format!(
                "`{name}` is not a level of this model: {}",
                self.names().join(", ")
            ));
        };
        Ok(self.effort_of(&level.id.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_agent_protocol::{AcpConfigValue, ModelSelection};

    fn levels(ids: &[&str], default: Option<&str>) -> JobLevels {
        JobLevels {
            levels: Levels {
                name: "Effort",
                levels: ids
                    .iter()
                    .map(|id| Level {
                        id: (*id).to_owned(),
                        label: id.to_uppercase(),
                        description: None,
                    })
                    .collect(),
                default: default.map(ToOwned::to_owned),
                scale: true,
                toggle: false,
            },
            acp: false,
        }
    }

    fn acp_levels(ids: &[&str]) -> JobLevels {
        let option = AcpConfigOption {
            id: "effort".to_owned(),
            name: "Effort".to_owned(),
            kind: Default::default(),
            description: None,
            category: Some("thought_level".to_owned()),
            current_value: "default".to_owned(),
            values: ids
                .iter()
                .map(|id| AcpConfigValue {
                    value: (*id).to_owned(),
                    name: (*id).to_owned(),
                    description: None,
                })
                .collect(),
        };
        JobLevels {
            levels: effort::acp(&option),
            acp: true,
        }
    }

    fn id(level: Option<&Level>) -> Option<&str> {
        level.map(|level| level.id.as_str())
    }

    #[test]
    fn picking_a_level_saves_the_middle_of_its_band() {
        let five = levels(&["minimal", "low", "medium", "high", "max"], Some("medium"));
        assert_eq!(five.effort_of("minimal"), Some(6));
        assert_eq!(five.effort_of("low"), Some(25));
        assert_eq!(five.effort_of("medium"), None);
        assert_eq!(five.effort_of("high"), Some(75));
        assert_eq!(five.effort_of("max"), Some(94));
        let two = levels(&["off", "on"], Some("on"));
        assert_eq!(two.effort_of("off"), Some(25));
        assert_eq!(two.effort_of("on"), None);
        let four = levels(&["low", "medium", "high", "xhigh"], Some("medium"));
        assert_eq!(four.effort_of("xhigh"), effort_band_middle(3, 4));
        assert_eq!(four.effort_of("nope"), None);
    }

    #[test]
    fn a_number_selects_the_level_it_lands_on_else_the_default() {
        let five = levels(&["minimal", "low", "medium", "high", "max"], Some("medium"));
        assert_eq!(id(five.selected(Some(25))), Some("low"));
        assert_eq!(id(five.selected(Some(94))), Some("max"));
        assert_eq!(id(five.selected(Some(0))), Some("minimal"));
        assert_eq!(id(five.selected(None)), Some("medium"));
        assert_eq!(id(five.selected(Some(-1))), Some("medium"));
        let no_default = levels(&["low", "high"], None);
        assert_eq!(id(no_default.selected(None)), None);
        assert_eq!(id(no_default.selected(Some(75))), Some("high"));
        let two = levels(&["off", "on"], Some("on"));
        assert_eq!(id(two.selected(Some(25))), Some("off"));
        assert_eq!(id(two.selected(Some(75))), Some("on"));
    }

    #[test]
    fn a_picked_level_is_selected_again() {
        for count in [2, 4, 5] {
            let ids: Vec<String> = (0..count).map(|index| format!("l{index}")).collect();
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let all = levels(&refs, None);
            for name in &refs {
                let saved = all.effort_of(name);
                assert_eq!(id(all.selected(saved)), Some(*name));
            }
        }
    }

    #[test]
    fn an_acp_agents_default_is_no_level_and_saves_nothing() {
        let agent = acp_levels(&["default", "low", "medium", "high"]);
        assert_eq!(agent.scale().len(), 3);
        assert_eq!(agent.effort_of("default"), None);
        assert_eq!(agent.effort_of("low"), effort_band_middle(0, 3));
        assert_eq!(agent.effort_of("high"), effort_band_middle(2, 3));
        assert_eq!(id(agent.selected(None)), Some("default"));
        assert_eq!(id(agent.selected(Some(50))), Some("medium"));
        assert!(agent.choosable());
    }

    #[test]
    fn one_level_or_none_is_nothing_to_choose() {
        assert!(!levels(&["only"], Some("only")).choosable());
        assert!(!levels(&[], None).choosable());
        assert!(!acp_levels(&["default", "low"]).choosable());
        assert_eq!(levels(&["only"], None).effort_of("only"), None);
    }

    #[test]
    fn a_level_is_found_by_name_and_an_unknown_one_lists_the_levels() {
        let three = levels(&["low", "medium", "high"], Some("medium"));
        assert_eq!(three.effort_named("HIGH"), Ok(effort_band_middle(2, 3)));
        assert_eq!(three.effort_named(" low "), Ok(effort_band_middle(0, 3)));
        assert_eq!(three.effort_named("medium"), Ok(None));
        assert_eq!(three.effort_named(""), Ok(None));
        let none = levels(&[], None);
        let error = none.effort_named("high").expect_err("no levels");
        assert!(error.contains("no levels"), "{error}");
        let error = three.effort_named("ultra").expect_err("unknown");
        assert!(error.contains("low, medium, high"), "{error}");
    }

    fn native_agent(id: &str, first: &str) -> AgentDescriptor {
        AgentDescriptor {
            id: cookie_agent_protocol::AgentId::new(id).expect("agent"),
            preset: None,
            description: "An agent".to_owned(),
            mode: cookie_agent_protocol::AgentMode::All,
            enabled: true,
            runnable_as_root: true,
            resolved_fallback: vec![ModelSelection {
                model: first.parse().expect("model key"),
                variant: None,
            }],
            delegation_targets: Vec::new(),
            runtime: None,
            runtimes: Vec::new(),
            unset_models: Vec::new(),
            official: false,
            official_version: None,
            unavailable: None,
        }
    }

    fn acp_agent(id: &str, options: Vec<AcpConfigOption>) -> AgentDescriptor {
        let mut agent = native_agent(id, "acp/claude");
        agent.runtimes = vec![cookie_agent_protocol::AgentRuntime {
            runtime_id: cookie_agent_protocol::RuntimeId::new("local").expect("runtime"),
            agent: agent.id.clone(),
            available: true,
            options,
            input_media: Vec::new(),
        }];
        agent
    }

    fn option(category: &str, values: &[&str]) -> AcpConfigOption {
        AcpConfigOption {
            id: category.to_owned(),
            name: category.to_owned(),
            kind: Default::default(),
            description: None,
            category: Some(category.to_owned()),
            current_value: values[0].to_owned(),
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

    fn effort_model(key: &str, ids: &[&str], default: &str) -> AvailableModelDescriptor {
        let variants: Vec<_> = ids
            .iter()
            .map(|id| (*id, cookie_agent_protocol::VariantOrigin::ModelsDevEffort))
            .collect();
        let mut model = effort::tests::model(&variants, ids, Some(default));
        model.key = key.parse().expect("model key");
        model
    }

    #[test]
    fn a_name_resolves_to_its_fields_first_model_and_no_model_to_the_agents() {
        let models = [
            effort_model("a/small", &["low", "high"], "low"),
            effort_model("a/big", &["low", "medium", "high"], "medium"),
        ];
        let agents = [native_agent("builder", "a/big")];
        let status = OnboardingStatus {
            small_model: Some(vec![OnboardingModelEntry {
                model: Some("a/small".parse().expect("key")),
                field: None,
                variant: None,
            }]),
            utility_model: Some(vec![OnboardingModelEntry {
                model: None,
                field: Some(OnboardingModelField::SmallModel),
                variant: None,
            }]),
            ..OnboardingStatus::default()
        };
        let defaults = DefaultModels::from_status(&status);
        let known = JobModels {
            models: &models,
            agents: &agents,
            defaults: Some(&defaults),
        };
        let ids = |levels: Option<JobLevels>| {
            levels.map(|levels| {
                levels
                    .names()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            ids(known.levels("builder", "small_model")),
            Some(vec!["low".into(), "high".into()])
        );
        assert_eq!(
            ids(known.levels("builder", "utility_model")),
            Some(vec!["low".into(), "high".into()])
        );
        assert_eq!(
            ids(known.levels("builder", "a/big")).map(|ids| ids.len()),
            Some(3)
        );
        assert_eq!(
            ids(known.levels("builder", "")).map(|ids| ids.len()),
            Some(3)
        );
        // `default_model` is not set here, and an unknown key has no levels.
        assert_eq!(known.levels("builder", "default_model"), None);
        assert_eq!(known.levels("builder", "a/missing"), None);
        assert_eq!(known.levels("nobody", ""), None);
        // Without the configuration a name has no levels.
        let bare = JobModels {
            models: &models,
            agents: &agents,
            defaults: None,
        };
        assert_eq!(bare.levels("builder", "small_model"), None);
    }

    #[test]
    fn the_picker_lists_names_then_keys_and_keeps_a_value_it_does_not_know() {
        let models = [effort_model("a/small", &["low", "high"], "low")];
        let agents = [native_agent("builder", "a/small")];
        let known = JobModels {
            models: &models,
            agents: &agents,
            defaults: None,
        };
        let values = |choices: Vec<ModelChoice>| {
            choices
                .into_iter()
                .map(|choice| choice.value)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values(known.choices("builder", "")),
            [
                "",
                "default_model",
                "small_model",
                "utility_model",
                "a/small"
            ]
        );
        // An agent's own value stays, right after "the agent's own models".
        assert_eq!(
            values(known.choices("builder", "x/gone"))[..2],
            ["", "x/gone"]
        );
        assert_eq!(values(known.choices("builder", "small_model")).len(), 5);
    }

    #[test]
    fn an_acp_agent_offers_its_own_models_and_effort_values() {
        let agents = [acp_agent(
            "claude",
            vec![
                option("model", &["opus", "sonnet"]),
                option("thought_level", &["default", "low", "medium", "high"]),
            ],
        )];
        let known = JobModels {
            models: &[],
            agents: &agents,
            defaults: None,
        };
        let values: Vec<_> = known
            .choices("claude", "")
            .into_iter()
            .map(|choice| choice.value)
            .collect();
        assert_eq!(values, ["", "opus", "sonnet"]);
        let levels = known.levels("claude", "opus").expect("levels");
        assert!(levels.choosable());
        assert_eq!(levels.effort_of("default"), None);
        // An agent that has not offered its options has no levels.
        let silent = [acp_agent("claude", Vec::new())];
        let known = JobModels {
            models: &[],
            agents: &silent,
            defaults: None,
        };
        assert_eq!(known.levels("claude", ""), None);
        assert_eq!(known.choices("claude", "opus").len(), 2);
    }

    #[test]
    fn a_list_reading_names_the_model_and_level_never_the_number() {
        let models = [effort_model(
            "a/small",
            &["low", "medium", "high"],
            "medium",
        )];
        let agents = [native_agent("builder", "a/small")];
        let known = JobModels {
            models: &models,
            agents: &agents,
            defaults: None,
        };
        let model = |model: Option<&str>, effort| JobModel {
            model: model.map(ToOwned::to_owned),
            effort,
        };
        assert_eq!(
            known.reading("builder", &model(Some("a/small"), Some(94))),
            Some("a/small · HIGH".to_owned())
        );
        assert_eq!(
            known.reading("builder", &model(Some("a/small"), None)),
            Some("a/small".to_owned())
        );
        assert_eq!(
            known.reading("builder", &model(None, Some(6))),
            Some("LOW".to_owned())
        );
        assert_eq!(known.reading("builder", &model(None, None)), None);
        // No levels known: the model alone, still no number.
        assert_eq!(
            known.reading("builder", &model(Some("small_model"), Some(25))),
            Some("small_model".to_owned())
        );
    }

    #[test]
    fn a_text_form_keeps_the_number_unless_the_level_line_changes() {
        let models = [
            effort_model("a/five", &["l0", "l1", "l2", "l3", "l4"], "l2"),
            effort_model("a/two", &["off", "on"], "on"),
        ];
        let agents = [native_agent("builder", "a/five")];
        let known = JobModels {
            models: &models,
            agents: &agents,
            defaults: None,
        };
        assert_eq!(known.level_line("builder", "a/five", Some(75)), "l3");
        assert_eq!(known.level_line("builder", "a/five", None), "");
        assert_eq!(known.level_line("builder", "a/five", Some(50)), "");
        // Left as shown: the number stays, even on another model.
        assert_eq!(
            known.effort_from_line("builder", "a/two", "l3", "l3", Some(75)),
            Ok(Some(75))
        );
        // Changed: looked up on the model the form names now.
        assert_eq!(
            known.effort_from_line("builder", "a/two", "off", "l3", Some(75)),
            Ok(Some(25))
        );
        assert_eq!(
            known.effort_from_line("builder", "a/two", "", "l3", Some(75)),
            Ok(None)
        );
        let error = known
            .effort_from_line("builder", "a/two", "l3", "", None)
            .expect_err("not a level of a/two");
        assert!(error.contains("off, on"), "{error}");
    }
}
