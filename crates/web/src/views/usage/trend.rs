//! Accessible trend plot, rendered with native buttons, CSS stacks, and an SVG line.

use std::sync::Arc;

use cookie_agent_protocol::AgentId;
use leptos::prelude::*;

use super::data::{Bucket, Key, Metric, Range, Selection};
use super::{CARD, DASH, SEGMENT, SEGMENTS, cost_label, percent, short_date, tokens, usd};

const COLORS: [&str; 6] = ["accent", "plum", "teal", "blue", "amber", "other"];

impl Metric {
    const ALL: [Self; 3] = [Self::Cost, Self::Tokens, Self::Cache];

    fn id(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Tokens => "tokens",
            Self::Cache => "cache",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cost => "Cost",
            Self::Tokens => "Tokens",
            Self::Cache => "Cache rate",
        }
    }

    fn display(self, value: Option<f64>) -> String {
        match self {
            Self::Cost => usd(value),
            Self::Tokens => tokens(value.map(|n| n as u64)),
            Self::Cache => percent(value),
        }
    }
}

#[component]
pub(super) fn Trend(
    selection: Arc<Selection>,
    dates: String,
    range: Range,
    metric: RwSignal<Metric>,
) -> impl IntoView {
    let cadence = if range == Range::Week {
        "Daily"
    } else {
        "5-day buckets"
    };
    view! {
        <section class=CARD aria-labelledby="usage-trend-title" data-usage-trend>
            <div class="flex flex-wrap items-start justify-between gap-2 p-3 sm:p-4">
                <div>
                    <h3 class="font-semibold" id="usage-trend-title">"Usage over time"</h3>
                    <p class="mt-0.5 text-xs text-muted">{format!("{dates} · {cadence} · UTC")}</p>
                </div>
                <div role="group" aria-label="Trend metric" class=SEGMENTS>
                    {Metric::ALL.into_iter().map(|item| view! {
                        <button type="button" class=SEGMENT data-usage-metric=item.id()
                            aria-pressed=move || (metric.get() == item).to_string()
                            on:click=move |_| metric.set(item)>{item.label()}</button>
                    }).collect_view()}
                </div>
            </div>
            {move || plot(&selection, metric.get())}
        </section>
    }
}

#[derive(Clone)]
struct Series {
    agent: Option<AgentId>,
    color: &'static str,
}

impl Series {
    fn name(&self) -> &str {
        self.agent.as_ref().map_or("Other agents", AgentId::as_str)
    }

    fn value(&self, bucket: &Bucket, metric: Metric, series: &[Self]) -> Option<f64> {
        if let Some(agent) = &self.agent {
            bucket
                .agents
                .get(agent)
                .and_then(|totals| metric.value(totals))
        } else {
            bucket
                .agents
                .iter()
                .filter(|(agent, _)| {
                    !series
                        .iter()
                        .any(|item| item.agent.as_ref() == Some(*agent))
                })
                .filter_map(|(_, totals)| metric.value(totals))
                .reduce(|a, b| a + b)
        }
    }
}

fn series(selection: &Selection, metric: Metric) -> Vec<Series> {
    if metric == Metric::Cache {
        return Vec::new();
    }
    let mut agents: Vec<_> = selection
        .groups(super::Dimension::Agent)
        .iter()
        .filter_map(|(key, group)| match key {
            Key::Agent(agent) => Some((agent, metric.value(&group.total)?)),
            Key::Model(_) | Key::Provider(_) => None,
        })
        .collect();
    agents.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.cmp(b)));
    let has_other = agents.len() > COLORS.len() - 1;
    let mut series: Vec<_> = agents
        .into_iter()
        .zip(COLORS.into_iter().take(COLORS.len() - 1))
        .map(|((agent, _), color)| Series {
            agent: Some(agent.clone()),
            color,
        })
        .collect();
    if has_other {
        series.push(Series {
            agent: None,
            color: COLORS[COLORS.len() - 1],
        });
    }
    series
}

fn top(buckets: &[Bucket], metric: Metric) -> f64 {
    if metric == Metric::Cache {
        return 1.0;
    }
    let max = buckets
        .iter()
        .filter_map(|bucket| metric.value(&bucket.total))
        .fold(0.0, f64::max);
    if max <= 0.0 {
        return if metric == Metric::Tokens { 4.0 } else { 1.0 };
    }
    let step = (max / 4.0).max(if metric == Metric::Tokens {
        1.0
    } else {
        0.0001
    });
    let base = 10.0_f64.powf(step.log10().floor());
    4.0 * base
        * [1.0, 2.0, 2.5, 5.0, 10.0]
            .into_iter()
            .find(|factor| factor * base >= step)
            .unwrap_or(10.0)
}

fn cache_line(buckets: &[Bucket]) -> String {
    let mut connect = false;
    let mut path = String::new();
    for (index, bucket) in buckets.iter().enumerate() {
        if let Some(rate) = bucket.total.cache_rate() {
            let cmd = if connect { 'L' } else { 'M' };
            let x = index * 100 + 50;
            let y = (1.0 - rate.clamp(0.0, 1.0)) * 100.0;
            path.push_str(&format!("{cmd}{x} {y:.3} "));
            connect = true;
        } else {
            connect = false;
        }
    }
    path
}

fn label(bucket: &Bucket) -> String {
    if bucket.first == bucket.last {
        short_date(bucket.first)
    } else {
        format!("{}–{}", short_date(bucket.first), short_date(bucket.last))
    }
}

fn plot(selection: &Selection, metric: Metric) -> impl IntoView + use<> {
    let series = series(selection, metric);
    let buckets = &selection.buckets;
    let count = buckets.len();
    let top = top(buckets, metric);
    let explore = RwSignal::new(None::<usize>);
    let pinned = RwSignal::new(None::<usize>);
    let lines = (0..=4)
        .map(|tick| {
            let top = top * (4 - tick) as f64 / 4.0;
            view! {
                <div class="usage-gridline" style:top=format!("{}%", tick * 25)>
                    <span>{metric.display(Some(top))}</span>
                </div>
            }
        })
        .collect_view();
    let line = (metric == Metric::Cache).then(|| view! {
        <svg class="usage-cache-line" viewBox=format!("0 0 {} 100", count * 100) preserveAspectRatio="none" aria-hidden="true">
            <path d=cache_line(buckets) fill="none" stroke="currentColor" stroke-width="2" vector-effect="non-scaling-stroke" />
        </svg>
    });
    let columns = buckets.iter().enumerate().map(|(index, bucket)| {
        let value = metric.value(&bucket.total);
        let value_text = metric.display(value);
        let date = label(bucket);
        let absent_or_partial = if value.is_none() {
            ", not reported".to_owned()
        } else if metric == Metric::Cost && bucket.total.no_price() > 0 {
            format!(", priced subtotal, {} unpriced", bucket.total.no_price())
        } else { String::new() };
        let pieces = if metric == Metric::Cache {
            value.map(|rate| view! { <span class="usage-chart-point" style:bottom=format!("{:.3}%", rate.clamp(0.0, 1.0) * 100.0)></span> }).into_any()
        } else if let Some(value) = value {
            if value == 0.0 {
                // A visible baseline marker for measured zero, never for a gap.
                view! { <span class="usage-chart-zero"></span> }.into_any()
            } else {
                view! { <span class="usage-stack">{series.iter().filter_map(|item| {
                    let n = item.value(bucket, metric, &series)?;
                    (n > 0.0).then(|| view! { <span data-series=item.color style:height=format!("{:.4}%", 100.0 * n / top)></span> })
                }).collect_view()}</span> }.into_any()
            }
        } else {
            ().into_any()
        };
        view! {
            <button type="button" class="usage-bucket" data-usage-bucket=index
                aria-label=format!("{date}: {value_text}{absent_or_partial}")
                aria-pressed=move || (pinned.get() == Some(index)).to_string()
                on:pointerenter=move |event| { if event.pointer_type() != "touch" { explore.set(Some(index)); } }
                on:pointerleave=move |_| explore.set(None)
                on:focus=move |_| explore.set(Some(index))
                on:blur=move |_| explore.set(None)
                on:click=move |_| {
                    pinned.update(|pinned| *pinned = (*pinned != Some(index)).then_some(index));
                    explore.set(None);
                }
                on:keydown=move |event| { if event.key() == "Escape" { pinned.set(None); explore.set(None); } }
            ><span aria-hidden="true" class="usage-bucket-art">{pieces}</span></button>
        }
    }).collect_view();
    let dates = buckets
        .iter()
        .map(|bucket| view! { <span>{short_date(bucket.first)}</span> })
        .collect_view();
    let tips: Vec<_> = buckets
        .iter()
        .map(|bucket| {
            let mut rows = Vec::new();
            let totals = &bucket.total;
            let value = metric.value(totals);
            if value.is_none() {
                rows.push(("No data reported".into(), String::new()));
            } else if metric == Metric::Cache {
                rows.push((
                    "Reads / covered input".into(),
                    format!(
                        "{} / {}",
                        tokens(Some(totals.0.cache_rate_read_tokens)),
                        tokens(Some(totals.0.cache_rate_input_tokens))
                    ),
                ));
            } else {
                if metric == Metric::Cost && totals.no_price() > 0 {
                    rows.push((
                        cost_label(totals).into(),
                        format!("{} unpriced", totals.no_price()),
                    ));
                }
                for item in &series {
                    if let Some(value) = item.value(bucket, metric, &series) {
                        rows.push((item.name().to_owned(), metric.display(Some(value))));
                    }
                }
            }
            (label(bucket), metric.display(value), rows)
        })
        .collect();
    let legend = if metric == Metric::Cache {
        view! { <span><i data-series="accent"></i>"Weighted cache-read rate"</span> }.into_any()
    } else {
        series.iter().map(|item| view! { <span><i data-series=item.color></i>{item.name().to_owned()}</span> }).collect_view().into_any()
    };
    let note = match metric {
        Metric::Cost => "USD · priced usage only",
        Metric::Tokens => "Inclusive input + output",
        Metric::Cache => "Only input with cache data",
    };
    view! {
        <div class="usage-chart" style=format!("--usage-buckets:{count}")>
            <div class="usage-plot">
                <div class="usage-gridlines" aria-hidden="true">{lines}</div>
                {line}
                <div class="usage-buckets" role="group" aria-label="Trend buckets">{columns}</div>
                {move || explore.get().or_else(|| pinned.get()).map(|index| {
                    let (date, value, details) = &tips[index];
                    let position = (index as f64 + 0.5) / count as f64 * 100.0;
                    view! {
                        <div class="usage-tooltip" style:--usage-position=format!("{position:.3}%") role="tooltip" data-usage-tooltip>
                            <div class="flex items-center justify-between gap-2 font-semibold">
                                <span>{date.clone()}</span><span>{value.clone()}</span>
                            </div>
                            {details.iter().map(|(key, value)| view! {
                                <div class="mt-1 flex justify-between gap-2 text-xs text-fg-2">
                                    <span class="truncate" title=key.clone()>{key.clone()}</span><span class="shrink-0 tabular-nums">{value.clone()}</span>
                                </div>
                            }).collect_view()}
                        </div>
                    }
                })}
            </div>
            <div class="usage-x-labels" aria-hidden="true">{dates}</div>
        </div>
        <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 pb-3 text-xs text-muted sm:px-4 sm:pb-4">
            <div class="usage-legend">{legend}</div>
            <p>{note}" · "{DASH}" means unavailable"</p>
        </div>
    }
}
