# Contributor Guide

## Commits

Keep commits focused on one logical change. Use the repository's conventional
subject style: `type(scope): imperative summary`, for example
`refactor(engine): remove obsolete decoder`. Omit the scope for repository-wide
changes when no single component owns the work.

A user-visible change adds one line under `## Unreleased` in
`docs/site/changelog.md`, in the same commit: what changed, in plain words,
with a link to its page. A change users must act on when they upgrade (a
renamed or removed key, command, flag, or permission action) says what to
do instead.

Before pushing a change that adds or changes a tool, a tool parameter, a
tool result, or a permission action, check it against [Tool and permission
names](#tool-and-permission-names).

## Compatibility

The client, plugin, and runtime protocols and session history follow
`docs/site/specs/compatibility-v1.md`; `docs/site/reference/compatibility.md`
states its rules for contributors. Every wire change must pass
`crates/protocol/scripts/check-compat.py` (run by `check-schema-additive.sh`)
with the right semver bump: additions are minor, breaking changes major.
Readers tolerate information they do not know; commands and writers stay
strict. The frozen corpora in `crates/protocol/compat/corpus/` and the golden
session logs in `crates/engine/tests/fixtures/history/` are never
regenerated; a change that fails them breaks data earlier builds wrote.

Cookie 0.4.0 reads session history of format 7 and later, and from 0.4.0 on
history stays readable: every later build reads and appends to the logs 0.4.0
wrote. A log of an older format, or of none, is refused with an error that
says so and is left as it is on disk. There is no conversion code. A
history-format bump keeps its readers for every format since 7 and raises a
log with a `history_format_raised` record; one that would need to rewrite logs
needs a new decision first. Everywhere else, prefer removing obsolete aliases,
migrations, and compatibility decoders over carrying them forward.

## Configuration

Configuration is strict. Unknown keys, removed `schema` or `schema_version`
fields, wrong types, and malformed values are hard errors. Do not silently
ignore fields, migrate authored files, or upconvert old shapes.
Every configuration-surface change must update the configuration reference and
cover defaults, strict unknown-field handling, and boundary semantics in tests.

## Tool and permission names

**Before every push, check each tool, tool parameter, tool result, and
permission action the change adds or changes against the rules below**, built-in tools of the
engine and of the coding runtime alike. A change that breaks one is not
pushed; fix it, or ask the user for an exception and record it in the
change's spec. `docs/site/specs/tool-naming.md` gives the reasons.
`built_in_tool_schemas_keep_one_shape` in
`crates/cookie_agent/tests/integration/tool_reference.rs` enforces the
schema rules it can; the rest is on the reviewer.

Tool names:

1. `snake_case`; words are never run together (`web_fetch`, not
   `webfetch`).
2. A family of tools over one kind of thing is `<noun>_<verb>`, the noun
   singular: `cron_create`, `asset_list`, `memory_read`.
3. A lone tool is a verb (`read`, `transfer`) or `<verb>_<noun>`
   (`attach_machine`, `send_message`, `read_artifact`).
4. Verbs: `read` returns one thing's content (never `get`); `list`;
   `create` makes something new (never `set`); `update` changes members;
   `edit` replaces exact text; `write` creates or replaces a whole thing;
   `delete`; `run`.

Parameters:

5. The parameter naming an existing thing is called after the thing:
   `cron`, `webhook`, `forward`, `asset`, `memory`, `artifact`, `subagent`,
   `job`. Never `id` or `<noun>_id`.
6. A handle carries its kind as a prefix: `cron_…`, `wh_…`, `fw_…`,
   `asset_…`, `job_…`.
7. One concept has one name everywhere: `mode` (`steer`/`queue`), `title`
   (a display label, at most 96 characters), `content` (text a call stores
   or sends), `machine`, `path`, `background`, `offset`, `limit`,
   `expires_in_hours`. Reuse these before inventing a name.

Schemas:

8. A limit (a count, a size, a duration) is an integer where 0 or less
   means no limit, or the most the tool allows; never a string sentinel
   such as `"never"` or `"unlimited"`, and never a `minimum` of 1.
9. A paging `offset` is 1-based, and a negative one counts back from the
   end; a paging `limit` defaults to 2000 lines.
10. Every optional parameter with a fixed default declares it (`default`);
    a default that depends on the session is stated in the description.
11. Arguments are strict at every depth: unknown members are refused. A
    tool whose arguments embed protocol types parses with
    `parse_args_strict` and publishes `strict_schema`; every other one uses
    `deny_unknown_fields` types.
12. Every parameter has a description; descriptions keep no wrapped-line
    breaks, and schemas carry no meta-schema, Rust type names, or `x-`
    keywords (`authoring::schema` does this).

Permissions:

13. An action is one `snake_case` noun naming the area its tools work in:
    the family's noun (`cron` for `cron_*`), or for a lone tool its name or
    the thing it makes (`bash`, `web_fetch`, `share`). Never a verb phrase
    or another tool's name.
14. The resource says what a call touches or does: a path, a command, a
    URL, a target kind, or an operation.
15. Where reading is granted apart from changing, the changing half is
    `<area>_write` (`memory_write`).
16. The one exception: the file actions `read` and `write` are verbs,
    because their resource is the path.
17. A family's listing tool declares no permission of its own: it is
    offered whenever another tool of the family is, never asks, and shows
    only what the session's rules allow or ask for.

Tool results:

18. A result is easy to understand for the model reading it: say what
    happened in plain words, with the names it needs to act on.
19. A failure the model can recover from says how: name what was wrong and
    what is accepted instead. An unknown parameter lists the parameters
    the tool takes; an unknown value, the values allowed; a refused call,
    the step that would let it through (another tool to call, a value to
    use, a permission to ask for). A failure it cannot recover from says
    so, so it stops retrying.

## TUI

Mouse targets resolve in one place, `App::pointer_target_at`
(`crates/tui/src/ui/app/pointer.rs`): clicks act on its result and hover
highlights it. A new click target is a new `PointerTarget` variant and must
paint a visible hover in `apply_hover`; only text fields, whose caret is their
affordance, stay hover-quiet (`PointerTarget::is_hoverable`). The sweep in
`crates/tui/src/ui/transcript/tests/pointer.rs` checks every target hovers
visibly, so reach the new target from one of its surfaces.

## Appearance

Do not add tests that pin colours, styles, classes, or how things look;
test behaviour. The same goes for the exact wording of labels and other
display strings: a test that pins `Worked for 1m 23s · 7 tool calls`
catches only deliberate changes. Test what the text is made from instead:
the counts and states behind it, the arithmetic that formats it (such as a
duration's boundaries), which line or row shows when, and that a cached
row draws again when what it shows changes. For the look itself, the agent
making an appearance change in either client looks at it before
committing: the TUI through the ignored `render_preview` test and
`scripts/tui_preview_png.py`, the web page in headless Chrome
(`scripts/web-screenshots.sh`, or a page driven like the ones in
`scripts/web-e2e/`), in light and dark.

## Gate Tiers

Before committing, run focused tests for the behavior you changed. Include
relevant callers or clients when a change crosses components, but do not
run entire dependent-crate suites or the full gate script by default.
For example, use `cargo nextest run --locked -p <crate> -E 'test(<name>)'`
or `scripts/test-web-page.sh <scenario>`. Leave broad coverage to CI.

`scripts/check-changed.sh [base]` is available when a broader gate run is
explicitly wanted; `-n` lists the commands without running them. On Linux,
when the disk is busy, running filesystem-heavy tests with `TMPDIR` in a
fresh directory under `/dev/shm` can help; remove the directory afterwards.

The CI-only tier is the Rust 1.88 MSRV build, the Windows build and tests,
the full workspace test run, the release target checks (pull requests
only), and the release gates (`cargo audit`, `cargo deny`, and the release
workflow's secret scan of the binary it ships). Run one of them locally
only when the change is aimed at it: a Windows-only path (`cargo check --target x86_64-pc-windows-msvc
--all-targets`), a language feature or dependency that may need a newer
Rust than 1.88, or release metadata.

Pushes that change only `docs/**`, Markdown files, or `mkdocs.yml` skip the
CI workflow (the Documentation workflow still builds the site), except for
the pages the tests above keep in step with the code. Pushes publish no
prerelease: the nightly comes from CI's daily run on `main` (`RELEASING.md`).

## Build Output

Cargo never removes stale artifacts from a `target` directory. The many
profiles and targets here (debug, `ci`, `web`, wasm, Windows checks), and one
linked test binary per test target, grow it by gigabytes a day, and a
long-lived one reaches terabytes.

- A worktree builds into its own `target`. Remove the worktree, and with it
  that `target`, as soon as its branch lands or is abandoned, and delete the
  branch.
- Never point `CARGO_TARGET_DIR` at a temporary or scratch directory that
  outlives the task. Write gate and test logs there, not builds.
- Tests that need files make them under a `tempfile` directory that removes
  itself, never a fixed path under the system temp directory.
  `test-support/config_harness.rs` removes each test process's isolated home
  as the process exits.
- When a `target` grows large, `cargo clean` it. A compiler cache such as
  sccache keeps the next build reasonable.

## Gates

CI runs these gates. They are not the default local test plan. Use locked
dependency resolution for builds and tests. Tests run under
[cargo-nextest](https://nexte.st) (`.config/nextest.toml`), each in its own
process and never retried, and the doctests, which nextest skips, under
`cargo test`:

```sh
cargo build --locked --workspace --all-targets
cargo nextest run --workspace --locked --no-fail-fast
cargo test --doc --workspace --locked
```

Run formatting and Clippy with warnings denied under stable and the Rust 1.88
MSRV:

```sh
cargo fmt --all -- --check
cargo +stable clippy --locked --workspace --all-targets -- -D warnings
cargo +1.88.0 clippy --locked --workspace --all-targets -- -D warnings
```

Check the browser side for `wasm32-unknown-unknown` and build the web client
bundle (`scripts/build-web.sh` needs trunk 0.21.14). `scripts/build-web.sh
--fast` builds it in seconds once warm, larger and unoptimized, for local
browser runs; CI and releases build the real one:

```sh
cargo clippy --locked --target wasm32-unknown-unknown -p cookie_agent_protocol -p cookie_agent_protocol_transport --features cookie_agent_protocol_transport/websocket -p cookie_agent_client_state -p cookie_agent_web --all-targets -- -D warnings
scripts/build-web.sh
```

Run the headless-Chrome suites after changing the protocol client, the
web client, or what the daemon serves to browsers. They need Google Chrome
or Chromium (`CHROME` overrides; a snap's private `/tmp` breaks them), a
matching chromedriver, which `scripts/web-e2e/chrome.sh` downloads from
Chrome for Testing when none is on `PATH` (`CHROMEDRIVER` overrides), and,
for the first, `wasm-bindgen-test-runner` of the `wasm-bindgen` version in
`Cargo.lock`; CI runs both in its `web` job:

```sh
scripts/test-wasm-client.sh
scripts/test-web-page.sh
```

`scripts/test-web-page.sh <scenario>...` runs only the scenarios named in
`SCENARIOS` (`scripts/web-e2e/scenarios.py`) and those they build on;
without names it runs them all, its groups side by side, each with its own
daemons and browser.

Check the protocol compatibility baselines, documentation, and dependency policy:

```sh
crates/protocol/scripts/check-schema-additive.sh
./scripts/build-docs.sh
cargo deny --locked check advisories licenses sources
python3 scripts/third-party-notices.py --check
```

`THIRD-PARTY-NOTICES.txt` lists every crate the `cookie` binary and the web
page are built from, with the license texts; release archives, the web
page's Settings › About, and the TUI's `/about` carry it. After changing
dependencies, regenerate it with `python3 scripts/third-party-notices.py`
and commit the result.

`./scripts/build-docs.sh` builds workspace rustdoc and runs MkDocs in strict
mode; `--no-rustdoc` skips rustdoc for changes to the prose alone. `check-schema-additive.sh` compares the generated protocol schemas with
the baselines in `crates/protocol/compat/`; after changing a wire type, a
method, or a protocol version, regenerate them with
`crates/protocol/scripts/update-compat-baseline.sh` and commit the result.

The three protocol versions are the semver constants
`CLIENT_PROTOCOL_VERSION`, `PLUGIN_PROTOCOL_VERSION`, and
`RUNTIME_PROTOCOL_VERSION` in `crates/protocol/src/semver.rs`. Bumping one
regenerates its baseline and, in the same commit, updates every
human-readable reference to it. For the client version: a new entry in
`docs/site/reference/protocol-changelog.md` and the version in
`docs/site/reference/protocol.md`. For the plugin and runtime versions:
`docs/site/reference/runtime-protocol.md`,
`docs/site/development/plugins.md`, and, for the runtime version, a new
entry in `docs/site/reference/runtime-protocol-changelog.md`. Search for the old version string;
`docs/site/api/**` is generated and excluded.

Tool-emitted system-role messages must not mutate the initial model-history
system turn. Materialize them at the emission point as user turns beginning
with `[tool-emitted system message; materialized as user history]`; this keeps
the cacheable system prefix stable across replay.

Tool prompt sections are composed at run admission, at a refresh point or
when no prompt is in force, and again only at a native checkpoint inside a
run; each composition that differs from the prompt in force is recorded as
`system_prompt_composed`. They never mutate `history[0]` otherwise.
