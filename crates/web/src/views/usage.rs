//! Workspace-wide Usage, separate from the session Usage sheet.

mod data;
mod trend;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use cookie_agent_client_state::format::{
    compact_count, format_cost_usd, format_count, format_percent,
};
use cookie_agent_protocol::{ProjectId, WorkspaceUsageParams, WorkspaceUsageResult};
use jiff::{civil::Date, tz::TimeZone};
use leptos::{html, prelude::*};

use crate::{
    app::Connection,
    icons::{Glyph, Icon},
    workspace::Workspace,
};

use self::data::{
    Column, Dimension, Filters, Group, Key, Metric, Project, Provider, Range, Selection, Sort,
    Totals,
};

const DASH: &str = "—";
const CARD: &str = "rounded-xl border border-line bg-surface-2";
const CONTROL: &str = "min-h-11 rounded-lg border border-line-2 bg-surface-2 px-2.5 text-sm text-fg hover:bg-hover sm:min-h-9";
const SEGMENTS: &str =
    "inline-flex w-fit shrink-0 items-center gap-0.5 rounded-lg border border-line bg-sunken p-0.5";
const SEGMENT: &str = "min-h-10 whitespace-nowrap rounded-md px-3 text-xs font-medium text-fg-2 hover:bg-hover aria-pressed:bg-raised aria-pressed:font-semibold aria-pressed:text-fg aria-pressed:shadow-[0_0_0_1px_var(--color-line)] sm:min-h-7";

fn usd(value: Option<f64>) -> String {
    value.map_or_else(
        || DASH.into(),
        |cost| {
            if cost == 0.0 {
                "$0.00".into()
            } else {
                format_cost_usd(cost)
            }
        },
    )
}

fn tokens(value: Option<u64>) -> String {
    value.map_or_else(|| DASH.into(), compact_count)
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| DASH.into(), format_percent)
}

fn cost_label(totals: &Totals) -> &'static str {
    match (
        totals.0.estimated_cost_usd,
        totals.0.reported_cost_usd,
        totals.no_price(),
    ) {
        (_, _, missing) if missing > 0 && totals.cost().is_some() => "Priced subtotal",
        (Some(_), Some(_), _) => "Estimated + reported cost",
        (None, Some(_), _) => "Reported cost",
        _ => "Estimated cost",
    }
}

fn cost_note(total: &Totals) -> String {
    match (total.cost(), total.no_price()) {
        (None, _) => "No priced activity".into(),
        (Some(_), 0) => "Priced usage · USD".into(),
        (Some(_), missing) => format!("{} unpriced · USD", format_count(missing)),
    }
}

fn coverage_note(total: &Totals) -> String {
    format!(
        "{} of {} completions reported tokens",
        format_count(total.0.token_reports),
        format_count(total.0.completions)
    )
}

fn short_date(day: Date) -> String {
    day.strftime("%b %-d").to_string()
}

fn period(start: Date, end: Date) -> String {
    if start.year() == end.year() {
        format!("{}–{}, {}", short_date(start), short_date(end), end.year())
    } else {
        format!(
            "{}–{}",
            start.strftime("%b %-d, %Y"),
            end.strftime("%b %-d, %Y")
        )
    }
}

struct Report {
    result: WorkspaceUsageResult,
    range: Range,
    start: Date,
    today: Date,
}

impl Report {
    fn new(result: WorkspaceUsageResult, range: Range) -> Result<Self, String> {
        let today = result
            .today
            .parse()
            .map_err(|_| "The daemon returned an invalid UTC date.")?;
        let start = range
            .start(today)
            .ok_or("The daemon returned an invalid date range.")?;
        Ok(Self {
            result,
            range,
            start,
            today,
        })
    }
}

#[component]
pub(super) fn UsagePage(workspace: Workspace, connection: Connection) -> impl IntoView {
    let range = RwSignal::new(Range::Week);
    let filters = RwSignal::new(Filters::default());
    let metric = RwSignal::new(Metric::Cost);
    let dimension = RwSignal::new(Dimension::Agent);
    let sort = RwSignal::new(Sort::default());
    let report = LocalResource::new(move || {
        let range = range.get();
        let client = connection.workspace_usage_client();
        async move {
            let client = client.ok_or("Workspace usage is waiting for the daemon connection.")?;
            let result = client
                .workspace_usage(WorkspaceUsageParams { days: range.days() })
                .await
                .map_err(|error| crate::errors::describe(&error))?;
            Report::new(result, range).map(Arc::new)
        }
    });
    let projects = Memo::new(move |_| {
        let mut options: BTreeMap<ProjectId, String> = workspace.projects.with(|projects| {
            projects
                .iter()
                .map(|project| (project.id.clone(), project.name.to_string()))
                .collect()
        });
        report.map(|report| {
            if let Ok(report) = report {
                for id in report
                    .result
                    .rows
                    .iter()
                    .filter_map(|row| row.project.as_ref())
                {
                    options.entry(id.clone()).or_insert_with(|| id.to_string());
                }
            }
        });
        // A historical project can disappear from a shorter range. Its
        // selection stays in place and gets the normal filtered empty state.
        if let Project::Named(id) = filters.with(|filters| filters.project.clone()) {
            options.entry(id.clone()).or_insert_with(|| id.to_string());
        }
        let mut options: Vec<_> = options.into_iter().collect();
        options.sort_by(|(a, name), (b, other)| name.cmp(other).then_with(|| a.cmp(b)));
        options
    });
    let providers = Memo::new(move |_| {
        let mut options = BTreeSet::new();
        report.map(|report| {
            if let Ok(report) = report {
                options.extend(report.result.rows.iter().map(Provider::of));
            }
        });
        // Keep the selected provider even when it had no work in the new range.
        if let Some(provider) = filters.with(|filters| filters.provider.clone()) {
            options.insert(provider);
        }
        options
    });
    let scope_label = Signal::derive(move || {
        filters.with(|filters| {
            let project = match &filters.project {
                Project::All => "All projects".to_owned(),
                Project::Unassigned => "Unassigned".to_owned(),
                Project::Named(id) => projects.with(|options| {
                    options
                        .iter()
                        .find(|(key, _)| key == id)
                        .map_or_else(|| id.to_string(), |(_, name)| name.clone())
                }),
            };
            match &filters.provider {
                Some(provider) => format!("{project} · {}", provider.label()),
                None => project,
            }
        })
    });
    let dialog = NodeRef::<html::Dialog>::new();
    let detail = RwSignal::new(DialogContent::Accounting(Totals::default()));
    let opened = ArcRwSignal::new(false);
    let close_cleanup = opened.clone();
    on_cleanup(move || {
        if close_cleanup.get_untracked() {
            workspace.transient_closed();
        }
    });
    let on_open = opened.clone();
    let open = Callback::new(move |content| {
        let Some(dialog_element) = dialog.get_untracked() else {
            return;
        };
        detail.set(content);
        if dialog_element.show_modal().is_ok() {
            on_open.set(true);
            workspace.open_transient(Callback::new(move |_| {
                if let Some(dialog) = dialog.get_untracked() {
                    dialog.close();
                }
            }));
        }
    });
    view! {
        <div id="workspace-usage" data-usage-dashboard data-page-body class="min-h-0 flex-1 overflow-y-auto px-3 py-4 sm:px-8 sm:py-6">
            <div class="mx-auto flex w-full max-w-[68rem] min-w-0 flex-col gap-4 sm:gap-5">
                {super::view_header("Usage", "Model costs, tokens, and prompt caching across sessions.", view! {
                    <label class="relative min-w-0">
                        <span class="sr-only">"Project"</span>
                        <Glyph icon=icondata::LuFolder class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
                        <select class=format!("{CONTROL} max-w-48 pl-8") data-usage-project
                            on:change=move |event| filters.update(|filters| filters.project = Project::from_value(&event_target_value(&event)))>
                            <option value="all" prop:selected=move || filters.with(|filters| filters.project == Project::All)>"All projects"</option>
                            <For each=move || projects.get() key=|(id, name)| (id.clone(), name.clone())
                                children=move |(id, name)| {
                                    let filter = Project::Named(id);
                                    let value = filter.value().to_owned();
                                    view! { <option value=value prop:selected=move || filters.with(|filters| filters.project == filter)>{name}</option> }
                                }
                            />
                            <option value="unassigned" prop:selected=move || filters.with(|filters| filters.project == Project::Unassigned)>"Unassigned"</option>
                        </select>
                    </label>
                    <label class="relative min-w-0">
                        <span class="sr-only">"Provider"</span>
                        <Glyph icon=icondata::LuPlug class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
                        <select class=format!("{CONTROL} max-w-48 pl-8") data-usage-provider
                            on:change=move |event| filters.update(|filters| filters.provider = Provider::from_value(&event_target_value(&event)))>
                            <option value="all" prop:selected=move || filters.with(|filters| filters.provider.is_none())>"All providers"</option>
                            <For each=move || providers.get() key=Provider::value
                                children=move |provider| {
                                    let value = provider.value();
                                    let name = provider.label();
                                    view! { <option value=value prop:selected=move || filters.with(|filters| filters.provider.as_ref() == Some(&provider))>{name}</option> }
                                }
                            />
                        </select>
                    </label>
                    <label class="relative">
                        <span class="sr-only">"Date range"</span>
                        <Glyph icon=icondata::LuCalendarDays class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
                        <select class=format!("{CONTROL} pl-8") data-usage-days data-usage-range prop:value=move || range.get().days().to_string()
                            on:change=move |event| range.set(if event_target_value(&event) == "30" { Range::Month } else { Range::Week })>
                            <option value="7">"Last 7 days"</option>
                            <option value="30">"Last 30 days"</option>
                        </select>
                    </label>
                })}
                {move || match report.get() {
                    Some(Ok(report)) if report.range == range.get() => view! {
                        <Dashboard report filters scope_label metric dimension sort open />
                    }.into_any(),
                    Some(Err(error)) => view! {
                        <div role="status" class="flex flex-wrap items-center gap-2 rounded-lg border border-line px-3 py-3 text-sm">
                            <p class="min-w-0 flex-1 break-words text-fg-2">{error}</p>
                            <button type="button" class=CONTROL on:click=move |_| report.refetch()>"Retry"</button>
                        </div>
                    }.into_any(),
                    _ => view! { <div role="status">{super::loading("Reading workspace usage…")}</div> }.into_any(),
                }}
            </div>
        </div>
        <dialog node_ref=dialog data-usage-detail aria-labelledby="usage-dialog-title" class="usage-dialog"
            on:close=move |_| {
                opened.set(false);
                workspace.transient_closed();
            }
            on:click=move |event| {
                // Only the outside of the padded dialog is the backdrop.
                if event.target() == event.current_target()
                    && let Some(dialog) = dialog.get_untracked()
                {
                    dialog.close();
                }
            }
        >
            <div class="flex items-start gap-3 border-b border-line p-4 sm:px-5">
                <h2 id="usage-dialog-title" class="min-w-0 flex-1 self-center break-words text-base font-semibold">{move || detail.with(DialogContent::title)}</h2>
                <button type="button" class=super::ICON_BUTTON autofocus aria-label="Close" title="Close"
                    on:click=move |_| { if let Some(dialog) = dialog.get_untracked() { dialog.close(); } }>
                    <Glyph icon=icondata::LuX class="text-lg" />
                </button>
            </div>
            <div class="flex flex-col gap-4 p-4 sm:p-5">{move || detail.with(dialog_body)}</div>
        </dialog>
    }
}

#[component]
fn Dashboard(
    report: Arc<Report>,
    filters: RwSignal<Filters>,
    scope_label: Signal<String>,
    metric: RwSignal<Metric>,
    dimension: RwSignal<Dimension>,
    sort: RwSignal<Sort>,
    open: Callback<DialogContent>,
) -> impl IntoView {
    let dates = period(report.start, report.today);
    let range = report.range;
    let status = collection_status(&report);
    let selection = Memo::new(move |_| {
        Arc::new(filters.with(|filters| {
            Selection::new(&report.result.rows, report.range, report.start, filters)
        }))
    });
    view! {
        {move || {
            let selection = selection.get();
            if selection.total.0.completions == 0 {
                let message = if filters.with(|filters| *filters == Filters::default()) {
                    "No usage was collected in this date range. New completed model requests and external agent rounds will appear here."
                } else {
                    "No usage matches these filters. Try a different project or provider, or a longer date range."
                };
                return view! { <div class=CARD data-usage-empty><p class="px-4 pt-4 text-xs text-muted">{format!("{dates} · UTC")}</p>
                    {super::empty_state(icondata::LuChartNoAxesColumnIncreasing, message)}
                </div> }.into_any();
            }
            let usage = selection.total.clone();
            let details = Arc::clone(&selection);
            view! {
                {summary(&usage, open)}
                <trend::Trend selection=Arc::clone(&selection) dates=dates.clone() range metric />
                <Breakdown selection=details dates=dates.clone() scope_label dimension sort open />
                <p class="text-xs leading-relaxed text-muted">
                    <button type="button" class="font-medium text-accent hover:underline" data-usage-accounting
                        on:click=move |_| open.run(DialogContent::Accounting(usage.clone()))>"How usage is counted"</button>
                    " · Totals reflect available data, not provider invoices."
                </p>
            }.into_any()
        }}
        {status}
    }
}

fn collection_status(report: &Report) -> impl IntoView + use<> {
    let result = &report.result;
    let began = result.collection_started_at.to_zoned(TimeZone::UTC);
    let checkpoint = result.checkpointed_at.map(|time| {
        format!(
            "Last disk checkpoint: {} UTC.",
            time.to_zoned(TimeZone::UTC).strftime("%Y-%m-%d %H:%M")
        )
    });
    let began = (began.date() >= report.start).then(|| {
        format!(
            "Collection began {} UTC; earlier activity is not included.",
            began.strftime("%Y-%m-%d %H:%M")
        )
    });
    let persistence = if !result.snapshots_enabled {
        Some("Disk snapshots are off. History starts with this daemon run.".to_owned())
    } else {
        checkpoint
    };
    let error = result.snapshot_error.clone();
    view! {
        {error.map(|error| view! {
            <p class=super::WARNING data-usage-snapshot-warning>
                <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0 text-warn" />
                <span class="min-w-0 break-words">"Usage snapshot problem: "{error}" Live collection can continue."</span>
            </p>
        })}
        <p class="empty:hidden text-xs leading-relaxed text-muted" data-usage-collection>
            {began} " " {persistence}
        </p>
    }
}

fn stat(icon: Icon, label: &'static str, value: String, note: String) -> impl IntoView {
    let title = value.clone();
    view! {
        <div class=format!("{CARD} min-w-0 px-3 py-3 sm:p-4")>
            <dt class="flex items-center gap-1.5 text-xs font-medium text-fg-2">
                <Glyph icon class="shrink-0 text-accent" />{label}
            </dt>
            <dd class="mt-1 text-2xl font-semibold tracking-tight tabular-nums sm:text-[1.75rem]" title=title>{value}</dd>
            <dd class="mt-1 text-xs leading-snug text-muted">{note}</dd>
        </div>
    }
}

fn summary(total: &Totals, open: Callback<DialogContent>) -> impl IntoView + use<> {
    let details = total.clone();
    let cache_note = if total.0.cache_rate_input_tokens == 0 {
        "No covered input".into()
    } else {
        format!(
            "{} of {} covered input",
            tokens(Some(total.0.cache_rate_read_tokens)),
            tokens(Some(total.0.cache_rate_input_tokens))
        )
    };
    view! {
        <dl aria-label="Usage totals" class="grid grid-cols-2 gap-2.5 lg:grid-cols-4" data-usage-summary>
            {stat(icondata::LuCircleDollarSign, cost_label(total), usd(total.cost()), cost_note(total))}
            {stat(icondata::LuLayers, "Total tokens", tokens(total.tokens()), format!("{} input · {} output", tokens(total.0.input_tokens), tokens(total.0.output_tokens)))}
            {stat(icondata::LuDatabase, "Cache hit rate", percent(total.cache_rate()), cache_note)}
            <div class="relative grid min-w-0">
                {stat(icondata::LuCircleCheck, "Usage coverage", percent(total.coverage()), coverage_note(total))}
                <button type="button" class="absolute right-1 top-8 grid size-10 place-items-center rounded-lg text-muted hover:text-accent sm:top-1"
                    aria-label="How usage coverage is counted" on:click=move |_| open.run(DialogContent::Accounting(details.clone()))>
                    <Glyph icon=icondata::LuInfo class="text-sm" />
                </button>
            </div>
        </dl>
    }
}

impl Dimension {
    const ALL: [Self; 3] = [Self::Agent, Self::Model, Self::Provider];

    fn id(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Provider => "provider",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Model => "Model",
            Self::Provider => "Provider",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Agent => "By agent",
            Self::Model => "By model",
            Self::Provider => "By provider",
        }
    }
}

impl Column {
    const ALL: [Self; 4] = [Self::Cost, Self::Tokens, Self::Cache, Self::Completions];

    fn id(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Tokens => "tokens",
            Self::Cache => "cache",
            Self::Completions => "completions",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cost => "Cost",
            Self::Tokens => "Tokens",
            Self::Cache => "Cache rate",
            Self::Completions => "Completions",
        }
    }
}

#[component]
fn Breakdown(
    selection: Arc<Selection>,
    dates: String,
    scope_label: Signal<String>,
    dimension: RwSignal<Dimension>,
    sort: RwSignal<Sort>,
    open: Callback<DialogContent>,
) -> impl IntoView {
    view! {
        <section class=CARD aria-labelledby="usage-breakdown-title" data-usage-breakdown>
            <div class="flex flex-wrap items-start justify-between gap-2 p-3 sm:p-4">
                <div>
                    <h3 class="font-semibold" id="usage-breakdown-title">"Breakdown"</h3>
                    <p class="mt-0.5 text-xs text-muted">"Open a row to see its token and cost details."</p>
                </div>
                <div role="group" aria-label="Group usage by" class=SEGMENTS>
                    {Dimension::ALL.into_iter().map(|group| view! {
                        <button type="button" class=SEGMENT data-usage-group=group.id()
                            aria-pressed=move || (dimension.get() == group).to_string()
                            on:click=move |_| dimension.set(group)>{group.label()}</button>
                    }).collect_view()}
                </div>
            </div>
            <table class="usage-table" aria-labelledby="usage-breakdown-title">
                <thead><tr>
                    <th scope="col" class="ps-3 text-left sm:ps-4">{move || dimension.get().name()}</th>
                    {Column::ALL.into_iter().map(|column| view! {
                        <th scope="col" class:usage-completions=column == Column::Completions
                            aria-sort=move || {
                                let sort = sort.get();
                                (sort.column == column).then_some(if sort.ascending { "ascending" } else { "descending" })
                            }>
                            <button type="button" data-usage-sort=column.id() class="usage-sort"
                                on:click=move |_| sort.update(|order| *order = order.select(column))>
                                {column.label()}
                                {move || {
                                    let sort = sort.get();
                                    (sort.column == column).then(|| view! {
                                        <Glyph icon=if sort.ascending { icondata::LuArrowUp } else { icondata::LuArrowDown } class="size-3 shrink-0 text-accent" />
                                    })
                                }}
                            </button>
                        </th>
                    }).collect_view()}
                </tr></thead>
                <tbody>{move || {
                    let dimension = dimension.get();
                    let order = sort.get();
                    let mut groups: Vec<_> = selection.groups(dimension).iter().collect();
                    groups.sort_by(|(ka, a), (kb, b)| order.compare(&a.total, &b.total).then_with(|| ka.cmp(kb)));
                    groups.into_iter().map(|(key, group)| {
                        breakdown_row(key, group, selection.total.cost(), dates.clone(), scope_label, open)
                    }).collect_view()
                }}</tbody>
            </table>
        </section>
    }
}

fn breakdown_row(
    key: &Key,
    group: &Group,
    all_cost: Option<f64>,
    dates: String,
    scope_label: Signal<String>,
    open: Callback<DialogContent>,
) -> impl IntoView + use<> {
    let name = key.label();
    let letter = name
        .chars()
        .next()
        .map_or('?'.to_string(), |ch| ch.to_uppercase().to_string());
    let provider = key.provider();
    let count = group.peers.len();
    let peers = if matches!(key, Key::Provider(Provider::Acp(_))) {
        "Upstream model not reported".to_string()
    } else {
        let unit = if matches!(key, Key::Model(_)) {
            "agent"
        } else {
            "model"
        };
        format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
    };
    let sub = provider
        .as_ref()
        .map_or_else(|| peers.clone(), |p| format!("{p} · {peers}"));
    let row = RowDetail {
        key: key.clone(),
        group: group.clone(),
        dates,
        scope: String::new(),
    };
    let title = name.clone();
    let aria = format!(
        "View details for {name}{}",
        provider
            .as_ref()
            .map_or_else(String::new, |p| format!(" ({p})"))
    );
    let total = &group.total;
    let share = total
        .cost()
        .zip(all_cost.filter(|cost| *cost > 0.0))
        .map(|(cost, all)| 100.0 * cost / all);
    let cost_sub = match (total.cost(), total.no_price()) {
        (None, _) => "Not priced".to_owned(),
        (Some(_), 0) => share.map_or_else(
            || "USD".to_owned(),
            |share| format!("{share:.0}% of priced"),
        ),
        (Some(_), missing) => format!("{} unpriced", format_count(missing)),
    };
    view! {
        <tr>
            <th scope="row" class="text-left">
                <button type="button" data-usage-row class="usage-row-button" title=title
                    aria-label=aria
                    on:click=move |_| {
                        let mut row = row.clone();
                        row.scope = scope_label.get_untracked();
                        open.run(DialogContent::Row(Box::new(row)));
                    }>
                    <span class="usage-avatar" aria-hidden="true">{letter}</span>
                    <span class="min-w-0 flex-1">
                        <span class="block truncate font-semibold">{name}</span>
                        <span class="block truncate text-xs font-normal text-muted">{sub}</span>
                    </span>
                    <Glyph icon=icondata::LuChevronRight class="hidden shrink-0 text-muted sm:inline-block" />
                </button>
            </th>
            <td>
                <div class="font-medium">{usd(total.cost())}</div>
                <div class="usage-cell-note">{cost_sub}</div>
                {share.map(|share| view! {
                    <div class="usage-share" aria-hidden="true" title=format!("{share:.1}% of priced usage")>
                        <span style:width=format!("{share:.2}%")></span>
                    </div>
                })}
            </td>
            <td>
                <div class="font-medium" title=total.tokens().map(format_count)>{tokens(total.tokens())}</div>
                <div class="usage-cell-note">{if total.tokens().is_none() { "Not reported".to_owned() } else {
                    format!("{} in · {} out", tokens(total.0.input_tokens), tokens(total.0.output_tokens))
                }}</div>
            </td>
            <td>
                <div class="font-medium">{percent(total.cache_rate())}</div>
                <div class="usage-cell-note">{if total.cache_rate().is_none() { "No covered input".to_owned() } else {
                    format!("{} read", tokens(Some(total.0.cache_rate_read_tokens)))
                }}</div>
            </td>
            <td class="usage-completions">
                <div class="font-medium">{format_count(total.0.completions)}</div>
                <div class="usage-cell-note">{format!("{} reported", format_count(total.0.token_reports))}</div>
            </td>
        </tr>
    }
}

#[derive(Clone)]
struct RowDetail {
    key: Key,
    group: Group,
    dates: String,
    scope: String,
}

#[derive(Clone)]
enum DialogContent {
    Accounting(Totals),
    Row(Box<RowDetail>),
}

impl DialogContent {
    fn title(&self) -> String {
        match self {
            Self::Accounting(_) => "How usage is counted".to_owned(),
            Self::Row(row) => row.key.label(),
        }
    }
}

fn dialog_body(content: &DialogContent) -> AnyView {
    match content {
        DialogContent::Accounting(total) => accounting(total).into_any(),
        DialogContent::Row(row) => row_detail(row).into_any(),
    }
}

fn accounting(totals: &Totals) -> impl IntoView + use<> {
    view! {
        <dl class="flex flex-col gap-4 text-sm [&_dt]:font-semibold [&_dd]:mt-1 [&_dd]:text-fg-2">
            <div><dt>"Cost is not a bill"</dt><dd>"Native costs are estimates. External agents may report their own USD amounts. Only priced activity contributes to the priced subtotal."</dd></div>
            <div><dt>"Missing is not zero"</dt><dd>{pricing_coverage(totals)} " A dash means unavailable; explicitly recorded zeroes are shown."</dd></div>
            <div><dt>"Each token is counted once"</dt><dd>"Total tokens are inclusive input plus output. Cached reads and writes are part of input; reasoning can already be part of output. The split shows only the amounts reported or derivable."</dd></div>
            <div><dt>"Cache hit rate is weighted by input"</dt><dd>"Cache reads divided by inclusive input, using only completions with comparable read and input data. Rates are not averaged."</dd></div>
            <div><dt>"Provider attribution"</dt><dd>"Native work is grouped by configured provider. An ACP agent is listed as its own reporting source; Cookie does not infer its upstream provider or model."</dd></div>
            <div><dt>"Coverage counts token reports"</dt><dd>{coverage_note(totals)}". A completed native model request or external agent round counts once. A context-window reading alone is not token usage."</dd></div>
        </dl>
    }
}

fn pricing_coverage(total: &Totals) -> String {
    format!(
        "{} priced · {} unpriced with tokens · {} with neither tokens nor price.",
        format_count(total.0.priced),
        format_count(total.0.unpriced),
        format_count(total.0.not_reported)
    )
}

fn row_detail(row: &RowDetail) -> impl IntoView + use<> {
    let total = &row.group.total;
    let subtitle = [
        row.key.provider(),
        Some(row.dates.clone()),
        Some(row.scope.clone()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut peers: Vec<_> = row.group.peers.iter().collect();
    peers.sort_by(|(a, x), (b, y)| Sort::default().compare(x, y).then_with(|| a.cmp(b)));
    let heading = match row.key {
        Key::Agent(_) => "Models used",
        Key::Model(_) => "Agents using this model",
        Key::Provider(Provider::Native(_)) => "Models used with this provider",
        Key::Provider(Provider::Acp(_)) => "Upstream model",
    };
    let split = [
        ("Inclusive input", total.0.input_tokens),
        ("Fresh input", total.0.fresh_input_tokens),
        ("Cache reads", total.0.cache_read_tokens),
        ("Cache writes", total.0.cache_write_tokens),
        ("Output", total.0.output_tokens),
        ("Reasoning", total.0.reasoning_tokens),
    ];
    view! {
        <p class="break-words text-xs text-muted">{subtitle} " · UTC"</p>
        <dl class="grid grid-cols-3 gap-2 rounded-lg bg-sunken p-3 text-sm tabular-nums [&_dt]:text-xs [&_dt]:text-muted [&_dd]:mt-0.5 [&_dd]:font-semibold">
            <div><dt>{cost_label(total)}</dt><dd>{usd(total.cost())}</dd></div>
            <div><dt>"Total tokens"</dt><dd>{tokens(total.tokens())}</dd></div>
            <div><dt>"Cache hit rate"</dt><dd>{percent(total.cache_rate())}</dd></div>
        </dl>
        <div>
            <h3 class="mb-2 text-sm font-semibold">{heading}</h3>
            <table class="usage-detail-table" aria-label=heading>
                <thead class="sr-only"><tr><th scope="col">"Attribution"</th><th scope="col">"Tokens"</th><th scope="col">"Cost"</th></tr></thead>
                <tbody>{peers.into_iter().map(|(peer, totals)| view! {
                    <tr>
                        <th scope="row" class="text-left font-medium">
                            {peer.label()}
                            <div class="text-xs font-normal text-muted">
                                {peer.provider().map(|p| format!("{p} · "))}{format!("{} token reports", format_count(totals.0.token_reports))}
                            </div>
                        </th>
                        <td>{tokens(totals.tokens())}</td>
                        <td>{usd(totals.cost())}
                            {(totals.cost().is_some() && totals.no_price() > 0).then(|| view! {
                                <div class="text-xs text-muted">"Priced subtotal"</div>
                            })}
                        </td>
                    </tr>
                }).collect_view()}</tbody>
            </table>
        </div>
        <div>
            <h3 class="mb-2 text-sm font-semibold">"Token detail"</h3>
            <table class="usage-detail-table" aria-label="Token detail"><tbody>{split.into_iter().map(|(label, value)| view! {
                <tr><th scope="row" class="text-left font-normal">{label}</th><td>{value.map_or_else(|| DASH.to_owned(), format_count)}</td></tr>
            }).collect_view()}</tbody></table>
            <p class="mt-1 text-xs text-muted">"The split shows available amounts; cache is part of input, not additional traffic."</p>
        </div>
        <div class="rounded-lg bg-sunken p-3 text-xs leading-relaxed text-fg-2">
            <strong>{coverage_note(total)}". "</strong>{pricing_coverage(total)}
            " A dash means unavailable, not zero."
            <div>{total.0.estimated_cost_usd.map(|value| format!("Native estimates: {}. ", usd(Some(value))))}
                {total.0.reported_cost_usd.map(|value| format!("Reported by external agents: {}.", usd(Some(value))))}
            </div>
        </div>
    }
}
