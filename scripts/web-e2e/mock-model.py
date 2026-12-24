"""A scripted OpenAI-compatible model for the web client's browser scenarios.

It also transcribes: `POST /v1/audio/transcriptions` answers "and add a
test", with the recording's file extension in brackets, so a scenario sees
which format the browser recorded; `POST /v1/audio/fail-next` makes the
next transcription fail with 500.

It answers `POST /v1/chat/completions` with a streamed reply chosen by the
last message: a tool result gets a short final answer, a request without
tools (a compaction) a summary, a background call's report "ok", and
the approval reviewer "ok", no verdict, so it fails and the call is the
user's to decide (but see "reviewer scratch" below); otherwise the last
user text decides.

- containing "markdown": a streamed markdown answer with a code block;
- containing "tool": a `bash` call to `printf`;
- containing "slow": a long answer streamed slowly, to steer, queue, and
  cancel while it runs ("very slow": slower still);
- containing "delegate": a `delegate_subagent` call to the `helper` agent,
  whose task asks for a slow answer (below) when the text says "slowly";
  "delegate deeply" asks the helper to delegate in the background, and a
  task to "delegate in the background" delegates a `helper` of its own in
  the background, whose very slow answer outlasts the delegating turn;
- containing "sleepy": a `bash` call that sleeps, to move to the background;
- containing "queue box": three calls at once, so inputs wait for the run's
  next step: a `bash` call in the background that ends at once, a
  `helper` delegated in the background that answers at once, and a
  `helper` that answers at a crawl ("crawl": 60 words over 4 min,
  longer than a slow machine takes to look at it running);
- containing "delegate a crowd": seven `helper`s delegated in the
  background: three that answer at once, two at a crawl, one whose
  `sleepy` call waits for approval, and one that delegates another
  crawling `helper` in the background;
- containing "chatty": a `bash` call that prints a line, then sleeps, so it
  reports progress while it runs; with "narrate", a line of text first;
- containing "ticking": a `bash` call that prints a tick every 100 ms for
  about 10 s, so an open call's output changes while it is clicked;
- containing "many lines": a `bash` call that prints 100 lines;
- containing "wordy command": a `bash` call whose command is too long for
  one line of its header;
- containing "picture": a `read` call on `dot.png`, whose result is a media
  block. With "reviewer scratch", the approval reviewer offers a separate
  scratch write rule and asks the user about the read;
- containing "read crowd <n>": <n> rounds of sixty `read` calls each,
  then "crowd done", for a session of many events in a few runs;
- containing "stream only": a long markdown answer streamed fast, its lines
  named after the word that follows "label" (or "line"), to scroll while it
  streams ("lines <n>" sets its length, 600 by default); containing "stream long": a `bash` call that prints a tick every
  50 ms, then that long answer, to fold the call while the answer streams;
- containing "stream code": a long Rust code block streamed a line at a
  time ("lines <n>", 300 by default), then "Done with the code.";
  containing "stream paragraph": one long paragraph streamed a line at a
  time ("lines <n>", 300 by default), then "Done with the paragraph.";
- containing "long session <n>": a reply of <n> steps, each a sentence and
  a `read` call, then the "stream only" answer at 1,500 lines, for the
  page's frame time on a long transcript;
- containing "show a figure": a `asset_write` of `figure.html`; containing
  "show a report": one of `report.md`; containing "replace the figure"
  and an asset's handle: a `asset_write` of `report.md` over that asset;
  containing "save a project report": a `asset_write` of `report.md` kept
  for the project, titled "Shared report"; after any of these, the reply
  names the asset's handle, and shows a new one with `<attach asset/>`;
- containing "save a paper": a `asset_write` of `paper.pdf`;
- containing "show two images": `asset_write`s of `one.png` and
  `two.png`, then a reply that shows both, next to each other;
- containing "attach a file": a reply that attaches `report.md` and a
  file that is not there with `<attach src/>`;
- containing "remember": a `memory_write` of `user://e2e-build`; containing
  "revise": a `memory_edit` of it; containing "forget": a `memory_delete`
  of it;
- containing "bulky notes": a reply of some 100 KB, so a compaction after
  it has a context to shrink;
- containing "compact midway": a `read` call whose reply reports a
  prompt past the compaction trigger, so the engine compacts inside the run
  before its next request; that compaction's summary waits for a POST to
  `/v1/compaction/release` (28 s at most, below the agents' timeout);
- anything else: "ok".

Every reply reports 1,000 prompt tokens, 800 of them read from the cache
and 150 written to it.

A goal control message (a paused or cancelled goal) gets "ok" whatever its
objective says.

Run: python3 -I mock-model.py <port-file>; it writes the port it listens on.
"""

import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# Transcriptions to fail before answering again (`/v1/audio/fail-next`).
TRANSCRIPTION_FAILURES = [0]
# Set when the scenario has seen a compaction inside a run in progress.
COMPACTION_RELEASE = threading.Event()

# Every reply's usage: a prompt mostly read from the cache, as the usage
# panel's hit rate shows it (`prompt_tokens` counts the cached tokens too).
USAGE = {
    "prompt_tokens": 1000,
    "completion_tokens": 5,
    "total_tokens": 1005,
    "prompt_tokens_details": {"cached_tokens": 800, "cache_write_tokens": 150},
}


def chunk(delta, finish=None, usage=None):
    body = {"choices": [{"delta": delta, "finish_reason": finish}]}
    if usage:
        body["usage"] = usage
    return "data: " + json.dumps(body) + "\n\n"


def text_reply(parts, pause=0.0):
    for part in parts:
        yield chunk({"content": part})
        if pause:
            time.sleep(pause)
    yield chunk({}, "stop", USAGE)


def tool_reply(name="bash", arguments=None, say=None):
    if arguments is None:
        arguments = {"command": "printf 'hello from the tool\\n'"}
    if say:
        yield chunk({"content": say})
    call = {
        "index": 0,
        "id": "call-" + str(time.time_ns()),
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(arguments)},
    }
    yield chunk({"tool_calls": [call]})
    yield chunk({}, "tool_calls", USAGE)


def bulky_notes_reply():
    """Some 100 KB of notes at once: enough for the engine's token estimate,
    which it calibrates from the usage that "compact midway" inflates, to
    see a summary shrink the context."""
    note = "Note %d: the report lists one more figure, which the summary can drop.\n\n"
    parts = ["".join(note % (index * 30 + line) for line in range(30)) for index in range(40)]
    return text_reply(parts + ["That is all of the notes."])


def compact_midway_reply():
    """A `read` call whose usage reports a prompt past the compaction
    trigger of the test model (70% of its 65,536-token window)."""
    call = {
        "index": 0,
        "id": "call-" + str(time.time_ns()),
        "type": "function",
        "function": {"name": "read", "arguments": json.dumps({"path": "report.md"})},
    }
    yield chunk({"content": "Reading the report first."})
    yield chunk({"tool_calls": [call]})
    yield chunk({}, "tool_calls", dict(USAGE, prompt_tokens=50000, total_tokens=50005))


def calls_reply(calls):
    """Several tool calls in one reply, each `(name, arguments)`."""
    stamp = time.time_ns()
    yield chunk(
        {
            "tool_calls": [
                {
                    "index": index,
                    "id": "call-%d-%d" % (stamp, index),
                    "type": "function",
                    "function": {"name": name, "arguments": json.dumps(arguments)},
                }
                for index, (name, arguments) in enumerate(calls)
            ]
        }
    )
    yield chunk({}, "tool_calls", USAGE)


def long_reply(text, lines=600):
    """A long markdown answer streamed fast, a code block now and then;
    "lines <n>" in the prompt sets its length."""
    asked = re.search(r"lines (\d+)", text)
    lines = int(asked.group(1)) if asked else lines
    label = re.search(r"label (\w+)", text)
    label = label.group(1) if label else "line"
    parts = []
    for index in range(lines):
        if index % 50 == 25:
            parts.append("```rust\nfn step_%d() {}\n```\n\n" % index)
        else:
            parts.append("%s %d of the long answer.\n\n" % (label, index))
    return text_reply(parts, pause=0.02)


def lines_reply(text, kind):
    """A long code block or paragraph streamed a line at a time; "lines
    <n>" in the prompt sets its length."""
    asked = re.search(r"lines (\d+)", text)
    lines = int(asked.group(1)) if asked else 300
    if kind == "code":
        parts = ["Here is the code:\n\n```rust\n"]
        parts += ["fn step_%d() -> u32 { %d }\n" % (index, index) for index in range(lines)]
        parts.append("```\n\nDone with the code.\n")
    else:
        parts = ["Line %d of one long paragraph that goes on.\n" % index for index in range(lines)]
        parts.append("\nDone with the paragraph.\n")
    return text_reply(parts, pause=0.02)


def long_session_step(messages, text):
    """The next step of a "long session <n>" reply: a sentence and a `read`
    call while fewer than <n> calls ran since the user's message, then the
    long answer."""
    steps = int(re.search(r"long session (\d+)", text).group(1))
    done = 0
    for message in reversed(messages):
        if message.get("role") == "user":
            break
        done += message.get("role") == "tool"
    if done >= steps:
        # Long enough to time the page while it streams.
        return long_reply(text, lines=1500)
    call = {
        "index": 0,
        "id": "call-" + str(time.time_ns()),
        "type": "function",
        "function": {"name": "read", "arguments": json.dumps({"path": "step-%d.txt" % done})},
    }

    def parts():
        yield chunk({"content": "Step %d looks at **step-%d.txt**.\n\n" % (done, done)})
        yield chunk({"tool_calls": [call]})
        yield chunk({}, "tool_calls", USAGE)

    return parts()


def read_crowd_step(messages, text):
    """The next step of a "read crowd <n>" reply: sixty `read` calls
    while fewer than <n> rounds of them ran since the user's message."""
    rounds = int(re.search(r"read crowd (\d+)", text).group(1))
    done = 0
    for message in reversed(messages):
        if message.get("role") == "user":
            break
        done += message.get("role") == "tool"
    if done >= rounds * 60:
        return text_reply(["crowd done\n\n", "The files are read.\n\n" * 8])
    return calls_reply([("read", {"path": "crowd-%d.txt" % (done + index)}) for index in range(60)])


def history_turn_step(messages, text):
    """The next step of a "history turn <i>" reply: two `read` calls, each
    after a sentence, then a markdown answer with a heading, a list, a code
    block, and math, for a session of thousands of such runs."""
    turn = int(re.search(r"history turn (\d+)", text).group(1))
    done = 0
    for message in reversed(messages):
        if message.get("role") == "user":
            break
        done += message.get("role") == "tool"
    if done >= 2:
        return text_reply(
            [
                "## Turn %d\n\n" % turn,
                "Read both files. The **first** holds `config` and the second:\n\n",
                "- item one of turn %d\n- item two, with \\(x^%d + 1\\)\n\n" % (turn, turn % 9),
                "$$\n\\sum_{k=1}^{%d} k\n$$\n\n" % turn,
                "```rust\nfn turn_%d() -> u32 {\n    %d\n}\n```\n" % (turn, turn),
            ]
        )
    call = {
        "index": 0,
        "id": "call-" + str(time.time_ns()),
        "type": "function",
        "function": {"name": "read", "arguments": json.dumps({"path": "turn-%d-%d.txt" % (turn, done)})},
    }

    def parts():
        yield chunk({"content": "Turn %d reads file %d.\n\n" % (turn, done)})
        yield chunk({"tool_calls": [call]})
        yield chunk({}, "tool_calls", USAGE)

    return parts()


def last_text(messages):
    for message in reversed(messages):
        if message.get("role") == "user":
            content = message.get("content")
            if isinstance(content, list):
                return " ".join(part.get("text", "") for part in content if isinstance(part, dict))
            return content or ""
    return ""


def two_images_step(messages):
    """The next step of "show two images": the second image after the
    first, then a reply, which both show under."""
    done = 0
    for message in reversed(messages):
        if message.get("role") == "user":
            break
        done += message.get("role") == "tool"
    if done == 1:
        return tool_reply("asset_write", {"path": "two.png", "title": "Second image"})
    handles = re.findall(r"asset_[0-9a-f]{8}", json.dumps([m for m in messages if m.get("role") == "tool"][-2:]))
    tags = " ".join('<attach asset="%s"/>' % handle for handle in dict.fromkeys(handles))
    return text_reply(["Two plots:\n\n" + tags])


GOAL_OBJECTIVE = "Reach 90% mean success across five seeds without increasing latency"
GOAL_BLOCKER = "Reconnect labserver, then resume to test the updated policy."
GOAL_EVIDENCE = "Five runs averaged 93.2%; latency remained at 12 ms. See results.csv."
GOAL_REQUIREMENTS = [
    ("All five seeds evaluated", "completed"),
    ("Mean success at least 90%", "in_progress"),
    ("Inference latency no higher than baseline", "pending"),
]


def goal_review(request, messages, text):
    """One real goal with progress, a producer wait, a blocker, and evidence."""
    phase = None
    if GOAL_OBJECTIVE.lower() in text and "goal started." in text:
        phase = "start"
    elif "<background_result" in text and "e2e evaluation finished" in text:
        phase = "block"
    elif GOAL_OBJECTIVE.lower() in text and "continue the active goal" in text:
        phase = "finish"
    if phase is None:
        return None

    round_calls = 0
    for message in reversed(messages):
        if message.get("role") == "user":
            break
        round_calls += message.get("role") == "tool"

    def update(**arguments):
        if any(tool.get("function", {}).get("name") == "goal_update" for tool in request["tools"]):
            return tool_reply("goal_update", arguments)
        return tool_reply("tool_call", {"name": "goal_update", "arguments": arguments})

    if phase == "start":
        if round_calls == 0:
            return update(requirements=[
                {"description": desc, "status": status} for desc, status in GOAL_REQUIREMENTS
            ])
        if round_calls == 1:
            def evaluate():
                yield chunk({"content": "All five seeds ran. The mean was 88%, so I’m checking the failed trials before tuning the policy."})
                time.sleep(10)
                yield from tool_reply("bash", {
                    "command": "sleep 15; printf 'e2e evaluation finished\\n'", "background": True
                })
            return evaluate()
        return text_reply(["A new five-seed evaluation is running on labserver."])
    if phase == "block":
        if round_calls == 0:
            return update(status="blocked", reason=GOAL_BLOCKER)
        return text_reply(["The first run averaged 88%. " + GOAL_BLOCKER])
    if round_calls == 0:
        return update(requirements=[
            {"description": desc, "status": "completed"} for desc, _ in GOAL_REQUIREMENTS
        ])
    if round_calls == 1:
        def complete():
            yield chunk({"content": "All three checks now pass. I’m recording the evidence."})
            time.sleep(3)
            yield from update(status="completed", reason=GOAL_EVIDENCE)
        return complete()
    return text_reply([GOAL_EVIDENCE])


def reply(request):
    messages = request.get("messages", [])
    # A compaction whose focus asks for it is slow, for what waits behind it.
    if "compact slowly" in json.dumps(request).lower():
        time.sleep(8)
    text = last_text(messages).lower()
    # The summary of the compaction after "bulky notes" waits for the
    # scenario, so its row shows while the run's next message waits. It keeps
    # the session's tools, and reads only what it replaces: the notes, not
    # the run's "compact midway", which stays verbatim after it.
    if "checkpoint that another agent" in text and "bulky notes" in json.dumps(request).lower():
        COMPACTION_RELEASE.wait(28)
        COMPACTION_RELEASE.clear()
        return text_reply(["A short summary of the conversation."])
    if request.get("tools"):
        review = goal_review(request, messages, text)
        if review is not None:
            return review
    if messages and messages[-1].get("role") == "tool":
        whole = json.dumps(request).lower()
        if (
            "compact midway" in whole
            and "short summary of the conversation" in whole
            and sum(message.get("role") == "tool" for message in messages) < 2
        ):
            # The run goes on after its compaction with another call.
            return tool_reply("read", {"path": "report.md"})
        if "read crowd" in last_text(messages).lower():
            return read_crowd_step(messages, last_text(messages).lower())
        if "long session" in last_text(messages).lower():
            return long_session_step(messages, last_text(messages).lower())
        if "history turn" in last_text(messages).lower():
            return history_turn_step(messages, last_text(messages).lower())
        if "stream long" in last_text(messages).lower():
            return long_reply(last_text(messages).lower())
        if "show two images" in last_text(messages).lower():
            return two_images_step(messages)
        handle = re.search(r"asset_[0-9a-f]{8}", str(messages[-1].get("content")))
        if handle and "asset_write" in json.dumps(messages[-2:]):
            shown = ""
            if "new" in str(messages[-1].get("content")) and "project scope" not in str(messages[-1].get("content")):
                shown = '\n\n<attach asset="%s"/>' % handle.group(0)
            return text_reply(["Saved it as `%s` for you.%s" % (handle.group(0), shown)])
        return text_reply(["The tool ran."])
    if not request.get("tools"):
        # A compaction or other tool-less request: a summary.
        return text_reply(["A short summary of the conversation."])
    if "reviewer scratch" in text and any(
        tool.get("function", {}).get("name") == "permission_rule_create"
        for tool in request["tools"]
    ):
        return tool_reply(
            "permission_rule_create",
            {
                "action": "write",
                "resource": "scratch/*",
                "reason": "The user authorized scratch writes.",
                "decision": "ask",
                "verdict_reason": "Confirm this read separately.",
            },
        )
    if "<approval_request>" in text:
        # Any other review: no verdict, at once, so the reviewer fails and
        # the call is the user's to decide. The review carries the whole
        # session, so the session's own prompts below must not answer it (a
        # "stream only" earlier in it would stream past the reviewer's
        # timeout).
        return text_reply(["ok"])
    if any(marker in text for marker in (
        "<background_result", "<subagent_report",
        "the user paused the goal below", "the user cancelled the goal below",
    )):
        # A stopped background call's report, a paused goal, or a subagent's
        # report: nothing more to do.
        return text_reply(["ok"])
    # The model adapter may join adjacent user turns. Do not dispatch a
    # scripted goal reminder as an earlier user message in that same turn.
    if ("goal started." in text or "continue the active goal" in text) and "finish the scenario slowly" in text:
        return text_reply(["word%d " % index for index in range(60)], pause=0.25)
    if "compact midway" in text:
        return compact_midway_reply()
    if "bulky notes" in text:
        return bulky_notes_reply()
    if "markdown" in text:
        return text_reply(
            [
                "# A heading\n\n",
                "Some **bold** text and `inline code`.\n\n",
                "Euler: \\(e^{i\\pi} + 1 = 0\\), and\n$$\n\\frac{a}{b}\n$$\n\n",
                "```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n",
            ],
            pause=0.2,
        )
    if "queue box" in text:
        return calls_reply(
            [
                ("bash", {"command": "printf 'built\\n'", "background": True}),
                (
                    "delegate_subagent",
                    {
                        "description": "parity sweep",
                        "prompt": "child task: answer",
                        "agent": "helper",
                        "background": True,
                    },
                ),
                (
                    "delegate_subagent",
                    {"description": "slow sweep", "prompt": "child task: answer at a crawl", "agent": "helper"},
                ),
            ]
        )
    if "delegate a crowd" in text:
        # Seven helpers in the background: three that answer at once, two
        # at a crawl, one whose `bash` call waits for the user's approval,
        # and one that delegates a crawling helper of its own.
        crowd = [
            ("Parity sweep", "child task: answer"),
            ("Lean log format", "child task: answer"),
            ("Archive store", "child task: answer"),
            ("Idle-session sweep", "child task: answer at a crawl"),
            ("Pointer hover tests", "child task: answer at a crawl"),
            ("Collect fold results", "child task: sleepy"),
            ("Release notes", "child task: delegate the long sweep"),
        ]
        return calls_reply(
            [
                (
                    "delegate_subagent",
                    {"description": description, "prompt": prompt, "agent": "helper", "background": True},
                )
                for description, prompt in crowd
            ]
        )
    if "crawl" in text:
        return text_reply(["word%d " % index for index in range(60)], pause=4)
    if "delegate the long sweep" in text:
        return tool_reply(
            "delegate_subagent",
            {
                "description": "grandchild task",
                "prompt": "grandchild task: answer at a crawl",
                "agent": "helper",
                "background": True,
            },
        )
    if "delegate in the background" in text:
        return tool_reply(
            "delegate_subagent",
            {
                "description": "grandchild task",
                "prompt": "grandchild task: answer very slowly",
                "agent": "helper",
                "background": True,
            },
        )
    if "delegate deeply" in text:
        return tool_reply(
            "delegate_subagent",
            {
                "description": "child task",
                "prompt": "child task: delegate in the background",
                "agent": "helper",
            },
        )
    if "delegate" in text:
        prompt = "child task: answer slowly" if "slowly" in text else "child task: answer"
        return tool_reply(
            "delegate_subagent",
            {"description": "child task", "prompt": prompt, "agent": "helper"},
        )
    if "history turn" in text:
        return history_turn_step(messages, text)
    if "read crowd" in text:
        return read_crowd_step(messages, text)
    if "long session" in text:
        return long_session_step(messages, text)
    if "stream code" in text:
        return lines_reply(text, "code")
    if "stream paragraph" in text:
        return lines_reply(text, "paragraph")
    if "stream only" in text:
        return long_reply(text)
    if "stream long" in text:
        return tool_reply("bash", {"command": "for i in $(seq 1 40); do echo tick $i; sleep 0.05; done"})
    if "ticking" in text:
        return tool_reply("bash", {"command": "for i in $(seq 1 100); do echo tick $i; sleep 0.1; done"})
    if "chatty" in text:
        say = "Printing the first step, then waiting." if "narrate" in text else None
        return tool_reply("bash", {"command": "printf 'step one\\n'; sleep 6; printf 'done\\n'"}, say)
    if "many lines" in text:
        return tool_reply("bash", {"command": "seq 1 100"})
    if "wordy command" in text:
        words = " ".join("word%d" % n for n in range(1, 41))
        return tool_reply("bash", {"command": "printf '%%s\\n' %s" % words})
    if "sleepy" in text:
        # Long enough to outlast the approval and the clicks on a slow
        # runner; the scenario stops it.
        return tool_reply("bash", {"command": "sleep 60; printf 'woke up\\n'"})
    if "picture" in text:
        return tool_reply("read", {"path": "dot.png"})
    if "show a figure" in text:
        return tool_reply("asset_write", {"path": "figure.html", "title": "Live page"})
    if "replace the figure" in text:
        handle = re.search(r"asset_[0-9a-f]{8}", text)
        return tool_reply("asset_write", {"path": "report.md", "asset": handle.group(0) if handle else ""})
    if "save a paper" in text:
        return tool_reply("asset_write", {"path": "paper.pdf", "title": "Paper draft"})
    if "save a project report" in text:
        return tool_reply("asset_write", {"path": "report.md", "scope": "project", "title": "Shared report"})
    if "show two images" in text:
        return tool_reply("asset_write", {"path": "one.png", "title": "First image"})
    if "show a report" in text:
        return tool_reply("asset_write", {"path": "report.md"})
    if "attach a file" in text:
        return text_reply(['The report: <attach src="report.md" title="The report"/>\n\n<attach src="gone.png"/>'])
    if "remember" in text:
        return tool_reply(
            "memory_write",
            {
                "memory": "user://e2e-build",
                "description": "The browser scenario builds with trunk",
                "keywords": ["e2e-scenario"],
                "content": "The user said the browser scenario builds with trunk.\n",
            },
        )
    if "revise" in text:
        return tool_reply(
            "memory_edit",
            {"memory": "user://e2e-build", "old_string": "trunk and tailwind", "new_string": "trunk, tailwind, and wasm"},
        )
    if "forget" in text:
        return tool_reply("memory_delete", {"memory": "user://e2e-build"})
    if "tool" in text:
        return tool_reply()
    if "very slow" in text:
        return text_reply(["word%d " % index for index in range(60)], pause=0.6)
    # The session_depth subagent: slower than "slow", so that it still runs
    # when a slow runner gets round to clicking it.
    if "child task: answer slowly" in text:
        return text_reply(["word%d " % index for index in range(60)], pause=0.75)
    if "slow" in text:
        return text_reply(["word%d " % index for index in range(60)], pause=0.25)
    return text_reply(["ok"])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        if self.path.endswith("/audio/fail-next"):
            self.rfile.read(length)
            TRANSCRIPTION_FAILURES[0] += 1
            self.answer(200, b"{}")
            return
        if self.path.endswith("/compaction/release"):
            self.rfile.read(length)
            COMPACTION_RELEASE.set()
            self.answer(200, b"{}")
            return
        if self.path.endswith("/audio/transcriptions"):
            self.transcribe(self.rfile.read(length))
            return
        request = json.loads(self.rfile.read(length) or b"{}")
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("connection", "close")
        self.end_headers()
        try:
            for part in reply(request):
                self.wfile.write(part.encode())
                self.wfile.flush()
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass
        self.close_connection = True

    def answer(self, status, body):
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.send_header("connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def transcribe(self, body):
        if TRANSCRIPTION_FAILURES[0] > 0:
            TRANSCRIPTION_FAILURES[0] -= 1
            self.answer(500, json.dumps({"error": {"message": "the mock is overloaded"}}).encode())
            return
        found = re.search(rb'name="file"; filename="[^".]*\.([a-z0-9]+)"', body)
        extension = found.group(1).decode() if found else "unknown"
        text = "and add a test (%s)" % extension
        self.answer(200, json.dumps({"text": text}).encode())

    def log_message(self, *_):
        pass


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    with open(sys.argv[1], "w") as port_file:
        port_file.write(str(server.server_address[1]))
    server.serve_forever()


main()
