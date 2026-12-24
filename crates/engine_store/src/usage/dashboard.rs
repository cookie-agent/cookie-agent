//! Accounting for the cross-session activity dashboard. These rollups answer
//! what we know about work performed, not what remains visible in a session
//! after a fork or revert. Session accounting continues to use its own fold.

use cookie_agent_protocol::Usage;
use serde::{Deserialize, Serialize};

mod snapshot;
mod store;

pub use store::{DashboardStore, DashboardView, Dimensions, Row};

use super::has_observed_tokens;

/// The price at observation time, in pico-USD. An explicit zero is a price.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Price {
    /// The native request's stamped estimate (including API-equivalent prices).
    Estimated(u64),
    /// The valid USD delta reported by an external harness for this round.
    Reported(u64),
}

/// What was observed for one eligible, completed native request or ACP round.
/// For ACP, `usage` is **metered prompt usage** only. Callers must not pass the
/// context-size fallback used in the session Usage view. Unreported fields
/// remain `None`; a completion with no telemetry still has an observation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Observation {
    pub usage: Usage,
    pub price: Option<Price>,
}

/// A quantity summed over observations that reported this field. Keep the
/// count separate so "unknown" never becomes zero, even after merging bins.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Quantity {
    sum: u128,
    count: u64,
}

impl Quantity {
    pub fn sum(&self) -> Option<u128> {
        (self.count != 0).then_some(self.sum)
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    fn record(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.sum += u128::from(value);
            self.count += 1;
        }
    }

    fn merge(&mut self, other: Self) {
        self.sum += other.sum;
        self.count += other.count;
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TokenTotals {
    pub input: Quantity,
    pub output: Quantity,
    pub fresh_input: Quantity,
    pub cache_read: Quantity,
    pub cache_write: Quantity,
    pub reasoning: Quantity,
}

impl TokenTotals {
    /// Reported inclusive input and output only. No split (cache, reasoning,
    /// etc.) is added twice. The field counts describe incomplete reporting.
    pub fn known_total(&self) -> Option<u128> {
        sum_known(self.input.sum(), self.output.sum())
    }

    fn record(&mut self, usage: &Usage) {
        self.input.record(usage.input_tokens);
        self.output.record(usage.output_tokens);
        self.cache_read.record(usage.input_tokens_cache_read);
        self.cache_write.record(usage.input_tokens_cache_write);
        self.reasoning.record(usage.output_tokens_reasoning);
        // When a provider leaves the split incomplete, don't assume it had
        // no cache reads or writes just to compute a fresh-input number.
        self.fresh_input
            .record(usage.input_tokens_no_cache.or_else(|| {
                usage
                    .input_tokens?
                    .checked_sub(usage.input_tokens_cache_read?)?
                    .checked_sub(usage.input_tokens_cache_write?)
            }));
    }

    fn merge(&mut self, other: Self) {
        self.input.merge(other.input);
        self.output.merge(other.output);
        self.fresh_input.merge(other.fresh_input);
        self.cache_read.merge(other.cache_read);
        self.cache_write.merge(other.cache_write);
        self.reasoning.merge(other.reasoning);
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CostTotals {
    pub estimated_pico_usd: Quantity,
    pub reported_pico_usd: Quantity,
    /// Completions with token usage but no price.
    pub unpriced: u64,
    /// Completions with neither token usage nor price.
    pub not_reported: u64,
}

impl CostTotals {
    pub fn priced_count(&self) -> u64 {
        self.estimated_pico_usd.count() + self.reported_pico_usd.count()
    }

    pub fn priced_subtotal_pico_usd(&self) -> Option<u128> {
        sum_known(self.estimated_pico_usd.sum(), self.reported_pico_usd.sum())
    }

    /// When partial, clients can still show `priced_subtotal_pico_usd`, but
    /// must not present that number as the total cost for the selection.
    pub fn complete_pico_usd(&self) -> Option<u128> {
        if self.unpriced == 0 && self.not_reported == 0 {
            self.priced_subtotal_pico_usd()
        } else {
            None
        }
    }

    fn record(&mut self, observation: &Observation, token_reported: bool) {
        match observation.price {
            Some(Price::Estimated(pico_usd)) => self.estimated_pico_usd.record(Some(pico_usd)),
            Some(Price::Reported(pico_usd)) => self.reported_pico_usd.record(Some(pico_usd)),
            None if token_reported => self.unpriced += 1,
            None => self.not_reported += 1,
        }
    }

    fn merge(&mut self, other: Self) {
        self.estimated_pico_usd.merge(other.estimated_pico_usd);
        self.reported_pico_usd.merge(other.reported_pico_usd);
        self.unpriced += other.unpriced;
        self.not_reported += other.not_reported;
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CacheCoverage {
    pub read_tokens: u128,
    pub input_tokens: u128,
    pub requests: u64,
}

impl CacheCoverage {
    /// Only comparable pairs participate; e.g. a read count without inclusive
    /// input is shown in the token split but cannot supply a cache hit rate.
    pub fn hit_rate(&self) -> Option<f64> {
        (self.input_tokens != 0).then_some(self.read_tokens as f64 / self.input_tokens as f64)
    }

    fn record(&mut self, usage: &Usage) {
        if let (Some(read), Some(input)) = (usage.input_tokens_cache_read, usage.input_tokens)
            && read <= input
        {
            self.read_tokens += u128::from(read);
            self.input_tokens += u128::from(input);
            self.requests += 1;
        }
    }

    fn merge(&mut self, other: Self) {
        self.read_tokens += other.read_tokens;
        self.input_tokens += other.input_tokens;
        self.requests += other.requests;
    }
}

/// The same additive accumulator can serve daily bins, attribution rows,
/// and selection totals. Merge numerators and denominators, not percentages.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Totals {
    pub completions: u64,
    pub token_reports: u64,
    pub cost: CostTotals,
    pub tokens: TokenTotals,
    pub cache: CacheCoverage,
}

impl Totals {
    pub fn record(&mut self, observation: &Observation) {
        let token_reported = has_observed_tokens(&observation.usage);
        self.completions += 1;
        self.token_reports += u64::from(token_reported);
        self.cost.record(observation, token_reported);
        self.tokens.record(&observation.usage);
        self.cache.record(&observation.usage);
    }

    pub fn merge(&mut self, other: Self) {
        self.completions += other.completions;
        self.token_reports += other.token_reports;
        self.cost.merge(other.cost);
        self.tokens.merge(other.tokens);
        self.cache.merge(other.cache);
    }

    pub fn token_coverage(&self) -> Option<f64> {
        (self.completions != 0).then_some(self.token_reports as f64 / self.completions as f64)
    }
}

fn sum_known(left: Option<u128>, right: Option<u128>) -> Option<u128> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left + right),
        _ => left.or(right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(input: Option<u64>, read: Option<u64>, price: Option<Price>) -> Observation {
        Observation {
            usage: Usage {
                input_tokens: input,
                input_tokens_cache_read: read,
                ..Usage::default()
            },
            price,
        }
    }

    #[test]
    fn partial_cost_retains_known_subtotal_and_counts_both_kinds_of_missing_price() {
        let mut totals = Totals::default();
        for observation in [
            observation(Some(400), Some(200), Some(Price::Estimated(2_000))),
            observation(Some(600), None, None),
            observation(None, None, Some(Price::Reported(1_500))),
            Observation::default(),
        ] {
            totals.record(&observation);
        }
        assert_eq!(totals.completions, 4);
        assert_eq!(totals.token_reports, 2);
        assert_eq!(totals.token_coverage(), Some(0.5));
        assert_eq!(totals.cost.priced_count(), 2);
        assert_eq!(totals.cost.unpriced, 1);
        assert_eq!(totals.cost.not_reported, 1);
        assert_eq!(totals.cost.estimated_pico_usd.sum(), Some(2_000));
        assert_eq!(totals.cost.reported_pico_usd.sum(), Some(1_500));
        assert_eq!(totals.cost.priced_subtotal_pico_usd(), Some(3_500));
        assert_eq!(totals.cost.complete_pico_usd(), None);
        assert_eq!(totals.tokens.known_total(), Some(1_000));
        assert_eq!(totals.cache.hit_rate(), Some(0.5));
    }

    #[test]
    fn empty_unpriced_and_explicit_zero_are_distinct() {
        let mut totals = Totals::default();
        assert_eq!(totals.token_coverage(), None);
        assert_eq!(totals.cost.priced_subtotal_pico_usd(), None);
        assert_eq!(totals.tokens.known_total(), None);
        totals.record(&observation(Some(0), Some(0), None));
        assert_eq!(totals.token_coverage(), Some(1.0));
        assert_eq!(totals.cost.priced_subtotal_pico_usd(), None);
        assert_eq!(totals.tokens.known_total(), Some(0));
        assert_eq!(totals.cache.hit_rate(), None);

        let mut priced = Totals::default();
        priced.record(&observation(None, None, Some(Price::Reported(0))));
        assert_eq!(priced.token_coverage(), Some(0.0));
        assert_eq!(priced.cost.complete_pico_usd(), Some(0));
        totals.merge(priced);
        assert_eq!(totals.cost.priced_subtotal_pico_usd(), Some(0));
        assert_eq!(totals.cost.complete_pico_usd(), None);
    }

    #[test]
    fn cache_rate_uses_only_comparable_pairs_and_preserves_misses() {
        let mut totals = Totals::default();
        totals.record(&observation(Some(80), None, None));
        totals.record(&observation(None, Some(15), None));
        totals.record(&observation(Some(20), Some(21), None));
        assert_eq!(totals.cache.hit_rate(), None);
        totals.record(&observation(Some(30), Some(0), None));
        assert_eq!(totals.cache.requests, 1);
        assert_eq!(totals.cache.input_tokens, 30);
        assert_eq!(totals.cache.hit_rate(), Some(0.0));
        assert_eq!(totals.tokens.cache_read.count(), 3);
    }

    #[test]
    fn merging_breakdowns_weights_cache_by_input_not_request_or_row_count() {
        let xs = [
            observation(Some(50), Some(50), Some(Price::Estimated(7))),
            observation(Some(60), None, Some(Price::Estimated(12))),
            observation(Some(150), Some(0), Some(Price::Reported(4))),
        ];
        let mut all = Totals::default();
        let mut group_a = Totals::default();
        let mut group_b = Totals::default();
        for (i, x) in xs.iter().enumerate() {
            all.record(x);
            if i < 2 {
                group_a.record(x);
            } else {
                group_b.record(x);
            }
        }
        assert_eq!(group_a.cache.hit_rate(), Some(1.0));
        assert_eq!(group_b.cache.hit_rate(), Some(0.0));
        group_a.merge(group_b);
        assert_eq!(group_a, all);
        assert_eq!(group_a.cache.hit_rate(), Some(0.25));
        assert_eq!(group_a.cost.complete_pico_usd(), Some(23));
    }

    #[test]
    fn token_splits_are_not_added_over_inclusive_totals_or_guessed() {
        let mut complete = observation(Some(100), Some(40), None);
        complete.usage.input_tokens_cache_write = Some(20);
        complete.usage.output_tokens = Some(30);
        complete.usage.output_tokens_reasoning = Some(10);

        let mut totals = Totals::default();
        totals.record(&complete);
        totals.record(&observation(Some(50), Some(25), None));
        assert_eq!(totals.tokens.known_total(), Some(180));
        assert_eq!(totals.tokens.fresh_input.sum(), Some(40));
        assert_eq!(totals.tokens.fresh_input.count(), 1);
        assert_eq!(totals.tokens.cache_write.sum(), Some(20));
        assert_eq!(totals.tokens.reasoning.sum(), Some(10));
    }

    #[test]
    fn summing_observations_keeps_full_integer_precision() {
        let mut totals = Totals::default();
        for n in [u64::MAX, 1] {
            totals.record(&observation(Some(n), None, Some(Price::Estimated(n))));
        }
        let exact = Some(u128::from(u64::MAX) + 1);
        assert_eq!(totals.cost.complete_pico_usd(), exact);
        assert_eq!(totals.tokens.known_total(), exact);
    }
}
