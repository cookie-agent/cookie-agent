//! Filters and additive arithmetic shared by every part of Usage.

use std::{cmp::Ordering, collections::BTreeMap};

use cookie_agent_protocol::{
    AgentId, ModelKey, ProjectId, ProviderId, WorkspaceUsageRow, WorkspaceUsageTotals,
};
use jiff::{Span, civil::Date};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Range {
    Week,
    Month,
}

impl Range {
    pub fn days(self) -> u8 {
        match self {
            Self::Week => 7,
            Self::Month => 30,
        }
    }

    pub fn step(self) -> usize {
        match self {
            Self::Week => 1,
            Self::Month => 5,
        }
    }

    pub fn start(self, today: Date) -> Option<Date> {
        today.checked_sub(Span::new().days(self.days() - 1)).ok()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) enum Project {
    #[default]
    All,
    Unassigned,
    Named(ProjectId),
}

impl Project {
    pub fn from_value(value: &str) -> Self {
        match value {
            "unassigned" => Self::Unassigned,
            "all" => Self::All,
            value => value
                .strip_prefix('@')
                .unwrap_or(value)
                .parse()
                .map_or(Self::All, Self::Named),
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Self::All => "all",
            Self::Unassigned => "unassigned",
            Self::Named(id) if id.as_str() == "all" => "@all",
            Self::Named(id) if id.as_str() == "unassigned" => "@unassigned",
            Self::Named(id) => id.as_str(),
        }
    }

    fn includes(&self, project: Option<&ProjectId>) -> bool {
        match self {
            Self::All => true,
            Self::Unassigned => project.is_none(),
            Self::Named(named) => project == Some(named),
        }
    }
}

/// Native provider IDs and ACP agent IDs have separate namespaces. At present
/// only ACP rows omit the model; the executing agent is the reporting source.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Provider {
    Native(ProviderId),
    Acp(AgentId),
}

impl Provider {
    pub fn of(row: &WorkspaceUsageRow) -> Self {
        row.model.as_ref().map_or_else(
            || Self::Acp(row.agent.clone()),
            |model| Self::Native(model.provider_id()),
        )
    }

    pub fn from_value(value: &str) -> Option<Self> {
        let (kind, id) = value.split_once(':')?;
        match kind {
            "native" => id.parse().ok().map(Self::Native),
            "acp" => id.parse().ok().map(Self::Acp),
            _ => None,
        }
    }

    pub fn value(&self) -> String {
        match self {
            Self::Native(id) => format!("native:{id}"),
            Self::Acp(id) => format!("acp:{id}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Native(id) => id.to_string(),
            Self::Acp(id) => format!("{id} (ACP)"),
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Filters {
    pub project: Project,
    pub provider: Option<Provider>,
}

/// Absent observations never become recorded zeroes. Individual sums can
/// be partial: e.g. fresh input only where the daemon could derive it.
fn add_optional<T: Copy>(left: &mut Option<T>, right: Option<T>, add: impl Fn(T, T) -> T) {
    if let Some(right) = right {
        *left = Some(left.map_or(right, |left| add(left, right)));
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Totals(pub WorkspaceUsageTotals);

impl Totals {
    fn add(&mut self, other: &WorkspaceUsageTotals) {
        let a = &mut self.0;
        a.completions = a.completions.saturating_add(other.completions);
        a.token_reports = a.token_reports.saturating_add(other.token_reports);
        a.priced = a.priced.saturating_add(other.priced);
        a.unpriced = a.unpriced.saturating_add(other.unpriced);
        a.not_reported = a.not_reported.saturating_add(other.not_reported);
        a.cache_rate_read_tokens = a
            .cache_rate_read_tokens
            .saturating_add(other.cache_rate_read_tokens);
        a.cache_rate_input_tokens = a
            .cache_rate_input_tokens
            .saturating_add(other.cache_rate_input_tokens);
        for (left, right) in [
            (&mut a.input_tokens, other.input_tokens),
            (&mut a.output_tokens, other.output_tokens),
            (&mut a.fresh_input_tokens, other.fresh_input_tokens),
            (&mut a.cache_read_tokens, other.cache_read_tokens),
            (&mut a.cache_write_tokens, other.cache_write_tokens),
            (&mut a.reasoning_tokens, other.reasoning_tokens),
        ] {
            add_optional(left, right, u64::saturating_add);
        }
        add_optional(
            &mut a.estimated_cost_usd,
            other.estimated_cost_usd,
            |a, b| a + b,
        );
        add_optional(&mut a.reported_cost_usd, other.reported_cost_usd, |a, b| {
            a + b
        });
    }

    pub fn cost(&self) -> Option<f64> {
        let mut cost = self.0.estimated_cost_usd;
        add_optional(&mut cost, self.0.reported_cost_usd, |a, b| a + b);
        cost
    }

    pub fn tokens(&self) -> Option<u64> {
        let mut tokens = self.0.input_tokens;
        add_optional(&mut tokens, self.0.output_tokens, u64::saturating_add);
        tokens
    }

    pub fn cache_rate(&self) -> Option<f64> {
        ratio(
            self.0.cache_rate_read_tokens,
            self.0.cache_rate_input_tokens,
        )
    }

    pub fn coverage(&self) -> Option<f64> {
        ratio(self.0.token_reports, self.0.completions)
    }

    pub fn no_price(&self) -> u64 {
        self.0.unpriced.saturating_add(self.0.not_reported)
    }
}

fn ratio(top: u64, bottom: u64) -> Option<f64> {
    (bottom != 0).then_some(top as f64 / bottom as f64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dimension {
    Agent,
    Model,
    Provider,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Key {
    Agent(AgentId),
    Model(Option<ModelKey>),
    Provider(Provider),
}

impl Key {
    pub fn label(&self) -> String {
        match self {
            Self::Agent(agent) => agent.to_string(),
            Self::Model(Some(model)) => model.model_id().to_string(),
            Self::Model(None) => "Unknown model".to_owned(),
            Self::Provider(provider) => provider.label(),
        }
    }

    pub fn provider(&self) -> Option<String> {
        match self {
            Self::Model(Some(model)) => Some(model.provider_id().to_string()),
            _ => None,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Group {
    pub total: Totals,
    pub peers: BTreeMap<Key, Totals>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Metric {
    Cost,
    Tokens,
    Cache,
}

impl Metric {
    pub fn value(self, totals: &Totals) -> Option<f64> {
        match self {
            Self::Cost => totals.cost(),
            Self::Tokens => totals.tokens().map(|tokens| tokens as f64),
            Self::Cache => totals.cache_rate(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Column {
    Cost,
    Tokens,
    Cache,
    Completions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Sort {
    pub column: Column,
    pub ascending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self {
            column: Column::Cost,
            ascending: false,
        }
    }
}

impl Sort {
    pub fn select(self, column: Column) -> Self {
        Self {
            column,
            ascending: self.column == column && !self.ascending,
        }
    }

    /// Sort available values in either direction, but always put missing
    /// values last. Refine ties by the stable attribution key at the call site.
    pub fn compare(self, a: &Totals, b: &Totals) -> Ordering {
        match self.column {
            Column::Cost => self.optional(a.cost(), b.cost(), f64::total_cmp),
            Column::Tokens => self.optional(a.tokens(), b.tokens(), u64::cmp),
            Column::Cache => self.optional(a.cache_rate(), b.cache_rate(), f64::total_cmp),
            Column::Completions => self.direction(a.0.completions.cmp(&b.0.completions)),
        }
    }

    fn optional<T>(self, a: Option<T>, b: Option<T>, cmp: impl Fn(&T, &T) -> Ordering) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => self.direction(cmp(&a, &b)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }

    fn direction(self, order: Ordering) -> Ordering {
        if self.ascending {
            order
        } else {
            order.reverse()
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Bucket {
    pub first: Date,
    pub last: Date,
    pub total: Totals,
    pub agents: BTreeMap<AgentId, Totals>,
}

#[derive(PartialEq)]
pub(super) struct Selection {
    pub total: Totals,
    pub buckets: Vec<Bucket>,
    agents: BTreeMap<Key, Group>,
    models: BTreeMap<Key, Group>,
    providers: BTreeMap<Key, Group>,
}

impl Selection {
    pub fn new(rows: &[WorkspaceUsageRow], range: Range, start: Date, filters: &Filters) -> Self {
        let mut dates = BTreeMap::new();
        let mut buckets = Vec::new();
        let mut day = start;
        for day_index in 0..usize::from(range.days()) {
            let index = day_index / range.step();
            if day_index % range.step() == 0 {
                buckets.push(Bucket {
                    first: day,
                    last: day,
                    total: Totals::default(),
                    agents: BTreeMap::new(),
                });
            }
            buckets[index].last = day;
            dates.insert(day.to_string(), index);
            if let Ok(next) = day.tomorrow() {
                day = next;
            }
        }
        let mut selection = Self {
            total: Totals::default(),
            buckets,
            agents: BTreeMap::new(),
            models: BTreeMap::new(),
            providers: BTreeMap::new(),
        };
        for row in rows {
            if !filters.project.includes(row.project.as_ref()) || row.totals.completions == 0 {
                continue;
            }
            let Some(&index) = dates.get(&row.day) else {
                continue;
            };
            let provider = Provider::of(row);
            if filters
                .provider
                .as_ref()
                .is_some_and(|selected| selected != &provider)
            {
                continue;
            }
            let bucket = &mut selection.buckets[index];
            bucket.total.add(&row.totals);
            bucket
                .agents
                .entry(row.agent.clone())
                .or_default()
                .add(&row.totals);
            selection.total.add(&row.totals);
            let model = Key::Model(row.model.clone());
            let agent = Key::Agent(row.agent.clone());
            for (groups, key, other) in [
                (&mut selection.agents, agent.clone(), model.clone()),
                (&mut selection.models, model.clone(), agent),
                (&mut selection.providers, Key::Provider(provider), model),
            ] {
                let group = groups.entry(key).or_default();
                group.total.add(&row.totals);
                group.peers.entry(other).or_default().add(&row.totals);
            }
        }
        selection
    }

    pub fn groups(&self, dimension: Dimension) -> &BTreeMap<Key, Group> {
        match dimension {
            Dimension::Agent => &self.agents,
            Dimension::Model => &self.models,
            Dimension::Provider => &self.providers,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        day: &str,
        project: Option<&str>,
        agent: &str,
        model: Option<&str>,
        totals: WorkspaceUsageTotals,
    ) -> WorkspaceUsageRow {
        WorkspaceUsageRow {
            day: day.into(),
            project: project.map(|p| p.parse().unwrap()),
            agent: agent.parse().unwrap(),
            model: model.map(|m| m.parse().unwrap()),
            totals,
        }
    }

    fn observed(input: u64, output: u64, cache: Option<u64>) -> WorkspaceUsageTotals {
        WorkspaceUsageTotals {
            completions: 1,
            token_reports: 1,
            unpriced: 1,
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: cache,
            cache_rate_read_tokens: cache.unwrap_or(0),
            cache_rate_input_tokens: if cache.is_some() { input } else { 0 },
            ..WorkspaceUsageTotals::default()
        }
    }

    #[test]
    fn priced_subtotal_distinguishes_unknown_and_recorded_zero() {
        let mut sum = Totals::default();
        sum.add(&observed(10, 2, None));
        sum.add(&WorkspaceUsageTotals {
            completions: 1,
            not_reported: 1,
            ..WorkspaceUsageTotals::default()
        });
        assert_eq!(sum.cost(), None);
        assert_eq!(sum.tokens(), Some(12));
        assert_eq!(sum.no_price(), 2);
        assert_eq!(sum.0.unpriced, 1);
        assert_eq!(sum.0.not_reported, 1);
        assert_eq!(sum.cache_rate(), None);
        assert_eq!(sum.coverage(), Some(0.5));
        assert_eq!(sum.0.fresh_input_tokens, None);

        // A price without tokens is still a price, even when it is zero.
        sum.add(&WorkspaceUsageTotals {
            completions: 1,
            priced: 1,
            reported_cost_usd: Some(0.0),
            ..WorkspaceUsageTotals::default()
        });
        assert_eq!(sum.cost(), Some(0.0));
        assert_eq!(sum.tokens(), Some(12));
        assert_eq!(sum.coverage(), Some(1.0 / 3.0));
        sum.add(&WorkspaceUsageTotals {
            completions: 1,
            priced: 1,
            estimated_cost_usd: Some(0.25),
            ..WorkspaceUsageTotals::default()
        });
        assert_eq!(sum.cost(), Some(0.25));
        assert_eq!(sum.0.reported_cost_usd, Some(0.0));
        assert_eq!(sum.no_price(), 2);
    }

    #[test]
    fn cache_rates_use_covered_input_in_every_group_and_never_add_splits_to_tokens() {
        let mut split = observed(80, 7, Some(20));
        split.fresh_input_tokens = Some(50);
        split.cache_write_tokens = Some(10);
        split.reasoning_tokens = Some(5);
        let rows = [
            row(
                "2026-12-07",
                Some("workspace"),
                "cookie",
                Some("p/m"),
                split,
            ),
            row(
                "2026-12-08",
                Some("workspace"),
                "worker",
                Some("p/m"),
                observed(20, 3, Some(0)),
            ),
            row(
                "2026-12-08",
                Some("workspace"),
                "cookie",
                None,
                observed(900, 5, None),
            ),
        ];
        let today = "2026-12-10".parse().unwrap();
        let range = Range::Month;
        let selection = Selection::new(
            &rows,
            range,
            range.start(today).unwrap(),
            &Filters::default(),
        );
        assert_eq!(selection.total.tokens(), Some(1015));
        assert_eq!(selection.total.cache_rate(), Some(0.20));
        assert_eq!(selection.total.0.fresh_input_tokens, Some(50));
        assert_eq!(selection.total.0.cache_write_tokens, Some(10));
        let agent = Key::Agent("cookie".parse().unwrap());
        let known = Key::Model(Some("p/m".parse().unwrap()));
        let model = &selection.groups(Dimension::Model)[&known];
        assert_eq!(model.total.cache_rate(), Some(0.20));
        assert_eq!(model.peers[&agent].cache_rate(), Some(0.25));
        assert_eq!(
            model.peers[&Key::Agent("worker".parse().unwrap())].cache_rate(),
            Some(0.0)
        );
        let by_agent = &selection.groups(Dimension::Agent)[&agent];
        assert_eq!(by_agent.total.cache_rate(), Some(0.25));
        assert_eq!(by_agent.peers[&Key::Model(None)].cache_rate(), None);
        assert_eq!(selection.buckets[5].total.cache_rate(), Some(0.20));
        assert_eq!(selection.buckets[5].total.0.cache_rate_input_tokens, 100);
        assert_eq!(selection.buckets[4].total.cache_rate(), None);
    }

    #[test]
    fn range_and_project_apply_to_summary_breakdown_and_chart() {
        let make_row = |day, project| row(day, project, "cookie", None, observed(11, 5, None));
        let rows = [
            make_row("2026-11-10", None), // Before even the 30-day range.
            make_row("2026-11-11", None), // First of the 30 days.
            make_row("2026-12-03", None), // Outside a 7-day range.
            make_row("2026-12-04", None), // First of the 7 days.
            make_row("2026-12-10", Some("unassigned")), // A real project with this ID.
            make_row("2026-12-11", None), // After daemon's reported today.
        ];
        let today = "2026-12-10".parse().unwrap();
        let filter = Project::from_value("unassigned");
        let named = Project::from_value("@unassigned");
        assert_eq!(named.value(), "@unassigned");
        let week = Range::Week.start(today).unwrap();
        let unassigned = Selection::new(
            &rows,
            Range::Week,
            week,
            &Filters {
                project: filter.clone(),
                ..Filters::default()
            },
        );
        let project = Selection::new(
            &rows,
            Range::Week,
            week,
            &Filters {
                project: named,
                ..Filters::default()
            },
        );
        let everyone = Selection::new(&rows, Range::Week, week, &Filters::default());
        assert_eq!(unassigned.total.0.completions, 1);
        assert_eq!(project.total.0.completions, 1);
        assert_eq!(everyone.total.0.completions, 2);
        assert_eq!(unassigned.buckets.len(), 7);
        assert_eq!(unassigned.buckets[0].total.tokens(), Some(16));
        assert_eq!(unassigned.buckets[6].total.tokens(), None);
        assert_eq!(project.buckets[0].total.tokens(), None);
        assert_eq!(project.buckets[6].total.tokens(), Some(16));
        assert_eq!(
            everyone.groups(Dimension::Model)[&Key::Model(None)]
                .total
                .tokens(),
            Some(32)
        );

        let month = Range::Month.start(today).unwrap();
        let month = Selection::new(
            &rows,
            Range::Month,
            month,
            &Filters {
                project: filter,
                ..Filters::default()
            },
        );
        assert_eq!(month.buckets.len(), 6);
        assert_eq!(month.total.0.completions, 3);
        assert_eq!(month.buckets[0].first.to_string(), "2026-11-11");
        assert_eq!(month.buckets[0].last.to_string(), "2026-11-15");
        assert_eq!(month.buckets[5].last, today);
    }

    #[test]
    fn provider_filters_every_metric_and_groups_distinct_models_by_id() {
        let rows = [
            row(
                "2026-12-10",
                None,
                "cookie",
                Some("p/m"),
                observed(80, 0, Some(20)),
            ),
            row(
                "2026-12-10",
                None,
                "worker",
                Some("p/n"),
                observed(20, 0, Some(0)),
            ),
            row(
                "2026-12-10",
                Some("other"),
                "worker",
                Some("p/x"),
                observed(5, 0, Some(5)),
            ),
            row(
                "2026-12-10",
                None,
                "cookie",
                Some("q/m"),
                observed(50, 0, Some(50)),
            ),
            row("2026-12-10", None, "p", None, observed(12, 0, None)),
            row(
                "2026-12-10",
                None,
                "another-acp",
                None,
                observed(8, 0, None),
            ),
        ];
        let range = Range::Week;
        let start = range.start("2026-12-10".parse().unwrap()).unwrap();
        let include = |provider| {
            Selection::new(
                &rows,
                range,
                start,
                &Filters {
                    project: Project::Unassigned,
                    provider,
                },
            )
        };
        let provider_id = "p".parse().unwrap();
        let all = include(None);
        let groups = all.groups(Dimension::Provider);
        assert_eq!(groups.len(), 4);
        let p = &groups[&Key::Provider(Provider::Native(provider_id))];
        assert_eq!(p.peers.len(), 2);
        assert_eq!(p.total.cache_rate(), Some(0.20));
        assert_eq!(p.total.tokens(), Some(100));
        let filtered = include(Provider::from_value("native:p"));
        assert_eq!(filtered.total.0.completions, 2);
        assert_eq!(filtered.total.tokens(), Some(100));
        assert_eq!(filtered.total.cache_rate(), Some(0.20));
        assert_eq!(filtered.buckets[6].total.tokens(), Some(100));
        assert_eq!(filtered.buckets[6].agents.len(), 2);
        assert_eq!(filtered.groups(Dimension::Provider).len(), 1);
        assert_eq!(filtered.groups(Dimension::Model).len(), 2);
        let acp = Provider::Acp("p".parse().unwrap());
        assert_eq!(acp.label(), "p (ACP)");
        let external = include(Provider::from_value(&acp.value()));
        assert_eq!(external.total.tokens(), Some(12));
        assert_eq!(external.total.cache_rate(), None);
        let group = &external.groups(Dimension::Provider)[&Key::Provider(acp)];
        assert_eq!(group.peers[&Key::Model(None)].tokens(), Some(12));
        assert!(Provider::from_value("all").is_none());
    }

    #[test]
    fn cost_sort_keeps_missing_last_and_keys_preserve_provider_identity() {
        let cost = |price| WorkspaceUsageTotals {
            completions: 1,
            estimated_cost_usd: price,
            ..WorkspaceUsageTotals::default()
        };
        let rows = [
            row(
                "2026-12-10",
                None,
                "cookie",
                Some("p/model"),
                cost(Some(0.0)),
            ),
            row(
                "2026-12-10",
                None,
                "cookie",
                Some("q/model"),
                cost(Some(2.0)),
            ),
            row("2026-12-10", None, "cookie", None, cost(None)),
        ];
        let today = "2026-12-10".parse().unwrap();
        let range = Range::Week;
        let selection = Selection::new(
            &rows,
            range,
            range.start(today).unwrap(),
            &Filters::default(),
        );
        let mut group: Vec<_> = selection
            .groups(Dimension::Model)
            .values()
            .map(|group| &group.total)
            .collect();
        assert_eq!(group.len(), 3);
        let sort = Sort::default();
        group.sort_by(|a, b| sort.compare(a, b));
        assert_eq!(
            group.iter().map(|t| t.cost()).collect::<Vec<_>>(),
            [Some(2.0), Some(0.0), None]
        );
        let sort = sort.select(Column::Cost);
        group.sort_by(|a, b| sort.compare(a, b));
        assert_eq!(
            group.iter().map(|t| t.cost()).collect::<Vec<_>>(),
            [Some(0.0), Some(2.0), None]
        );
    }
}
