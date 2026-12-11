use std::collections::BTreeMap;

use cookie_agent_config::{ModelPricing, PicoUsdPerMillion, PricingConfig};
use cookie_agent_models::catalog::{CatalogModelCost, CatalogModelCostRates};
use cookie_agent_protocol::{
    ModelKey, ModelUsageRollup, ResolvedModelRef, Usage, UsageCostProvenance, UsageObservations,
    UsageRollup,
};

pub mod dashboard;

const PICO_USD_PER_USD: u128 = 1_000_000_000_000;
const TOKENS_PER_MILLION: u128 = 1_000_000;

/// Whether the provider reported at least one token count for this observation.
///
/// A turn an interrupt cut off carries a default [`Usage`] whose fields are
/// all `None`. Recording it as a stamped-but-unpriced observation would make
/// `observations_cost` report `None`, hiding the whole session's estimated
/// cost, and would count a request the provider never finished. The fold skips
/// only such interrupted turns: a completed turn without usage still counts as
/// an unpriced request, so the cost stays honestly unknown.
pub fn has_observed_tokens(usage: &Usage) -> bool {
    usage.input_tokens.is_some()
        || usage.input_tokens_no_cache.is_some()
        || usage.input_tokens_cache_read.is_some()
        || usage.input_tokens_cache_write.is_some()
        || usage.output_tokens.is_some()
        || usage.output_tokens_text.is_some()
        || usage.output_tokens_reasoning.is_some()
}

pub fn record_stamped(
    rollup: &mut UsageRollup,
    model: &ResolvedModelRef,
    usage: &Usage,
    estimated_cost_pico_usd: Option<u64>,
) {
    record_with_provenance(
        rollup,
        model,
        usage,
        UsageCostProvenance::Stamped(estimated_cost_pico_usd),
    );
}

fn record_with_provenance(
    rollup: &mut UsageRollup,
    model: &ResolvedModelRef,
    usage: &Usage,
    cost_provenance: UsageCostProvenance,
) {
    let model_key = ModelKey::new(model.provider_id.clone(), model.model_id.clone())
        .expect("resolved model identity is valid");
    let model_rollup = rollup.by_model.entry(model_key).or_default();
    record_model(model_rollup, usage, cost_provenance);
    add_observed(
        &mut rollup.input_tokens,
        usage.input_tokens,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.output_tokens,
        usage.output_tokens,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.reasoning_tokens,
        usage.output_tokens_reasoning,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.cache_read_tokens,
        usage.input_tokens_cache_read,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.cache_write_tokens,
        usage.input_tokens_cache_write,
        &mut rollup.arithmetic_overflow,
    );
    checked_increment(
        &mut rollup.request_count,
        1,
        &mut rollup.arithmetic_overflow,
    );
}

fn record_model(
    rollup: &mut ModelUsageRollup,
    usage: &Usage,
    cost_provenance: UsageCostProvenance,
) {
    observe(&mut rollup.observed, usage, cost_provenance);
    add_observed(
        &mut rollup.input_tokens,
        usage.input_tokens,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.output_tokens,
        usage.output_tokens,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.reasoning_tokens,
        usage.output_tokens_reasoning,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.cache_read_tokens,
        usage.input_tokens_cache_read,
        &mut rollup.arithmetic_overflow,
    );
    add_observed(
        &mut rollup.cache_write_tokens,
        usage.input_tokens_cache_write,
        &mut rollup.arithmetic_overflow,
    );
    checked_increment(
        &mut rollup.request_count,
        1,
        &mut rollup.arithmetic_overflow,
    );
}

fn add_observed(total: &mut u64, value: Option<u64>, overflow: &mut bool) {
    if let Some(value) = value {
        checked_increment(total, value, overflow);
    }
}

fn checked_increment(total: &mut u64, value: u64, overflow: &mut bool) {
    if let Some(sum) = total.checked_add(value) {
        *total = sum;
    } else {
        *overflow = true;
    }
}

pub fn merge(target: &mut UsageRollup, source: &UsageRollup) {
    target.arithmetic_overflow |= source.arithmetic_overflow;
    checked_increment(
        &mut target.input_tokens,
        source.input_tokens,
        &mut target.arithmetic_overflow,
    );
    checked_increment(
        &mut target.output_tokens,
        source.output_tokens,
        &mut target.arithmetic_overflow,
    );
    checked_increment(
        &mut target.reasoning_tokens,
        source.reasoning_tokens,
        &mut target.arithmetic_overflow,
    );
    checked_increment(
        &mut target.cache_read_tokens,
        source.cache_read_tokens,
        &mut target.arithmetic_overflow,
    );
    checked_increment(
        &mut target.cache_write_tokens,
        source.cache_write_tokens,
        &mut target.arithmetic_overflow,
    );
    checked_increment(
        &mut target.request_count,
        source.request_count,
        &mut target.arithmetic_overflow,
    );
    for (model, source_model) in &source.by_model {
        let target_model = target.by_model.entry(model.clone()).or_default();
        target_model.arithmetic_overflow |= source_model.arithmetic_overflow;
        merge_observed(&mut target_model.observed, &source_model.observed);
        checked_increment(
            &mut target_model.input_tokens,
            source_model.input_tokens,
            &mut target_model.arithmetic_overflow,
        );
        checked_increment(
            &mut target_model.output_tokens,
            source_model.output_tokens,
            &mut target_model.arithmetic_overflow,
        );
        checked_increment(
            &mut target_model.reasoning_tokens,
            source_model.reasoning_tokens,
            &mut target_model.arithmetic_overflow,
        );
        checked_increment(
            &mut target_model.cache_read_tokens,
            source_model.cache_read_tokens,
            &mut target_model.arithmetic_overflow,
        );
        checked_increment(
            &mut target_model.cache_write_tokens,
            source_model.cache_write_tokens,
            &mut target_model.arithmetic_overflow,
        );
        checked_increment(
            &mut target_model.request_count,
            source_model.request_count,
            &mut target_model.arithmetic_overflow,
        );
    }
}

/// `rollup` with its cache hit rates and the cost its observations were
/// stamped with when they were recorded.
pub fn with_pricing(mut rollup: UsageRollup) -> UsageRollup {
    rollup.cache_hit_rate = (!rollup.arithmetic_overflow)
        .then(|| hit_rate(rollup.by_model.values().map(|model| &model.observed)))
        .flatten();
    let mut total_cost_numerator = 0_u128;
    let mut all_priced = rollup.request_count > 0 && !rollup.arithmetic_overflow;
    for usage in rollup.by_model.values_mut() {
        usage.cache_hit_rate = (!usage.arithmetic_overflow)
            .then(|| hit_rate(std::iter::once(&usage.observed)))
            .flatten();
        let cost = if usage.arithmetic_overflow || usage.observed.count != usage.request_count {
            None
        } else {
            observations_cost(&usage.observed)
        };
        usage.estimated_cost_usd = cost.map(cost_numerator_to_usd);
        if let Some(cost) = cost {
            if let Some(total) = total_cost_numerator.checked_add(cost) {
                total_cost_numerator = total;
            } else {
                all_priced = false;
            }
        } else {
            all_priced = false;
        }
    }
    rollup.estimated_cost_usd = all_priced.then(|| cost_numerator_to_usd(total_cost_numerator));
    rollup
}

/// Where a model's catalog cost comes from: the compiled runtime's models,
/// looked up one at a time, or a map.
pub trait CatalogCosts {
    fn catalog_cost(&self, model: &ModelKey) -> Option<&CatalogModelCost>;
}

impl CatalogCosts for BTreeMap<ModelKey, CatalogModelCost> {
    fn catalog_cost(&self, model: &ModelKey) -> Option<&CatalogModelCost> {
        self.get(model)
    }
}

impl CatalogCosts for cookie_agent_models::CompiledModelRuntime {
    fn catalog_cost(&self, model: &ModelKey) -> Option<&CatalogModelCost> {
        self.model(model)?.model.cost.as_ref()
    }
}

pub fn estimated_cost_pico_usd(
    model: &ResolvedModelRef,
    usage: &Usage,
    pricing: &PricingConfig,
    catalog: &impl CatalogCosts,
) -> Option<u64> {
    let model_key = ModelKey::new(model.provider_id.clone(), model.model_id.clone()).ok()?;
    let rates = if let Some(rates) = pricing.models.get(&model_key) {
        *rates
    } else {
        let input_tokens = usage.input_tokens?;
        catalog_rates(
            catalog
                .catalog_cost(&model_key)?
                .rates_for_input(input_tokens),
        )
    };
    let numerator = request_cost(usage, rates)?;
    let rounded_pico_usd = numerator
        .checked_add(TOKENS_PER_MILLION / 2)?
        .checked_div(TOKENS_PER_MILLION)?;
    u64::try_from(rounded_pico_usd).ok()
}

/// What writing `tokens` of `model`'s context to the prompt cache again
/// costs: the tokens at its cache-write rate, else at its input rate
/// (`docs/site/specs/cache-aware-idle.md` section 4.2). `None` for a model
/// with neither.
#[must_use]
pub fn recache_cost_pico_usd(
    model: &ResolvedModelRef,
    tokens: u64,
    pricing: &PricingConfig,
    catalog: &impl CatalogCosts,
) -> Option<u64> {
    let model_key = ModelKey::new(model.provider_id.clone(), model.model_id.clone()).ok()?;
    let rates = if let Some(rates) = pricing.models.get(&model_key) {
        *rates
    } else {
        catalog_rates(catalog.catalog_cost(&model_key)?.rates_for_input(tokens))
    };
    let rate = rates
        .cache_write_per_million_usd
        .or(rates.input_per_million_usd)?;
    let numerator = category_cost(tokens, Some(rate))?;
    let rounded_pico_usd = numerator
        .checked_add(TOKENS_PER_MILLION / 2)?
        .checked_div(TOKENS_PER_MILLION)?;
    u64::try_from(rounded_pico_usd).ok()
}

/// Adds a request to what a model's rollup keeps of its requests.
fn observe(observed: &mut UsageObservations, usage: &Usage, cost: UsageCostProvenance) {
    observed.count += 1;
    if let Some(cache_read) = usage.input_tokens_cache_read {
        observed.cache_reported += 1;
        match usage.input_tokens {
            Some(input) => observed.cache_input_tokens += u128::from(input),
            None => observed.cache_without_input += 1,
        }
        observed.cache_read_tokens += u128::from(cache_read);
    }
    match cost {
        UsageCostProvenance::Stamped(Some(pico_usd)) => {
            observed.cost += u128::from(pico_usd) * TOKENS_PER_MILLION;
        }
        UsageCostProvenance::Stamped(None) => observed.unpriced += 1,
    }
    observed.latest = Some((usage.clone(), cost));
}

/// Takes the latest request back out of what a model's rollup keeps, returning
/// it; `None` when it does not know it.
pub(crate) fn unobserve_latest(observed: &mut UsageObservations) -> Option<Usage> {
    let (usage, cost) = observed.latest.take()?;
    observed.count -= 1;
    if let Some(cache_read) = usage.input_tokens_cache_read {
        observed.cache_reported -= 1;
        match usage.input_tokens {
            Some(input) => observed.cache_input_tokens -= u128::from(input),
            None => observed.cache_without_input -= 1,
        }
        observed.cache_read_tokens -= u128::from(cache_read);
    }
    match cost {
        UsageCostProvenance::Stamped(Some(pico_usd)) => {
            observed.cost -= u128::from(pico_usd) * TOKENS_PER_MILLION;
        }
        UsageCostProvenance::Stamped(None) => observed.unpriced -= 1,
    }
    Some(usage)
}

fn merge_observed(target: &mut UsageObservations, source: &UsageObservations) {
    target.count += source.count;
    target.cache_reported += source.cache_reported;
    target.cache_input_tokens += source.cache_input_tokens;
    target.cache_read_tokens += source.cache_read_tokens;
    target.cache_without_input += source.cache_without_input;
    target.cost += source.cost;
    target.unpriced += source.unpriced;
    // A merged rollup takes nothing back out.
    target.latest = None;
}

/// The cache hit rate of the requests `observed` counted: only those whose
/// provider reported cache usage take part, so a single cache-unaware (or
/// cache-miss) turn does not poison the whole rollup. Unknown when one of those
/// reported no input, or a sum leaves 64 bits.
fn hit_rate<'a>(observed: impl Iterator<Item = &'a UsageObservations>) -> Option<f64> {
    let mut input = 0_u128;
    let mut cache_read = 0_u128;
    let mut reported = false;
    for observed in observed {
        if observed.cache_without_input > 0 {
            return None;
        }
        reported |= observed.cache_reported > 0;
        input += observed.cache_input_tokens;
        cache_read += observed.cache_read_tokens;
    }
    let (input, cache_read) = (u64::try_from(input).ok()?, u64::try_from(cache_read).ok()?);
    if !reported {
        None
    } else if input == 0 {
        Some(0.0)
    } else {
        Some((cache_read.min(input) as f64) / (input as f64))
    }
}

/// The stamped cost of the requests `observed` counted; unknown when one has
/// none.
fn observations_cost(observed: &UsageObservations) -> Option<u128> {
    (observed.unpriced == 0).then_some(observed.cost)
}

fn request_cost(usage: &Usage, rates: ModelPricing) -> Option<u128> {
    let input = usage.input_tokens?;
    let output = usage.output_tokens?;
    let input_cost = split_cost(
        input,
        rates.input_per_million_usd,
        [
            (
                usage.input_tokens_cache_read,
                rates
                    .cache_read_per_million_usd
                    .or(rates.input_per_million_usd),
            ),
            (
                usage.input_tokens_cache_write,
                rates
                    .cache_write_per_million_usd
                    .or(rates.input_per_million_usd),
            ),
        ],
    )?;
    let output_cost = split_cost(
        output,
        rates.output_per_million_usd,
        [(
            usage.output_tokens_reasoning,
            rates
                .reasoning_per_million_usd
                .or(rates.output_per_million_usd),
        )],
    )?;
    input_cost.checked_add(output_cost)
}

fn split_cost<const N: usize>(
    inclusive_tokens: u64,
    base_rate: Option<PicoUsdPerMillion>,
    categories: [(Option<u64>, Option<PicoUsdPerMillion>); N],
) -> Option<u128> {
    let mut remaining = inclusive_tokens;
    let mut cost = 0_u128;
    for (reported, rate) in categories {
        if rate == base_rate {
            continue;
        }
        let tokens = reported?;
        remaining = remaining.checked_sub(tokens)?;
        cost = cost.checked_add(category_cost(tokens, rate)?)?;
    }
    cost.checked_add(category_cost(remaining, base_rate)?)
}

fn category_cost(tokens: u64, rate: Option<PicoUsdPerMillion>) -> Option<u128> {
    if tokens == 0 {
        return Some(0);
    }
    let rate = rate?;
    rate.value().checked_mul(u128::from(tokens))
}

fn catalog_rates(rates: CatalogModelCostRates) -> ModelPricing {
    ModelPricing {
        input_per_million_usd: Some(rates.input),
        output_per_million_usd: Some(rates.output),
        reasoning_per_million_usd: rates.reasoning,
        cache_read_per_million_usd: rates.cache_read,
        cache_write_per_million_usd: rates.cache_write,
    }
}

fn cost_numerator_to_usd(value: u128) -> f64 {
    let pico_usd = value / TOKENS_PER_MILLION;
    let fractional_pico_usd = value % TOKENS_PER_MILLION;
    ((pico_usd as f64) + (fractional_pico_usd as f64) / (TOKENS_PER_MILLION as f64))
        / (PICO_USD_PER_USD as f64)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use cookie_agent_config::{ModelPricing, PicoUsdPerMillion, PricingConfig};
    use cookie_agent_models::catalog::{
        CatalogModelCost, CatalogModelCostRates, CatalogModelCostTier,
    };
    use cookie_agent_protocol::{ModelKey, ResolvedModelRef, Usage, UsageRollup};

    fn model(model: &str) -> ResolvedModelRef {
        crate::bindings::wire_resolved(&crate::test_support::model_binding_named(model))
    }

    fn reported(input: Option<u64>, output: Option<u64>, cache_read: Option<u64>) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            input_tokens_cache_read: cache_read,
            ..Usage::default()
        }
    }

    fn rate(value: &str) -> PicoUsdPerMillion {
        PicoUsdPerMillion::from_decimal_str(value).unwrap()
    }

    fn flat_rates(input: &str, output: &str) -> ModelPricing {
        ModelPricing {
            input_per_million_usd: Some(rate(input)),
            output_per_million_usd: Some(rate(output)),
            ..ModelPricing::default()
        }
    }

    #[test]
    fn records_multiple_turns_and_models_without_mixing_inclusive_totals() {
        let mut rollup = UsageRollup::default();
        super::record_stamped(
            &mut rollup,
            &model("fallback-zero"),
            &reported(Some(100), Some(20), Some(40)),
            None,
        );
        super::record_stamped(
            &mut rollup,
            &model("fallback-zero"),
            &reported(Some(50), Some(10), None),
            None,
        );
        super::record_stamped(
            &mut rollup,
            &model("fallback-one"),
            &Usage {
                input_tokens: Some(200),
                output_tokens: Some(30),
                input_tokens_cache_write: Some(25),
                ..Usage::default()
            },
            None,
        );
        assert_eq!(rollup.input_tokens, 350);
        assert_eq!(rollup.output_tokens, 60);
        assert_eq!(rollup.cache_read_tokens, 40);
        assert_eq!(rollup.cache_write_tokens, 25);
        assert_eq!(rollup.request_count, 3);
        assert_eq!(rollup.by_model.len(), 2);
    }

    #[test]
    fn missing_cache_observation_differs_from_observed_zero() {
        let key = "custom.test/fallback-zero".parse::<ModelKey>().unwrap();
        let pricing = PricingConfig {
            models: BTreeMap::from([(
                key,
                ModelPricing {
                    cache_read_per_million_usd: Some(rate("0.5")),
                    ..flat_rates("1", "2")
                },
            )]),
        };
        let mut missing = UsageRollup::default();
        let missing_usage = reported(Some(100), Some(10), None);
        let missing_cost = super::estimated_cost_pico_usd(
            &model("fallback-zero"),
            &missing_usage,
            &pricing,
            &BTreeMap::new(),
        );
        super::record_stamped(
            &mut missing,
            &model("fallback-zero"),
            &missing_usage,
            missing_cost,
        );
        let missing = super::with_pricing(missing);
        assert_eq!(missing.cache_hit_rate, None);
        assert_eq!(missing.estimated_cost_usd, None);

        let mut observed_zero = UsageRollup::default();
        let observed_usage = reported(Some(100), Some(10), Some(0));
        let observed_cost = super::estimated_cost_pico_usd(
            &model("fallback-zero"),
            &observed_usage,
            &pricing,
            &BTreeMap::new(),
        );
        super::record_stamped(
            &mut observed_zero,
            &model("fallback-zero"),
            &observed_usage,
            observed_cost,
        );
        let observed_zero = super::with_pricing(observed_zero);
        assert_eq!(observed_zero.cache_hit_rate, Some(0.0));
        assert_eq!(observed_zero.estimated_cost_usd, Some(0.00012));

        // A cache-unaware turn (cold miss: provider omits cache details) must
        // not poison the hit rate for turns that do report cache reads.
        let mut mixed = UsageRollup::default();
        for usage in [
            reported(Some(1_000), Some(10), None),
            reported(Some(1_000), Some(10), Some(800)),
        ] {
            let cost = super::estimated_cost_pico_usd(
                &model("fallback-zero"),
                &usage,
                &pricing,
                &BTreeMap::new(),
            );
            super::record_stamped(&mut mixed, &model("fallback-zero"), &usage, cost);
        }
        let mixed = super::with_pricing(mixed);
        assert_eq!(mixed.cache_read_tokens, 800);
        assert_eq!(mixed.cache_hit_rate, Some(0.8));
    }

    #[test]
    fn catalog_threshold_is_selected_at_not_before_boundary() {
        let key = "custom.test/fallback-zero".parse::<ModelKey>().unwrap();
        let catalog = BTreeMap::from([(
            key,
            CatalogModelCost {
                input: rate("1"),
                output: rate("2"),
                reasoning: None,
                cache_read: None,
                cache_write: None,
                context_over_200k: None,
                tiers: vec![CatalogModelCostTier {
                    context_tokens: 200_000,
                    rates: CatalogModelCostRates {
                        input: rate("3"),
                        output: rate("4"),
                        reasoning: None,
                        cache_read: None,
                        cache_write: None,
                    },
                }],
            },
        )]);
        let stamped = super::estimated_cost_pico_usd(
            &model("fallback-zero"),
            &reported(Some(200_000), Some(1), Some(0)),
            &PricingConfig::default(),
            &catalog,
        );
        assert_eq!(stamped, Some(600_004_000_000));
        assert_eq!(
            super::estimated_cost_pico_usd(
                &model("fallback-zero"),
                &reported(Some(200_000), Some(1), Some(0)),
                &PricingConfig::default(),
                &BTreeMap::new(),
            ),
            None
        );
    }

    #[test]
    fn openai_cache_write_tokens_use_the_distinct_write_rate() {
        let key = "custom.test/fallback-zero".parse::<ModelKey>().unwrap();
        let pricing = PricingConfig {
            models: BTreeMap::from([(
                key,
                ModelPricing {
                    input_per_million_usd: Some(rate("1")),
                    output_per_million_usd: Some(rate("0")),
                    cache_read_per_million_usd: Some(rate("0.1")),
                    cache_write_per_million_usd: Some(rate("1.25")),
                    ..ModelPricing::default()
                },
            )]),
        };
        let usage = Usage {
            input_tokens: Some(100),
            input_tokens_cache_read: Some(10),
            input_tokens_cache_write: Some(20),
            output_tokens: Some(0),
            ..Usage::default()
        };
        assert_eq!(
            super::estimated_cost_pico_usd(
                &model("fallback-zero"),
                &usage,
                &pricing,
                &BTreeMap::new()
            ),
            Some(96_000_000)
        );
    }

    #[test]
    fn stamped_costs_override_current_pricing() {
        let mut fully_stamped = UsageRollup::default();
        for cost in [500_000_000_000, 250_000_000_000] {
            super::record_stamped(
                &mut fully_stamped,
                &model("fallback-zero"),
                &reported(Some(100), Some(10), Some(0)),
                Some(cost),
            );
        }
        assert_eq!(
            super::with_pricing(fully_stamped).estimated_cost_usd,
            Some(0.75)
        );

        let mut stamped_unpriced = UsageRollup::default();
        super::record_stamped(
            &mut stamped_unpriced,
            &model("fallback-zero"),
            &reported(Some(1_000_000), Some(0), Some(0)),
            None,
        );
        assert_eq!(
            super::with_pricing(stamped_unpriced).estimated_cost_usd,
            None
        );
    }

    #[test]
    fn fixed_point_accumulation_is_stable_for_repeated_fractional_rates() {
        let key = "custom.test/fallback-zero".parse::<ModelKey>().unwrap();
        let pricing = PricingConfig {
            models: BTreeMap::from([(key, flat_rates("0.333333333333", "0"))]),
        };
        let mut rollup = UsageRollup::default();
        for _ in 0..3 {
            let usage = reported(Some(1), Some(0), Some(0));
            let cost = super::estimated_cost_pico_usd(
                &model("fallback-zero"),
                &usage,
                &pricing,
                &BTreeMap::new(),
            );
            super::record_stamped(&mut rollup, &model("fallback-zero"), &usage, cost);
        }
        let priced = super::with_pricing(rollup);
        assert_eq!(priced.estimated_cost_usd, Some(0.000000999999));
    }

    #[test]
    fn small_rate_across_large_volume_remains_nonzero() {
        let key = "custom.test/fallback-zero".parse::<ModelKey>().unwrap();
        let pricing = PricingConfig {
            models: BTreeMap::from([(key, flat_rates("0.000000000001", "0"))]),
        };
        let mut rollup = UsageRollup::default();
        let usage = reported(Some(1_000_000), Some(0), Some(0));
        let cost = super::estimated_cost_pico_usd(
            &model("fallback-zero"),
            &usage,
            &pricing,
            &BTreeMap::new(),
        );
        super::record_stamped(&mut rollup, &model("fallback-zero"), &usage, cost);
        let priced = super::with_pricing(rollup);
        assert_eq!(priced.estimated_cost_usd, Some(0.000000000001));
    }

    #[test]
    fn token_and_currency_overflow_return_no_cost() {
        let mut currency = UsageRollup::default();
        super::record_stamped(
            &mut currency,
            &model("fallback-zero"),
            &reported(Some(2), Some(0), Some(0)),
            None,
        );
        assert_eq!(super::with_pricing(currency).estimated_cost_usd, None);

        let mut tokens = UsageRollup::default();
        super::record_stamped(
            &mut tokens,
            &model("fallback-zero"),
            &reported(Some(u64::MAX), Some(0), Some(0)),
            None,
        );
        super::record_stamped(
            &mut tokens,
            &model("fallback-zero"),
            &reported(Some(1), Some(0), Some(0)),
            None,
        );
        assert!(tokens.arithmetic_overflow);
        assert_eq!(super::with_pricing(tokens).estimated_cost_usd, None);
    }
}
