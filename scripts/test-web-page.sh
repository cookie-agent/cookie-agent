#!/usr/bin/env bash
# Runs the web client's browser scenarios (scripts/web-e2e/scenarios.py) in
# headless Chrome against real `cookie daemon`s in scratch homes: one with
# a scripted model (scripts/web-e2e/mock-model.py), a subagent, a skill, a
# runtime that never starts, the reference plugin, and MCP servers that want
# OAuth (scripts/web-e2e/mock-oauth.py), with, for the runtime_mcp group,
# MCP servers in its `local` runtime, for the memory group, an agent that
# keeps memory, and a second, empty
# one whose page is of another origin. Run scripts/build-web.sh first so the
# daemons embed the real page.
#
# Usage: scripts/test-web-page.sh [scenario ...]
#
# Without arguments it runs every scenario; with names (scenarios.py's
# SCENARIOS) only those and the scenarios they build on. Each group of
# scenarios runs with its own daemons, chromedriver, and browser, side by
# side with the other groups; each group's output follows once it is done.
#
# Needs Chrome or Chromium and a matching chromedriver
# (scripts/web-e2e/chrome.sh finds or fetches them; CHROME and CHROMEDRIVER
# override). With SCREENSHOT_DIR set, it saves a screenshot of each step.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# Every `cookie` here, the daemons the scenarios restart included, keeps off
# the network: the bundled model catalog, which a daemon does not refresh. A
# refresh recompiles every model under the lock that creating a session and
# submitting wait for, which on a busy CI runner held a page's first message
# past its waits.
export COOKIE_AGENT_TEST_BUNDLED_CATALOG=1

# shellcheck source=web-e2e/chrome.sh
source scripts/web-e2e/chrome.sh
find_chrome
CHROME_ARGS="$(chrome_args_json)"
export CHROME_ARGS
mapfile -t groups < <(python3 -I scripts/web-e2e/scenarios.py --plan "$@")
((${#groups[@]})) || exit 1
if [[ ! -f crates/web_assets/bundle/index.html ]]; then
    echo "no web bundle; run scripts/build-web.sh first" >&2
    exit 1
fi

cargo build --locked -p cookie_agent
cookie="${CARGO_TARGET_DIR:-$root/target}/debug/cookie"
if [[ -n "${SCREENSHOT_DIR:-}" ]]; then
    mkdir -p "$SCREENSHOT_DIR"
fi

scratch="$(mktemp -d)"
sets=()
cleanup() {
    for pid in "${sets[@]}"; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    rm -rf "$scratch"
}
trap cleanup EXIT

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# Stops what run_set started, which it lists in `pids`.
stop_set() {
    for pid in "${pids[@]}"; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    stop_browsers "$browsers"
}

# Runs scenarios $2... in a set of their own under directory $1: the mock
# model, the daemons and their homes, chromedriver, and one browser. Run it
# in a subshell: its exit stops them. (`pids` is not local, as the exit
# trap runs after the function's variables are gone; nor is `browsers`.)
run_set() {
    local scratch="$1"
    shift
    mkdir -p "$scratch"
    pids=()
    browsers="$scratch/browsers"
    trap stop_set EXIT
    trap 'exit 143' TERM

    python3 -I scripts/web-e2e/mock-model.py "$scratch/model.port" &
    pids+=("$!")
    for _ in $(seq 1 100); do
        [[ -s "$scratch/model.port" ]] && break
        sleep 0.1
    done
    model_port="$(cat "$scratch/model.port")"
    python3 -I scripts/web-e2e/mock-oauth.py "$scratch/oauth.port" &
    pids+=("$!")
    for _ in $(seq 1 100); do
        [[ -s "$scratch/oauth.port" ]] && break
        sleep 0.1
    done
    oauth_port="$(cat "$scratch/oauth.port")"

    # Writes home $1's config.toml: the top-level keys $3, a `[server]`
    # table on port $2, an `[approval]` table, then stdin.
    write_config() {
        local home="$1" port="$2" top="${3:-}"
        mkdir -p -m 700 "$home/.cookie-agent/agents" "$home/workspace"
        {
            [[ -n "$top" ]] && printf '%s\n\n' "$top"
            printf '[server]\nport = %s\n\n' "$port"
            # The scenarios answer the reviewer's escalations themselves.
            printf '[approval]\ndefault_mode = "auto_approve"\n\n'
            cat
        } >"$home/.cookie-agent/config.toml"
        chmod 600 "$home/.cookie-agent/config.toml"
    }

    # Starts the daemon of home $1 and sets `link` to what `cookie web` prints
    # for it. A debug daemon compiles the model catalog before it is ready,
    # seconds of CPU, while every group starts its daemons and browser at
    # once: on a cold four-core runner that takes longer than 20 s.
    #
    # `free_port` frees the port it finds, so a group starting beside this one
    # can take it before the daemon binds it: a daemon refused its port starts
    # again on another, written into its config.toml. `daemon_port` is the
    # port it listens on.
    start_daemon() {
        local home="$1" attempt pid
        for attempt in 1 2 3 4 5; do
            # A scenario holds a restarted daemon's start with the file.
            (cd "$home/workspace" && HOME="$home" COOKIE_AGENT_TEST_STARTUP_HOLD_FILE="$home/hold-start" \
                exec "$cookie" daemon >"$home/daemon.out" 2>"$home/daemon.err") &
            pid="$!"
            pids+=("$pid")
            echo "$pid" >"$home/daemon.pid"
            # The daemon takes connections at `daemon-ready` and serves
            # them once it says it is ready.
            for _ in $(seq 1 600); do
                grep -q '^cookie daemon ready$' "$home/daemon.out" 2>/dev/null && break
                kill -0 "$pid" 2>/dev/null || break
                sleep 0.1
            done
            grep -q '^cookie daemon ready$' "$home/daemon.out" && break
            grep -q 'Address already in use' "$home/daemon.err" || break
            wait "$pid" 2>/dev/null || true
            sed -i "s/^port = [0-9]*$/port = $(free_port)/" "$home/.cookie-agent/config.toml"
        done
        if ! grep -q '^cookie daemon ready$' "$home/daemon.out"; then
            echo "the daemon in $home did not get ready (attempt $attempt):" >&2
            cat "$home/daemon.err" >&2
            exit 1
        fi
        daemon_port="$(sed -n 's/^port = \([0-9]*\)$/\1/p' "$home/.cookie-agent/config.toml" | head -1)"
        link="$(HOME="$home" "$cookie" web)"
    }

    port="$(free_port)"
    allowing="$scratch/allowing"
    mkdir -p -m 700 "$allowing/.cookie-agent/agents" "$allowing/.cookie-agent/skills/greet" \
        "$allowing/workspace"
    cat >"$allowing/.cookie-agent/agents/primary.md" <<'AGENT'
---
description: Browser scenario agent
mode: primary
enabled: true
models:
  - { model: "custom.local/test", variant: null }
permissions:
  read: allow
  bash: ask
  subagent: allow
---
Help.
AGENT
    # The memory group's agent keeps memory, each user memory at most 1 KB.
    memory_config=""
    if [[ " $* " == *" memory_changes "* ]]; then
        sed -i 's/^  subagent: allow$/  subagent: allow\n  memory: allow\n  memory_write: allow/' \
            "$allowing/.cookie-agent/agents/primary.md"
        memory_config="
[memory]
user_max_bytes = 1024"
    fi
    cat >"$allowing/.cookie-agent/agents/helper.md" <<'AGENT'
---
description: Browser scenario subagent
mode: subagent
enabled: true
models:
  - { model: "custom.local/test", variant: null }
permissions:
  read: allow
  subagent: allow
---
Answer briefly.
AGENT
    # The internal agents a daemon gets from the official agents, which it
    # cannot fetch here: the bodies the engine's tests use, which are the
    # official ones.
    for internal in approval title; do
        {
            printf -- '---\ndescription: The %s agent of the browser scenarios\nmode: internal\nmodels:\n  - ${utility_model}\n  - ${parent_model}\nlimits:\n  timeout_ms: 30000\n---\n' "$internal"
            cat "$root/crates/engine/src/runtime_snapshot/test_agents/$internal.md"
        } >"$allowing/.cookie-agent/agents/$internal.md"
    done
    # A preset with its own root agent, for a project's default agent.
    mkdir -p -m 700 "$allowing/.cookie-agent/agents/review"
    cat >"$allowing/.cookie-agent/agents/review/builder.md" <<'AGENT'
---
description: Browser scenario preset agent
mode: primary
enabled: true
models:
  - { model: "custom.local/test", variant: null }
permissions:
  read: allow
---
Build.
AGENT
    cat >"$allowing/.cookie-agent/skills/greet/SKILL.md" <<'SKILL'
---
name: greet
description: Greet someone by name.
argument-hint: <name>
---
Say hello to $ARGUMENTS.
SKILL
    # A 48×32 PNG the scripted model reads, whose result is a media block,
    # and two it shows as assets, in other colours.
    python3 -I - "$allowing/workspace" <<'PY'
import struct, sys, zlib
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
for name, colour in [("dot", b"\xc0\x80\x40"), ("one", b"\x40\x80\xc0"), ("two", b"\x40\xc0\x80")]:
    rows = b"".join(b"\0" + colour * 48 for _ in range(32))
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 48, 32, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")
    open(sys.argv[1] + "/" + name + ".png", "wb").write(png)
PY
    # The pages the scripted agent saves as assets: one that probes its
    # sandbox, and a Markdown report.
    cat >"$allowing/workspace/figure.html" <<'HTML'
<!doctype html><html><head><style>body { margin: 0; }</style></head><body>
<p id="state">waiting</p><a id="jump" href="#mark">jump</a><div style="height: 260px; background: #eee"></div><p id="mark">mark</p>
<script>
var notes = [];
try { localStorage.setItem("probe", "1"); notes.push("storage-open"); } catch (e) { notes.push("storage-blocked"); }
try { void top.document.title; notes.push("page-open"); } catch (e) { notes.push("page-blocked"); }
document.getElementById("state").textContent = "ran " + notes.join(" ");
// Neither may resize the frame: neither comes from the viewer with its token.
top.postMessage({type: "cookie-asset-height", height: 9999}, "*");
top.postMessage({type: "cookie-asset-height", token: "guess", height: 9999}, "*");
</script></body></html>
HTML
    printf '# Report\n\nAll good.\n' >"$allowing/workspace/report.md"
    # A one-page PDF, which the PDF viewer draws.
    python3 - "$allowing/workspace/paper.pdf" <<'PY'
import sys
stream = b"BT /F1 24 Tf 72 720 Td (Paper draft) Tj ET"
objects = [
    b"<< /Type /Catalog /Pages 2 0 R >>",
    b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream",
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
]
pdf = b"%PDF-1.4\n"
offsets = []
for number, body in enumerate(objects, 1):
    offsets.append(len(pdf))
    pdf += b"%d 0 obj\n" % number + body + b"\nendobj\n"
xref = len(pdf)
pdf += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
pdf += b"".join(b"%010d 00000 n \n" % offset for offset in offsets)
pdf += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
open(sys.argv[1], "wb").write(pdf)
PY
    # The runtime_mcp group's `local` runtime hosts the stdio fixture MCP
    # server, one that cannot start, and the fixture once for the runtime
    # (`scope = "runtime"`), which the runtime panels list.
    runtime_mcp=""
    if [[ " $* " == *" runtime_mcp "* ]]; then
        runtime_mcp="
[runtimes.local.mcp.servers.fixture]
command = \"python3\"
args = [\"$root/crates/mcp/tests/fixtures/mcp_server.py\"]

[runtimes.local.mcp.servers.broken]
command = \"false\"

[runtimes.local.mcp.servers.shared]
command = \"python3\"
args = [\"$root/crates/mcp/tests/fixtures/mcp_server.py\"]
scope = \"runtime\""
    fi
    # The acp group's `local` runtime hosts the scripted ACP agent, and a
    # disabled one the agent picker shows dimmed.
    # The dictation group's daemon transcribes through the mock model's
    # provider (voice input spec section 5), and a local endpoint that is
    # never there, which it falls back from.
    speech_config=""
    if [[ " $* " == *" dictation "* ]]; then
        speech_config="
[speech]
max_seconds = 30
recording = \"wav\"

[[speech.backends]]
provider = \"custom.local\"
model = \"whisper-test\"

[[speech.backends]]
name = \"nowhere\"
endpoint = \"http://127.0.0.1:9/v1\"
model = \"whisper-test\"
"
    fi
    acp_agents=""
    if [[ " $* " == *" acp_agents "* || " $* " == *" acp_questions "* || " $* " == *" acp_subagent_reports "* || " $* " == *" acp_reconnect "* || " $* " == *" acp_restart "* || " $* " == *" workspace_usage "* ]]; then
        acp_agents="
[runtimes.local.acp.agents.fixture]
command = [\"python3\", \"$root/crates/engine/tests/fixtures/acp_agent.py\"]
description = \"Fixture agent\"

[runtimes.local.acp.agents.off]
command = [\"python3\", \"$root/crates/engine/tests/fixtures/acp_agent.py\"]
description = \"Disabled fixture\"
enabled = false"
    fi
    # Set up for onboarding (a provider and the default, small, and utility
    # models), so no first-run sheet covers the scenarios; the other daemon
    # has no provider and offers it.
    write_config "$allowing" "$port" 'default_model = "custom.local/test"
small_model = "custom.local/test"
utility_model = "custom.local/test"' <<TOML
[session_title]
generate_on_first_turn = false

[providers."custom.local"]
source = "custom"
endpoint = "http://127.0.0.1:$model_port/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }

[providers."custom.local".models.test]
display_name = "Scripted Model"
capabilities = { input = ["text", "image"], output = ["text"], context_tokens = 65536, output_tokens = 2048, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = { image = { mime_types = ["image/png", "image/jpeg"], max_bytes = 200000, max_count = 4 } } }

# A runtime whose instance never starts, for the retry and a refused card.
[runtimes.box]
command = ["false"]

# A second coding runtime on this machine, started on use.
[runtimes.alt]
command = ["$cookie", "runtime", "serve", "--stdio"]

[plugins.reference]
command = ["python3", "$root/examples/plugins/python/reference_plugin.py"]

# Remote MCP servers that want OAuth (mock-oauth.py), one for each way the
# page signs in.
[mcp.servers.oauth-tab]
url = "http://127.0.0.1:$oauth_port/mcp"

[mcp.servers.oauth-same]
url = "http://127.0.0.1:$oauth_port/mcp"

[mcp.servers.oauth-paste]
url = "http://127.0.0.1:$oauth_port/mcp"
$runtime_mcp
$acp_agents
$memory_config
$speech_config
TOML
    # Hold a runtime with its own home until the Files scenario switches away.
    if [[ " $* " == *" files_switch "* ]]; then
        mkdir -m 700 "$scratch/slow"
        touch "$allowing/hold-runtime"
        cat >>"$allowing/.cookie-agent/config.toml" <<TOML

[runtimes.slow]
command = ["sh", "-c", "while test -f '$allowing/hold-runtime'; do sleep 0.1; done; exec '$cookie' runtime serve --stdio"]
env = { HOME = "$scratch/slow", COOKIE_AGENT_TEST_MACHINE_ID = "slow-machine" }
startup_timeout_ms = 30000
TOML
    fi
    # Give the model three levels for the job editor's level control.
    if [[ " $* " == *" cron "* ]]; then
        sed -i 's/reasoning = false/reasoning = true/' "$allowing/.cookie-agent/config.toml"
        cat >>"$allowing/.cookie-agent/config.toml" <<'TOML'

[providers."custom.local".models.test.variants.low]
reasoning = { type = "effort", value = "low" }

[providers."custom.local".models.test.variants.medium]
reasoning = { type = "effort", value = "medium" }

[providers."custom.local".models.test.variants.high]
reasoning = { type = "effort", value = "high" }
TOML
    fi
    # The port the address scenario's tunnel would point at, set beforehand as
    # the usual one may be taken here.
    if [[ " $* " == *" address "* ]]; then
        printf '\n[public]\nlisten = "127.0.0.1:%s"\n' "$(free_port)" >>"$allowing/.cookie-agent/config.toml"
    fi
    # Give the Usage scenario a priced model so its cost chart has a real bucket.
    if [[ " $* " == *" workspace_usage "* ]]; then
        cat >>"$allowing/.cookie-agent/config.toml" <<'TOML'

[providers."custom.local".models.test.pricing]
input_per_million_usd = "30"
output_per_million_usd = "40"
cache_read_per_million_usd = "1"
cache_write_per_million_usd = "35"
TOML
    fi
    # A session made before the daemon starts, by another process: the daemon
    # lists it but has not loaded it, so the scenarios can hold its owner lock
    # as another cookie process would.
    held_session="$(cd "$allowing/workspace" && HOME="$allowing" "$cookie" run --json "hello from another process" |
        python3 -I -c 'import json, sys; print([json.loads(l) for l in sys.stdin if l.strip()][-1]["session_id"])')"
    # Keep this fixture among read history so earlier scenarios that switch
    # to another recent row do not open it before foreign_session locks it.
    python3 -I - "$allowing/.cookie-agent/unread.json" "$held_session" <<'PYTHON'
import json
import pathlib
import sys

marks = pathlib.Path(sys.argv[1])
if marks.is_file():
    state = json.loads(marks.read_text())
    state["sessions"] = [entry for entry in state["sessions"] if entry["session_id"] != sys.argv[2]]
    marks.write_text(json.dumps(state))
PYTHON
    # For the session list's window, sessions last active 45 and 80 days
    # ago, and one 120 days ago that is unread (age-sessions.py); aged.json
    # in the home names their ids.
    if [[ " $* " == *" session_list_older "* ]]; then
        aged=()
        for spec in "days45:45" "days80:80" "days120:120,unread"; do
            aged+=("${spec%%:*}:$(cd "$allowing/workspace" && HOME="$allowing" "$cookie" run --json "from ${spec%%:*} ago" |
                python3 -I -c 'import json, sys; print([json.loads(l) for l in sys.stdin if l.strip()][-1]["session_id"])')=${spec#*:}")
        done
        python3 -I scripts/web-e2e/age-sessions.py "$allowing/.cookie-agent" "$allowing/aged.json" "${aged[@]}"
    fi
    # For the default window's roll back, only old sessions: 40 and 60 days
    # ago, and the session made by another process moved back 100 days, all
    # read; aged.json names their ids.
    if [[ " $* " == *" session_list_rollback "* ]]; then
        aged=("held:$held_session=100")
        for spec in "days40:40" "days60:60"; do
            aged+=("${spec%%:*}:$(cd "$allowing/workspace" && HOME="$allowing" "$cookie" run --json "from ${spec%%:*} ago" |
                python3 -I -c 'import json, sys; print([json.loads(l) for l in sys.stdin if l.strip()][-1]["session_id"])')=${spec#*:}")
        done
        python3 -I scripts/web-e2e/age-sessions.py "$allowing/.cookie-agent" "$allowing/aged.json" "${aged[@]}"
    fi
    # A memory folder from before projects: the daemon makes it the project
    # `e2e` at start, which the memory scenario writes into.
    mkdir -p "$allowing/.cookie-agent/memory/projects/e2e"
    start_daemon "$allowing"
    port="$daemon_port"
    allowing_link="$link"
    mkdir -p "$allowing/second" "$allowing/elsewhere"
    # A runtime that dialled in once and went away: its card is offline.
    roamer="$scratch/roamer"
    mkdir -p -m 700 "$roamer"
    (HOME="$roamer" exec "$cookie" runtime serve --daemon "ws://127.0.0.1:$port/ws" --id roamer \
        --token "${allowing_link##*#token=}" >"$roamer/out" 2>"$roamer/err") &
    roamer_pid="$!"
    for _ in $(seq 1 100); do
        grep -qi "connected\|ready" "$roamer/err" "$roamer/out" 2>/dev/null && break
        sleep 0.1
    done
    sleep 1
    kill "$roamer_pid" 2>/dev/null || true
    wait "$roamer_pid" 2>/dev/null || true
    other_port="$(free_port)"
    write_config "$scratch/other" "$other_port" </dev/null
    start_daemon "$scratch/other"
    other_port="$daemon_port"
    other_link="$link"

    driver_port="$(free_port)"
    start_chromedriver "$driver_port" "$browsers" "$scratch/chromedriver.log"
    pids+=("$!")

    COOKIE="$cookie" OAUTH_SERVER="http://127.0.0.1:$oauth_port" MODEL_SERVER="http://127.0.0.1:$model_port" python3 -I scripts/web-e2e/scenarios.py "$driver_port" "$allowing_link" "$other_link" \
        "$other_port" "$allowing" "$held_session" "${SCREENSHOT_DIR:-}" "$@"
}

# What the daemons under directory $1 said, restarts included: a flake on
# CI is read from this log alone. Their output says when each one listened,
# restarted, and listened again, without the token.
print_daemon_logs() {
    local said
    while IFS= read -r said; do
        [[ -s "$said" ]] || continue
        echo "--- ${said#"$scratch/"} (last 40 lines)"
        tail -n 40 "$said" | grep -v '^daemon-ready ' | sed 's/#token=[^ ]*/#token=…/'
    done < <(find "$1" -maxdepth 2 \( -name daemon.err -o -name daemon.out \) | sort)
}

if ((${#groups[@]} == 1)); then
    status=0
    # shellcheck disable=SC2086  # the group's names
    (run_set "$scratch/set" ${groups[0]}) || status=$?
    ((status == 0)) || print_daemon_logs "$scratch/set"
    exit "$status"
fi
for index in "${!groups[@]}"; do
    # shellcheck disable=SC2086
    run_set "$scratch/set$index" ${groups[$index]} >"$scratch/set$index.log" 2>&1 &
    sets+=("$!")
done
failed=()
for index in "${!groups[@]}"; do
    status=0
    wait "${sets[$index]}" || status=$?
    echo "=== ${groups[$index]} (exit status $status)"
    cat "$scratch/set$index.log"
    ((status == 0)) && continue
    failed+=("${groups[$index]}")
    print_daemon_logs "$scratch/set$index"
done
sets=()
if ((${#failed[@]})); then
    printf 'failed: %s\n' "${failed[@]}" >&2
    exit 1
fi
echo "all ${#groups[@]} groups passed"
