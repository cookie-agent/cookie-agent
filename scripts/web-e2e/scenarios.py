"""Browser scenarios for the web client, driven over WebDriver (chromedriver,
headless Chrome).

Run by scripts/test-web-page.sh:

    python3 -I scenarios.py <driver-port> <allowing-link> <other-link> \
        <other-port> <allowing-home> <held-session> <screenshot-dir|""> \
        [scenario ...]

runs the scenarios named (all, in order, when none is) in one browser, and

    python3 -I scenarios.py --plan [scenario ...]

prints the groups of scenarios to run for those named, one group per line,
each in its own process against its own daemons (see SCENARIOS).

The allowing daemon has a scripted model (mock-model.py) that takes images,
an agent whose `bash` asks for approval, a `helper` subagent, and a `greet`
skill. `held-session` is a session another process made before the daemon
started, which the daemon lists but has not loaded; it is set up for
onboarding. The other daemon is empty, with no provider, so it offers the
first-run sheet; its page is of another origin. In the environment, `COOKIE` is the
`cookie` binary, for the machine commands the badges need, and `CHROME`
and `CHROME_ARGS` (a JSON list) the browser and its switches.
"""

import atexit
import base64
import fcntl
import functools
import hashlib
import hmac
import http.server
import json
import os
import random
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib

PLAN = sys.argv[1:2] == ["--plan"]
if not PLAN:
    DRIVER = "http://127.0.0.1:%s" % sys.argv[1]
    LINK, OTHER_LINK, OTHER_PORT, HOME, HELD_SESSION, SCREENSHOTS = sys.argv[2:8]
else:
    DRIVER = LINK = OTHER_LINK = OTHER_PORT = HOME = HELD_SESSION = SCREENSHOTS = ""
# The other daemon's page, without a token.
OTHER_PAGE = OTHER_LINK.split("#")[0]
# A daemon URL nothing listens on (port 9, discard): the connection fails
# before its handshake.
UNREACHABLE = "ws://127.0.0.1:9/ws"
# Points the page at daemon URL `arguments[0]` with token `arguments[1]`, as
# a past connection there would have.
REMEMBER_DAEMON = (
    "localStorage.setItem('cookie.daemon_url', arguments[0]);"
    "localStorage.setItem('cookie.token:' + arguments[0], arguments[1])"
)
COOKIE = os.environ.get("COOKIE", "cookie")
# The sessions runtime_cards makes, by what they attach, for the badges.
MADE = {}
ELEMENT = "element-6066-11e4-a52e-4f735466cecf"
ENTER, ALT, ESCAPE, NULL = "", "", "", ""
ARROW_RIGHT = ""
ARROW_LEFT = "\ue012"
CONTROL = "\ue009"


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        DRIVER + path, data=data, method=method, headers={"Content-Type": "application/json"}
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.load(response)["value"]
    except urllib.error.HTTPError as error:
        raise RuntimeError("%s %s: %s" % (method, path, error.read().decode())) from None


# What in a browser's log is an uncaught error or a panic: a Rust panic is
# a WebAssembly trap Chrome logs as "Uncaught RuntimeError: unreachable",
# after the page's panic hook logged "panicked at" with its message; an
# unhandled rejection is "Uncaught (in promise)".
PAGE_ERROR = re.compile(r"Uncaught|panicked at|RuntimeError")
# The scenario running, which a browser's errors are reported under.
SCENARIO = ["connect"]


# What a desktop with a mouse reports, which headless Chrome does not:
# Tailwind's hover: styles apply only under (hover: hover).
DESKTOP_POINTER = (
    "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4"
)


class Browser:
    def __init__(self, user_agent=None, touch=False, switches=()):
        """A new headless Chrome; `touch` makes it a touch screen, whose
        pointer is coarse and cannot hover. `switches` are more of
        Chrome's command-line switches."""
        for _ in range(100):
            try:
                call("GET", "/status")
                break
            except OSError:
                time.sleep(0.1)
        args = json.loads(os.environ.get("CHROME_ARGS") or '["--headless=new"]')
        args += ["--window-size=1280,900", "--hide-scrollbars", DESKTOP_POINTER]
        if user_agent:
            args.append("--user-agent=" + user_agent)
        args += list(switches)
        options = {"args": args}
        if os.environ.get("CHROME"):
            options["binary"] = os.environ["CHROME"]
        capabilities = {
            "browserName": "chrome",
            "goog:chromeOptions": options,
            # The console and uncaught errors, for check().
            "goog:loggingPrefs": {"browser": "ALL"},
        }
        created = call("POST", "/session", {"capabilities": {"alwaysMatch": capabilities}})
        self.session = created["sessionId"]
        # Where Chrome's own DevTools endpoint listens, for what chromedriver
        # cannot do (push_fetch).
        self.debugger = created["capabilities"].get("goog:chromeOptions", {}).get("debuggerAddress")
        if touch:
            self.cdp("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
        # Chrome's own install prompt comes when it pleases and moves the
        # page; the install scenarios hand the page theirs (FAKE_PROMPT).
        self.cdp(
            "Page.addScriptToEvaluateOnNewDocument",
            {
                "source": "addEventListener('beforeinstallprompt',"
                " (e) => { if (e.isTrusted) e.stopImmediatePropagation(); }, true)"
            },
        )
        # The scenarios read every tool row, which the full transcript
        # shows; the reduced-transcript scenario chooses its own mode.
        self.cdp(
            "Page.addScriptToEvaluateOnNewDocument",
            {
                "source": "try { if (localStorage.getItem('cookie.transcript') === null)"
                " localStorage.setItem('cookie.transcript', 'full'); } catch (e) {}"
            },
        )

    def errors(self):
        """The uncaught errors and panics the browser logged since the last
        call, which takes them from its log."""
        entries = call("POST", self.path("/se/log"), {"type": "browser"})
        return [
            entry["message"]
            for entry in entries
            if entry.get("level") == "SEVERE" and PAGE_ERROR.search(entry["message"])
        ]

    def check(self):
        """Fails when a page of this browser had an uncaught error or a
        panic since the last check, naming the scenario that ran."""
        errors = self.errors()
        if errors:
            self.shot("errors-" + SCENARIO[0])
            raise AssertionError(self.failure(errors))

    @staticmethod
    def failure(errors):
        return "the page had %d uncaught error(s) or panic(s) during %s:\n%s" % (
            len(errors),
            SCENARIO[0],
            "\n".join(errors),
        )

    def cdp(self, command, params):
        """Runs a Chrome DevTools Protocol command in the page."""
        return call("POST", self.path("/goog/cdp/execute"), {"cmd": command, "params": params})

    def path(self, suffix):
        return "/session/%s%s" % (self.session, suffix)

    def go(self, url):
        call("POST", self.path("/url"), {"url": url})

    def script(self, source, *args):
        return call("POST", self.path("/execute/sync"), {"script": source, "args": list(args)})

    def script_async(self, source, *args):
        """Runs `source`, which calls its last argument when it is done."""
        return call("POST", self.path("/execute/async"), {"script": source, "args": list(args)})

    def find(self, selector):
        return call("POST", self.path("/element"), {"using": "css selector", "value": selector})[
            ELEMENT
        ]

    def on_element(self, selector, action, body):
        """Clicks or types into `selector`, for up to 2 s while the page is
        not ready for it: the page can re-render the element between
        finding it and acting on it (the selector then names its
        replacement), a sheet can still be sliding in, and Chrome scrolls a
        target only just into view, where a sticky header can cover it."""
        for attempt in range(10):
            try:
                return call("POST", self.path("/element/%s/%s" % (self.find(selector), action)), body)
            except RuntimeError as error:
                retried = ("stale element reference", "element not interactable", "element click intercepted")
                if attempt == 9 or not any(reason in str(error) for reason in retried):
                    raise
                if "element click intercepted" in str(error):
                    self.script(
                        "document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", selector
                    )
                time.sleep(0.2)

    def click(self, selector):
        self.script(TRANSCRIPT_CLICK, selector)
        self.on_element(selector, "click", {})

    def type(self, selector, text):
        self.on_element(selector, "value", {"text": text})

    def text(self, selector="body"):
        """What `selector` shows, less the messages on their way: a sent
        message's pending bubble repeats its text before the session
        records it, so a scenario waiting for a message in the transcript
        waits for its record."""
        return self.script(
            "const e = document.querySelector(arguments[0]); if (!e) return '';"
            "let text = e.innerText;"
            "for (const p of e.querySelectorAll('[data-outgoing]')) text = text.replace(p.innerText, '');"
            "return text",
            selector,
        )

    def outgoing(self):
        """The pending bubbles on the page: [state, text] each."""
        return self.script(
            "return [...document.querySelectorAll('[data-outgoing]')]"
            ".map(p => [p.getAttribute('data-outgoing-state'), p.innerText])"
        )

    def wait(self, what, check, timeout=30):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                if found := check():
                    return found
            except RuntimeError:
                pass
            time.sleep(0.2)
        self.shot("failed-" + what.replace(" ", "-"))
        print("timed out waiting for %s; the page shows:\n%s" % (what, self.text()), file=sys.stderr)
        # What the page text leaves out: a message still in the composer was
        # never sent, or came back from a send that failed.
        try:
            composer = self.script("const e = document.querySelector('#composer'); return e ? [e.value, e.disabled] : null")
        except RuntimeError:
            composer = None
        if composer is not None:
            print("the composer holds %r%s" % (composer[0], " (disabled)" if composer[1] else ""), file=sys.stderr)
        self.print_log()
        sys.exit(1)

    def print_log(self, last=40):
        """Prints the last `last` entries of the browser's console, every
        level: how a connection failed (a WebSocket's own error) shows
        only there."""
        try:
            entries = call("POST", self.path("/se/log"), {"type": "browser"})
        except (RuntimeError, OSError):
            return
        if entries:
            print("the browser's console (last %d entries):" % min(last, len(entries)), file=sys.stderr)
        for entry in entries[-last:]:
            message = re.sub(r"#token=[^ \"]*", "#token=…", entry.get("message", ""))
            print("  %s %s %s" % (entry.get("timestamp"), entry.get("level"), message), file=sys.stderr)

    def shot(self, name):
        if SCREENSHOTS:
            # A name quotes what it waited on, which can hold a path.
            name = re.sub(r"[^\w.,'@=+-]+", "-", name)
            with open(os.path.join(SCREENSHOTS, name + ".png"), "wb") as file:
                file.write(base64.b64decode(call("GET", self.path("/screenshot"))))

    def resize(self, width, height):
        self.cdp("Emulation.clearDeviceMetricsOverride", {})
        call("POST", self.path("/window/rect"), {"width": width, "height": height})

    def phone(self, width, height):
        """Shows the page in a `width`×`height` viewport, as on a phone, by
        Chrome's device emulation (resize ends it). It stays a desktop
        browser's page, as the layout does not ask what the device is."""
        self.cdp(
            "Emulation.setDeviceMetricsOverride",
            {"width": width, "height": height, "deviceScaleFactor": 0, "mobile": False},
        )
        size = self.script("return [innerWidth, innerHeight]")
        assert abs(size[0] - width) <= 3, "the page is %s px wide, not %s" % (size[0], width)

    def close(self):
        """Closes the browser, failing if it logged an uncaught error or a
        panic; when the scenario already fails, it only prints them."""
        failing = sys.exc_info()[1] is not None
        try:
            errors = self.errors()
        finally:
            call("DELETE", self.path(""))
        if errors and failing:
            print(self.failure(errors), file=sys.stderr)
        elif errors:
            raise AssertionError(self.failure(errors))


def send(browser, text, keys=ENTER):
    # A new session with only `global` gets `local` at the daemon's
    # workspace first, where the scripted agent works.
    if count(browser, "#new-session") == 1:
        show_cards(browser)
        if selected_cards(browser) == ["global/global"]:
            select_local(browser)
    browser.type("#composer", text)
    browser.type("#composer", keys)


def composer_text(browser):
    return browser.script("const e = document.querySelector('#composer'); return e ? e.value : ''")


# Records from now on whether any of the page's composers was disabled
# (window.__composerDisabled), any mounted later included, and which one
# the page has now (window.__composer). A disabled textarea loses the
# focus, so what is typed or the Enter pressed while it is disabled goes
# nowhere.
WATCH_COMPOSER = """
window.__composer = document.querySelector('#composer');
window.__composerDisabled = 0;
const note = (e) => { if (e.id === 'composer' && e.disabled) window.__composerDisabled += 1; };
if (window.__composerWatch) window.__composerWatch.disconnect();
window.__composerWatch = new MutationObserver((records) => {
    for (const record of records) {
        if (record.type === 'attributes') note(record.target);
        for (const node of record.addedNodes) {
            if (node.nodeType === Node.ELEMENT_NODE) [node, ...node.querySelectorAll('#composer')].forEach(note);
        }
    }
});
window.__composerWatch.observe(document.body, {subtree: true, childList: true, attributes: true, attributeFilter: ['disabled']});
"""


def composer_stayed_enabled(browser, what):
    """Ends WATCH_COMPOSER, failing when a composer was disabled since."""
    disabled = browser.script("window.__composerWatch.disconnect(); return window.__composerDisabled")
    assert disabled == 0, "the open session's composer was disabled %d time(s) %s" % (disabled, what)


def composer_kept_focus(browser, what, focused=True):
    """Fails unless the composer WATCH_COMPOSER found is still the page's
    and, when `focused`, has the focus: a page that mounted its views again
    lost both."""
    kept, has_focus = browser.script(
        "const c = document.querySelector('#composer');"
        "return [c === window.__composer, document.activeElement === window.__composer]"
    )
    assert kept, "the page mounted a new composer %s" % what
    assert has_focus or not focused, "the composer lost the focus %s" % what


def send_after_reconnect(browser, text, timeout=60):
    """Sends `text` once the page has reconnected and waits until the
    transcript shows it. A send whose connection ended under it (a restart
    can end the one just made) is never lost: its text comes back to the
    composer with why, and goes again once the page is connected."""
    send(browser, text)
    deadline = time.time() + timeout
    while time.time() < deadline:
        if text in browser.text("#transcript"):
            return
        held = browser.script("const e = document.querySelector('#composer'); return e ? [e.value, e.disabled] : null")
        connected = browser.text("#connected") != "" and count(browser, "#reconnecting") == 0
        if held and held[0].strip() == text and not held[1] and connected:
            status = browser.script("const e = document.querySelector('#status'); return e ? e.textContent : ''")
            print("the message came back to the composer (%s); sending it again" % status.strip())
            try:
                browser.type("#composer", ENTER)
            except RuntimeError:
                pass
        time.sleep(0.5)
    browser.wait("the message %r in the transcript" % text, lambda: text in browser.text("#transcript"), timeout=1)


def png(path, width, height, noisy=False):
    """Writes a `width`×`height` RGB PNG; a noisy one does not compress."""
    rows = bytearray()
    for _ in range(height):
        rows.append(0)
        if noisy:
            rows.extend(random.randbytes(width * 3))
        else:
            rows.extend(b"\x30\x90\xc0" * width)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(rows))) + chunk(b"IEND", b"")
    with open(path, "wb") as file:
        file.write(data)
    return path


def count(browser, selector):
    return browser.script("return document.querySelectorAll(arguments[0]).length", selector)


# The daemon's own workspace, where the scripted agent reads dot.png.
WORKSPACE = os.path.join(HOME, "workspace")


# How long a restarted daemon may take to get ready again. A debug daemon
# parses and compiles the bundled model catalog before it listens, over 3 s
# of CPU on a fast machine, and every group's daemons and browsers share a
# CI runner's four cores while the restart groups run: there a restart took
# a minute, at times over two.
DAEMON_RESTART_TIMEOUT = 300

# How long the page may take to reconnect once the restarted daemon is
# ready: it redials at most every 10 s, then reads what it shows again.
RECONNECT_TIMEOUT = 60


def ready_lines():
    """How often the group's daemon got ready: once at its start, and once
    more after each restart."""
    with open(os.path.join(HOME, "daemon.out")) as file:
        return sum(1 for line in file if line.startswith("daemon-ready "))


def started_lines():
    """How often the group's daemon finished starting: it takes connections
    at its `daemon-ready` line, before its slow startup work, and says
    `cookie daemon ready` once that is done."""
    with open(os.path.join(HOME, "daemon.out")) as file:
        return sum(1 for line in file if line.rstrip("\n") == "cookie daemon ready")


def restart_marks():
    """What `wait_reconnected` compares against, taken before a restart."""
    return (ready_lines(), started_lines())


def wait_reconnected(browser, marks, what="the reconnection"):
    """Waits for the group's daemon, restarted at `marks` (`restart_marks`),
    to listen and finish starting again, then for the page to reconnect to
    it: a slow daemon and a page that does not follow it fail apart."""
    ready_before, started_before = marks
    browser.wait("the restarted daemon to listen", lambda: ready_lines() > ready_before, timeout=DAEMON_RESTART_TIMEOUT)
    browser.wait("the restarted daemon to start", lambda: started_lines() > started_before, timeout=DAEMON_RESTART_TIMEOUT)
    browser.wait(
        what,
        lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0,
        timeout=RECONNECT_TIMEOUT,
    )


def card(key):
    return '#new-session [data-card="%s"]' % key


def field(key, index=0):
    return card(key) + ' [data-workspace-field="%s"]' % index


def show_cards(browser):
    """Opens the new session's "Runs on" panel, under its chips, and waits
    for its runtime cards."""
    browser.wait("the New session chips", lambda: count(browser, '[data-new-session-chip="where"]') == 1)
    if count(browser, '[data-new-session-chip="where"][aria-expanded="false"]') == 1:
        browser.click('[data-new-session-chip="where"]')
    # The cards are under Advanced, below the folder (UX review #26).
    browser.wait("Advanced", lambda: count(browser, "[data-draft-advanced]") == 1)
    if count(browser, '[data-draft-advanced][aria-expanded="false"]') == 1:
        browser.click("[data-draft-advanced]")
    # A folded machine group shows no cards: its header is enough.
    browser.wait(
        "the runtime cards",
        lambda: count(browser, "#new-session [data-group]") > 0 and count(browser, "#composer") == 1,
    )


def select_local(browser, workspace=None):
    """Selects `local` on the new session's cards, at `workspace` (the
    daemon's own workspace) when its field is empty: the first message
    creates the session there."""
    show_cards(browser)
    browser.wait("the runtime cards", lambda: count(browser, card("local/coding")) == 1)
    if browser.script("return document.querySelector(arguments[0]).dataset.selected", card("local/coding")) != "true":
        browser.click(card("local/coding") + " [data-card-toggle]")
    browser.wait("the workspace field", lambda: count(browser, field("local/coding")) == 1)
    if browser.script("return document.querySelector(arguments[0]).value", field("local/coding")) == "" or workspace:
        set_text(browser, field("local/coding"), workspace or WORKSPACE)


def new_session(browser):
    browser.click("aside [data-new-session]")
    browser.wait("the new session", lambda: "New session" in browser.text("#session-title"))
    select_local(browser)


def answers(browser):
    return len(re.findall(r"\bok\b", browser.text("#transcript")))


# The open session's row marked running in the sessions list, which follows
# the daemon's own session status.
RUNNING_ROW = "aside [data-session-row]:has([aria-current=true]) [data-session-activity=running]"


def idle(browser, what="the run's end", text=None, timeout=90):
    """Waits until the open session's run is over, `text` (when given)
    showing in its transcript: the session exists (its first message may
    still be creating it), the status line is not working, and the session's
    row in the list (the daemon's status) is not running. A reply on the page
    comes before its run ends, so a command that needs the session idle waits
    for this, not for the reply's text."""
    browser.wait(
        what,
        lambda: count(browser, "#new-session") == 0
        and (text is None or text in browser.text("#transcript"))
        and count(browser, "#working") == 0
        and count(browser, RUNNING_ROW) == 0,
        timeout=timeout,
    )


def clear_composer(browser):
    browser.script(
        "const c = document.querySelector('#composer'); c.value = '';"
        "c.dispatchEvent(new Event('input'))"
    )


# Whether the nested subagents follow the open session's row.
NESTED_UNDER_OPEN_ROW = """
const group = document.querySelector('aside [data-subagents]');
let e = group && group.previousElementSibling;
while (e && !e.matches('[data-session-row]')) e = e.previousElementSibling;
return !!e && e.querySelector('[aria-current=true]') !== null;
"""


def composer_height(browser):
    return browser.script("return document.querySelector('#composer').getBoundingClientRect().height")


def buttons(browser):
    """The composer's buttons, by id, and whether each is enabled."""
    return browser.script(
        "return [...document.querySelectorAll('[data-composer-actions] button')]"
        ".map((b) => [b.id, !b.disabled])"
    )


def composer(browser):
    """The message box: one line that grows to five and shrinks back, and
    its buttons by the session's state."""
    new_session(browser)
    # One line to start; five at most, then it scrolls; back to one.
    one = composer_height(browser)
    assert 40 <= one <= 48, "the empty box is %s px tall" % one
    set_text(browser, "#composer", "a\nb\nc")
    time.sleep(0.3)
    three = composer_height(browser)
    line = 24
    assert abs(three - (one + 2 * line)) <= 2, (one, three)
    set_text(browser, "#composer", "\n".join("line %d" % n for n in range(1, 10)))
    time.sleep(0.3)
    five = composer_height(browser)
    assert abs(five - (one + 4 * line)) <= 2, (one, five)
    scrolls = browser.script(
        "const c = document.querySelector('#composer');"
        "return [getComputedStyle(c).overflowY, c.scrollHeight > c.clientHeight]"
    )
    assert scrolls == ["auto", True], scrolls
    browser.shot("composer-five-lines")
    # The buttons sit under the text, never over it.
    below = browser.script(
        "const c = document.querySelector('#composer').getBoundingClientRect();"
        "const a = document.querySelector('[data-composer-actions]').getBoundingClientRect();"
        "return a.top >= c.bottom - 1"
    )
    assert below, "the buttons overlap the text"
    print("the box grows from one line to five, then scrolls")
    # The state table: idle and empty, idle with text.
    clear_composer(browser)
    time.sleep(0.3)
    assert buttons(browser) == [["send", False]], buttons(browser)
    browser.type("#composer", "go slow")
    assert buttons(browser) == [["send", True]], buttons(browser)
    browser.click("#send")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    assert abs(composer_height(browser) - one) <= 1, "the box kept its height after sending"
    # Running and empty: Stop; with text: Queue and Steer.
    browser.wait("stop", lambda: buttons(browser) == [["stop", True]])
    browser.shot("composer-running-empty")
    browser.type("#composer", "steer this way")
    assert buttons(browser) == [["queue-send", True], ["steer", True]], buttons(browser)
    browser.shot("composer-running-text")
    browser.click("#steer")
    browser.wait(
        "the steered message",
        lambda: "steer this way" in browser.text("#queue") or "steer this way" in browser.text("#transcript"),
    )
    browser.type("#composer", "queued by the button")
    browser.click("#queue-send")
    browser.wait("the queued message", lambda: "queued by the button" in browser.text("#queue"))
    print("Steer and Queue send while the run goes")
    browser.click("#stop")
    browser.wait(
        "the stopped run",
        lambda: count(browser, "#working") == 0
        and "queued by the button" in browser.script("return document.querySelector('#composer').value"),
        timeout=40,
    )
    idle(browser, "the stopped run's end")
    browser.wait("send again", lambda: buttons(browser) == [["send", True]])
    clear_composer(browser)
    print("the composer's buttons follow the run: Send, Stop, Queue and Steer")


# Dispatches a keydown of `arguments[1]` at `arguments[0]` as an input
# method (IME) would: `arguments[2]` is `isComposing`, `arguments[3]` the
# keyCode. A `compositionend` comes first when `arguments[4]` is set, as in
# Safari, where the Enter accepting a candidate follows it. Returns whether
# the page took the key (prevented its default).
IME_KEY = """
const e = document.querySelector(arguments[0]);
if (arguments[4]) e.dispatchEvent(new CompositionEvent('compositionend', {bubbles: true, data: ''}));
const key = new KeyboardEvent('keydown', {
    key: arguments[1], code: arguments[1], isComposing: arguments[2], keyCode: arguments[3],
    bubbles: true, cancelable: true,
});
e.dispatchEvent(key);
return key.defaultPrevented;
"""


def composer_keys(browser):
    """An input method's Enter accepts its candidate and its Escape
    dismisses the candidate list: neither sends the draft nor stops the
    run, whether the browser marks the key as composing (Chrome, Firefox)
    or sends it just after the composition ended (Safari). A plain Enter
    still sends. Escape with a menu open closes the menu, not the run."""
    new_session(browser)
    set_text(browser, "#composer", "ime-test \u65e5\u672c")
    for composing, code, ended in ((True, 229, False), (False, 229, False), (False, 13, True)):
        taken = browser.script(IME_KEY, "#composer", "Enter", composing, code, ended)
        assert not taken, "the page took an IME Enter (%s, %s, %s)" % (composing, code, ended)
    time.sleep(0.5)
    assert "ime-test" not in browser.text("#transcript"), "an IME Enter sent the draft"
    assert composer_text(browser) == "ime-test \u65e5\u672c", composer_text(browser)
    print("an input method's Enter leaves the draft in the composer")
    # Well after the composition, Enter sends.
    time.sleep(0.2)
    clear_composer(browser)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    browser.wait("stop", lambda: buttons(browser) == [["stop", True]])
    for composing, code in ((True, 229), (False, 229)):
        taken = browser.script(IME_KEY, "#composer", "Escape", composing, code, False)
        assert not taken, "the page took an IME Escape (%s, %s)" % (composing, code)
    time.sleep(0.5)
    assert count(browser, "#working") == 1, "an IME Escape stopped the run"
    assert buttons(browser) == [["stop", True]], buttons(browser)
    print("an input method's Escape leaves the run going")
    # With the session filter open over the composer, Escape closes the
    # filter and leaves the run going.
    filter_open = lambda: browser.script("return document.querySelector('#filter-sessions').getAttribute('aria-expanded')")
    browser.click("#filter-sessions")
    browser.wait("the filter", lambda: filter_open() == "true")
    browser.type("#composer", ESCAPE)
    browser.wait("the filter closed", lambda: filter_open() == "false")
    time.sleep(0.5)
    assert count(browser, "#working") == 1, "Escape over the filter stopped the run"
    print("Escape with the session filter open closes the filter, not the run")
    # One Escape only says how to stop the run; a second one soon after
    # stops it.
    time.sleep(2.2)
    browser.type("#composer", ESCAPE)
    browser.wait("the Escape hint", lambda: count(browser, "[data-escape-hint]") == 1)
    browser.shot("escape-hint")
    time.sleep(0.5)
    assert count(browser, "#working") == 1, "one Escape stopped the run"
    browser.type("#composer", ESCAPE)
    idle(browser, "the run the second Escape stopped")
    print("the second Escape stops the run")
    # A `/` in the empty composer lists the commands; Escape closes the
    # list and leaves the text; Enter runs the picked command.
    clear_composer(browser)
    browser.type("#composer", "/co")
    browser.wait("the command list", lambda: count(browser, "#slash-commands [data-slash]") > 0)
    picked = browser.script("return document.querySelector('#slash-commands [aria-selected=true] [data-slash]').dataset.slash")
    assert picked == "compact", picked
    review_shots(browser, "slash-commands")
    browser.type("#composer", ESCAPE)
    browser.wait("the closed list", lambda: count(browser, "#slash-commands") == 0)
    assert composer_text(browser) == "/co", composer_text(browser)
    browser.type("#composer", "m")
    browser.wait("the list again", lambda: count(browser, "#slash-commands [data-slash]") > 0)
    browser.type("#composer", ENTER)
    browser.wait("the compaction sheet", lambda: count(browser, "#sheet") == 1)
    assert composer_text(browser) == "", "the command left its word in the composer"
    close_sheet(browser)
    # `/model` opens the model chip's picker.
    browser.type("#composer", "/model")
    browser.wait("the model command", lambda: count(browser, "#slash-commands [data-slash=model]") == 1)
    browser.type("#composer", ENTER)
    browser.wait("the model picker", lambda: count(browser, "#sheet [data-model-list]") == 1)
    close_sheet(browser)
    print("a / word lists the commands and runs the picked one")


# How far the newest user bubble's right edge is from the right edge of the
# transcript's content column, and how wide it is against that column.
BUBBLE = """
const bubbles = document.querySelectorAll('#transcript .user-message');
if (!bubbles.length) return null;
const bubble = bubbles[bubbles.length - 1].getBoundingClientRect();
const column = bubbles[bubbles.length - 1].closest('.transcript-item').parentElement.getBoundingClientRect();
return [Math.round(column.right - bubble.right), bubble.width / column.width];
"""


def bubble_aligned(browser):
    """Whether the newest user bubble ends at the content column's right
    edge, no wider than about 80 % of it."""
    placed = browser.script(BUBBLE)
    return placed is None or (abs(placed[0]) <= 1 and placed[1] <= 0.81)


def expanded(browser, row):
    return browser.script(
        "const r = document.querySelector(arguments[0]); return r ? r.dataset.expanded : null", row
    )


def approval_before_its_call(browser):
    """A page opened while an approval waits may read the approval before the
    transcript that holds its call: the card says what is asked from the
    approval itself, then follows the call. The page's subscription is held
    back here so that the approval always comes first."""
    session = open_session_id(browser)
    held = browser.cdp(
        "Page.addScriptToEvaluateOnNewDocument",
        {
            "source": "const send = WebSocket.prototype.send;"
            "WebSocket.prototype.send = function (data) {"
            "  if (String(data).includes('event.subscribe\"')) setTimeout(() => send.call(this, data), 4000);"
            "  else send.call(this, data);"
            "};"
        },
    )
    title, body = "#approval-dock [data-approval-title]", "#approval-dock [data-approval-body]"
    without_cache(browser, LINK.split("#")[0])
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    row = 'aside [data-session="%s"]' % session
    browser.wait("the session row", lambda: count(browser, row) == 1)
    click_row(browser, row)
    browser.wait("the approval", lambda: count(browser, title) == 1)
    assert count(browser, "#transcript [data-tool]") == 0, "the call came before its approval"
    assert browser.text(title) == "bash", browser.text(title)
    assert "seq 1 100" in browser.text(body), browser.text(body)
    browser.shot("approval-before-its-call")
    browser.wait("the call", lambda: count(browser, "#transcript [data-tool]") == 1)
    browser.wait("the call's own title", lambda: browser.text(title) != "bash")
    assert "seq 1 100" in browser.text("#approval-dock"), browser.text("#approval-dock")
    browser.shot("approval-with-its-call")
    # The page is loaded again without the wrapper, which would hold back the
    # subscriptions of every scenario after this one.
    browser.cdp("Page.removeScriptToEvaluateOnNewDocument", {"identifier": held["identifier"]})
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the session row", lambda: count(browser, row) == 1)
    click_row(browser, row)
    browser.wait("the call again", lambda: count(browser, "#transcript [data-tool]") == 1)
    print("an approval listed before its call says what it asks, then follows the call")


def tool_rows(browser):
    """Tool calls start collapsed and open on a click, kept per session; a
    running call shows its progress collapsed; long output stops at the
    row budget. The approval says why the reviewer passed the call on: the
    mock model answers the reviewer with no verdict, so it failed."""
    new_session(browser)
    send(browser, "print many lines")
    browser.wait("the approval", lambda: count(browser, "#transcript [data-action=approvals]") == 1)
    review_shots(browser, "tool-waiting", "#transcript [data-action=approvals]")
    approval_before_its_call(browser)
    browser.click("#transcript [data-action=approvals]")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    reviewer = browser.text("#sheet [data-reviewer]")
    assert reviewer == "The reviewer failed, so the call is yours to decide.", reviewer
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    idle(browser, "the tool's answer", text="The tool ran.")
    assert bubble_aligned(browser), "the user's bubble is not at the right: %s" % browser.script(BUBBLE)
    row = "#transcript [data-tool]"
    # The reviewer's verdict stays on the row once the call is decided.
    assert count(browser, row + " [data-reviewed]") == 1, "the reviewer's mark left the row"
    review_shots(browser, "tool-reviewed", row)
    assert expanded(browser, row) == "false", "the row starts open"
    assert count(browser, row + " [data-tool-body]") == 0
    browser.click(row + " [data-action=toggle-tool]")
    browser.wait("the open row", lambda: expanded(browser, row) == "true")
    browser.wait("the budget", lambda: "36 more lines (click to expand)" in browser.text(row))
    assert "\n70\n" not in browser.text(row), "output past the budget shows"
    # Its one-line header, open, keeps its icons and title level in the
    # middle of the row, as when folded.
    centers = browser.script(
        "const b = document.querySelector(arguments[0] + ' [data-action=toggle-tool]');"
        "const mid = (e) => { const r = e.getBoundingClientRect(); return r.top + r.height / 2; };"
        "return [mid(b), mid(b.parentElement.querySelector('[data-header]')), mid(b.parentElement.querySelector('svg'))]",
        row,
    )
    assert max(centers) - min(centers) < 2, centers
    browser.shot("tool-budget")
    review_shots(browser, "tool-open", row)
    browser.click(row + " [data-more-lines]")
    browser.wait("every line", lambda: "100" in browser.text(row) and "click to collapse" in browser.text(row))
    print("a call starts collapsed; its output stops at the budget until clicked")
    # Kept for this session across a switch.
    title = browser.text("#session-title")
    click_row(browser, "aside nav[aria-label=Sessions] [data-session]:not([aria-current])")
    browser.wait("another session", lambda: browser.text("#session-title") != title)
    browser.script(
        "[...document.querySelectorAll('aside nav[aria-label=Sessions] [data-session]')]"
        ".find((b) => b.innerText.includes(arguments[0])).click()",
        title,
    )
    browser.wait("the session again", lambda: browser.text("#session-title") == title)
    browser.wait("the kept open row", lambda: expanded(browser, row) == "true")
    browser.click(row + " [data-action=toggle-tool]")
    browser.wait("the closed row", lambda: expanded(browser, row) == "false")
    print("a row's state is kept per session and it closes again")
    # A running call shows its progress while collapsed.
    send(browser, "be chatty")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "")
    browser.click("#approvals-badge")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    browser.wait(
        "the progress",
        lambda: browser.script(
            "const rows = document.querySelectorAll('#transcript [data-tool]');"
            "const r = rows[rows.length - 1]; const p = r.querySelector('[data-progress]');"
            "return r.dataset.expanded === 'false' && !!p && p.innerText.includes('bash')"
        ),
        timeout=20,
    )
    browser.shot("tool-progress")
    print("a running call shows its progress collapsed:", browser.script(
        "const p = document.querySelectorAll('#transcript [data-progress]'); return p[p.length - 1].innerText"))
    idle(browser, "the chatty run's end")
    # A long message of several lines: its bubble still ends at the right.
    long = "\n".join(["A long message about the greeting, " * 4] * 3)
    set_text(browser, "#composer", long)
    browser.type("#composer", ENTER)
    browser.wait("the long message", lambda: "about the greeting" in browser.text("#transcript"))
    assert bubble_aligned(browser), "a long bubble is not at the right: %s" % browser.script(BUBBLE)
    print("user bubbles end at the content column's right edge:", browser.script(BUBBLE))
    idle(browser, "its answer")


# Brings a transcript element into view before a WebDriver click, which
# otherwise reports it not interactable: ChromeDriver's own scrolling assumes
# positive scroll positions, and the transcript's count up from its end.
TRANSCRIPT_CLICK = """
const element = document.querySelector(arguments[0]);
const transcript = document.querySelector('#transcript');
if (element && transcript && transcript.contains(element)) {
    const at = element.getBoundingClientRect();
    const box = transcript.getBoundingClientRect();
    if (at.top < box.top || at.bottom > box.bottom) element.scrollIntoView({block: 'center'});
}
"""

# The transcript's scroll position: how far its end is below the box (its
# scrollTop counts from the end, up being negative), how far its start is
# above the box, its content height, and whether the jump-to-latest button
# shows.
SCROLL_STATE = """
const t = document.querySelector('#transcript');
return {gap: -t.scrollTop, top: t.scrollHeight - t.clientHeight + t.scrollTop,
    height: t.scrollHeight, jump: !!document.querySelector('[data-jump-latest]')};
"""

# Counts the page's writes to the transcript's scroll position from now on
# (window.__pins), as a pin makes them.
COUNT_PINS = """
const t = document.querySelector('#transcript');
const property = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
window.__pins = 0;
Object.defineProperty(t, 'scrollTop', {
    configurable: true,
    get() { return property.get.call(this); },
    set(value) { window.__pins += 1; property.set.call(this, value); },
});
"""

# Finds the toggle of tool row `arguments[0]` and starts timing it in the
# page: from the mouse button's release (the mouseup's own time) until a
# mutation shows the row toggled. Both ends are taken in the page, so the
# WebDriver round trips that release the button and read the result, which
# a busy CI runner stretches, are not counted.
TIMED_TOGGLE = """
const [call, done] = arguments;
const row = () => document.querySelector('#transcript [data-tool="' + call + '"]');
const before = row().dataset.expanded;
const box = row().querySelector('[data-action=toggle-tool]').getBoundingClientRect();
window.__toggle = {x: box.left + 24, y: box.top + box.height / 2, before, released: null, toggled: null};
const toggle = window.__toggle;
addEventListener('mouseup', (event) => { toggle.released = event.timeStamp; }, {capture: true, once: true});
const observer = new MutationObserver(() => {
    const now = performance.now();
    if (toggle.released !== null && row() && row().dataset.expanded !== before) {
        toggle.toggled = now;
        observer.disconnect();
    }
});
observer.observe(document.querySelector('#transcript'), {subtree: true, childList: true, attributes: true, attributeFilter: ['data-expanded']});
done({x: toggle.x, y: toggle.y});
"""

# The ms from the release until the row showed itself toggled, or null when
# it did not within a second.
TOGGLE_LATENCY = """
const done = arguments[arguments.length - 1];
const toggle = window.__toggle;
const check = () => {
    if (toggle.toggled !== null) {
        done(toggle.toggled - toggle.released);
    } else if (toggle.released === null || performance.now() - toggle.released > 1000) {
        done(null);
    } else {
        requestAnimationFrame(check);
    }
};
check();
"""


def mouse(browser, kind, x, y, **extra):
    browser.cdp(
        "Input.dispatchMouseEvent",
        dict({"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1}, **extra),
    )


def wheel(browser, delta):
    """A mouse wheel turned over the transcript's middle: up when `delta`
    is negative."""
    box = browser.script(
        "const b = document.querySelector('#transcript').getBoundingClientRect();"
        "return [b.left + b.width / 2, b.top + b.height / 2]"
    )
    browser.cdp(
        "Input.dispatchMouseEvent",
        {"type": "mouseWheel", "x": box[0], "y": box[1], "deltaX": 0, "deltaY": delta},
    )


def stays_put(browser, what, seconds=1.5):
    """Asserts the transcript keeps its scroll position for `seconds` while
    the reply grows below it, and offers the jump to the latest."""
    time.sleep(0.4)
    before = browser.script(SCROLL_STATE)
    time.sleep(seconds)
    after = browser.script(SCROLL_STATE)
    assert after["height"] > before["height"], "%s: the reply stopped growing: %s" % (what, after)
    assert abs(after["top"] - before["top"]) <= 1, "%s: the view moved: %s -> %s" % (what, before, after)
    assert after["jump"], "%s: no jump to the latest: %s" % (what, after)


def follows(browser, what, seconds=1.0):
    """Asserts the transcript follows its growing end for `seconds`."""
    before = browser.script(SCROLL_STATE)
    time.sleep(seconds)
    after = browser.script(SCROLL_STATE)
    assert after["height"] > before["height"], "%s: the reply stopped growing: %s" % (what, after)
    assert after["gap"] <= 2 and not after["jump"], "%s: not at the end: %s" % (what, after)


def streaming_scroll(browser):
    """While a reply streams, the transcript follows its end only when the
    content grows, any scroll up stops that at once until the user comes
    back to the end or jumps to the latest, and a row opened or closed in
    the streaming reply responds within a frame or two."""
    new_session(browser)
    # Long enough (about 30 s) to outlast every step below on a slow runner.
    send(browser, "stream only, label alpha, lines 1500")
    browser.wait("the long reply", lambda: "alpha 60 " in browser.text("#transcript"), timeout=30)
    follows(browser, "the stream")
    # A wheel up stops following at once, whatever streams in below.
    wheel(browser, -100)
    stays_put(browser, "a wheel up")
    # Back at the end, following resumes: wheeled down until it is there,
    # however far the stream got meanwhile.
    for _ in range(30):
        wheel(browser, 4000)
        time.sleep(0.2)
        if browser.script(SCROLL_STATE)["gap"] <= 2:
            break
    browser.wait("the end", lambda: browser.script(SCROLL_STATE)["gap"] <= 2)
    follows(browser, "back at the end")
    # A small scroll up, as the scrollbar or a flick's momentum makes it.
    browser.script("document.querySelector('#transcript').scrollTop -= 30")
    stays_put(browser, "30 px up")
    browser.click("[data-jump-latest]")
    follows(browser, "the jump to the latest")
    print("a scroll up during a stream stays put; the end or the jump follows again")
    # A message sent while scrolled up jumps to the end and follows again.
    wheel(browser, -400)
    stays_put(browser, "a wheel up before sending")
    send(browser, "noted, thanks")
    follows(browser, "the message sent")
    print("a message sent while scrolled up follows the end again")
    idle(browser, "the long reply's end", text="alpha 1499 ")
    # The turn's end draws the reply's text anew; the view stays at the end.
    end = browser.script(SCROLL_STATE)
    assert end["gap"] <= 2 and not end["jump"], "the reply's end left the end: %s" % end

    # A folded call at the end gets progress: nothing grows, nothing pins.
    send(browser, "stream long, label beta")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "")
    browser.click("#approvals-badge")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    last_tool = "const rows = document.querySelectorAll('#transcript [data-tool]'); const r = rows[rows.length - 1];"
    browser.wait(
        "the progress",
        lambda: browser.script(last_tool + "return r.dataset.expanded === 'false' && !!r.querySelector('[data-progress]')"),
        timeout=20,
    )
    time.sleep(0.3)
    browser.script(COUNT_PINS)
    time.sleep(1)
    pins = browser.script("return window.__pins")
    still_running = browser.script(last_tool + "return !!r.querySelector('[data-progress]')")
    assert still_running, "the call ended before its progress was watched"
    assert pins == 0, "progress in a folded call pinned the view %d times" % pins
    print("progress in a folded call at the end pins nothing")
    # A row of the streaming reply opens and closes promptly.
    browser.wait("the answer after the call", lambda: "beta 30 " in browser.text("#transcript"), timeout=30)
    call = browser.script(last_tool + "r.scrollIntoView({block: 'center'}); return r.dataset.tool")
    latencies = []
    for _ in range(4):
        spot = browser.script_async(TIMED_TOGGLE, call)
        top = browser.script("return document.querySelector('#transcript [data-tool=\"' + arguments[0] + '\"]').getBoundingClientRect().top", call)
        # Held for 150 ms, in which the stream redraws the page many times.
        mouse(browser, "mousePressed", spot["x"], spot["y"])
        time.sleep(0.15)
        mouse(browser, "mouseReleased", spot["x"], spot["y"])
        latency = browser.script_async(TOGGLE_LATENCY)
        assert latency is not None, "a click on the streaming reply's call did nothing"
        latencies.append(latency)
        moved = browser.script("return document.querySelector('#transcript [data-tool=\"' + arguments[0] + '\"]').getBoundingClientRect().top", call)
        assert abs(moved - top) <= 1, "the toggled row moved from %s to %s" % (top, moved)
        time.sleep(0.2)
    assert "beta 500 " not in browser.text("#transcript"), "the reply ended before the toggles"
    print("toggles during the stream applied in %s ms" % ", ".join("%.0f" % ms for ms in latencies))
    assert max(latencies) < 250, "a toggle took %.0f ms" % max(latencies)
    browser.click("[data-jump-latest]")
    follows(browser, "the jump after the toggles")
    idle(browser, "the reply's end", text="beta 599 ")

    # A phone: a finger dragging the page down stops following.
    session = browser.script(
        "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
    )
    phone = Browser(touch=True)
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: count(phone, '#sidebar [data-session="%s"]' % session) > 0)
        phone.script("document.querySelector(arguments[0]).click()", '#sidebar [data-session="%s"]' % session)
        phone.wait("the session", lambda: "beta 599 " in phone.text("#transcript"), timeout=30)
        send(browser, "stream only, label gamma")
        phone.wait("the long reply", lambda: "gamma 60 " in phone.text("#transcript"), timeout=30)
        follows(phone, "the phone's stream")
        origin = {ELEMENT: phone.find("#transcript")}
        perform(phone, [{
            "type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": [
                {"type": "pointerMove", "duration": 0, "origin": origin, "x": 0, "y": -100},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "duration": 300, "origin": "pointer", "x": 0, "y": 200},
                {"type": "pointerUp", "button": 0},
            ],
        }])
        stays_put(phone, "a finger dragging down")
        phone.click("[data-jump-latest]")
        follows(phone, "the phone's jump to the latest")
        print("phone: a finger dragging the page down stays put; the jump follows again")
    finally:
        phone.close()
    idle(browser, "the last reply's end", text="gamma 599 ")


# The newest tool row's header button, kept as `window.__header`, and its
# centre; whether the page still shows that very node and the mouse is on
# it; the newest row's output.
HEADER = """
const rows = document.querySelectorAll('#transcript [data-tool]');
const button = rows[rows.length - 1].querySelector('[data-action=toggle-tool]');
window.__header = button;
const box = button.getBoundingClientRect();
return [box.left + 24, box.top + box.height / 2];
"""
SAME_HEADER = "return document.contains(window.__header) && window.__header.matches(':hover')"
NEWEST_OUTPUT = """
const rows = document.querySelectorAll('#transcript [data-tool]');
const body = rows[rows.length - 1].querySelector('[data-tool-body]');
return body ? body.textContent : '';
"""


# Counts the page's calls to highlight.js, whether it has loaded yet or not.
COUNT_HIGHLIGHTS = """
window.__highlights = 0;
const wrap = (hljs) => {
  if (hljs.__counted) return;
  const highlight = hljs.highlightElement;
  hljs.highlightElement = function () { window.__highlights++; return highlight.apply(this, arguments); };
  hljs.__counted = true;
};
if (window.hljs) {
  wrap(window.hljs);
} else {
  let loaded;
  Object.defineProperty(window, 'hljs', {
    configurable: true,
    get() { return loaded; },
    set(value) { wrap(value); loaded = value; },
  });
}
"""

# Selects the first 20 characters of the line "Line 5 of ..." in the newest
# reply's text, and answers what it selected.
SELECT_STREAMING = """
const parts = document.querySelectorAll('#transcript .markdown');
const walker = document.createTreeWalker(parts[parts.length - 1], NodeFilter.SHOW_TEXT);
let node;
while ((node = walker.nextNode()) && !node.data.includes('Line 5 of')) {}
if (!node) return null;
const at = node.data.indexOf('Line 5 of');
const range = document.createRange();
range.setStart(node, at);
range.setEnd(node, at + 20);
getSelection().removeAllRanges();
getSelection().addRange(range);
return String(getSelection());
"""


def streaming_text(browser):
    """A long code block that streams is highlighted every so often, not at
    every change, and all of it once it settles; text selected in a
    paragraph that still streams stays selected as the paragraph grows."""
    new_session(browser)
    browser.script(COUNT_HIGHLIGHTS)
    send(browser, "stream code, lines 300")
    idle(browser, "the code's end", text="Done with the code.")
    # The last highlighting comes a moment after the last change.
    browser.wait(
        "the settled code highlighted",
        lambda: browser.script(
            "const code = document.querySelector('#transcript code.language-rust');"
            " return code !== null && code.hasAttribute('data-highlighted')"
            " && code.textContent.includes('step_299')"
            " && ![...code.childNodes].some(node => node.nodeType === Node.TEXT_NODE"
            " && node.data.includes('step_299'))"
        ),
        timeout=10,
    )
    calls = browser.script("return window.__highlights")
    # About 300 changes over 6 s or more: one highlighting each would be
    # hundreds.
    assert 0 < calls <= 40, "a streaming code block was highlighted %d times" % calls
    print("a streaming code block was highlighted %d times, and all of it at the end" % calls)

    send(browser, "stream paragraph, lines 300")
    browser.wait("the paragraph", lambda: "Line 30 of one long" in browser.text("#transcript"), timeout=30)
    selected = browser.script(SELECT_STREAMING)
    assert selected == "Line 5 of one long p", "selected %r" % selected
    time.sleep(1)
    assert "Done with the paragraph." not in browser.text("#transcript"), "the paragraph ended too soon"
    kept = browser.script("return String(getSelection())")
    assert kept == selected, "the selection in the streaming paragraph became %r" % kept
    print("text selected in a streaming paragraph stays selected")
    idle(browser, "the paragraph's end", text="Done with the paragraph.")


# Clicks the session row arguments[0] and answers how many transcript rows
# each of the next frames showed, for two seconds.
ROWS_PER_FRAME = """
const done = arguments[arguments.length - 1];
const counts = [];
const start = performance.now();
document.querySelector(arguments[0]).click();
const frame = () => {
  counts.push(document.querySelectorAll('#transcript .transcript-item').length);
  if (performance.now() - start < 2000) requestAnimationFrame(frame); else done(counts);
};
requestAnimationFrame(frame);
"""


def long_opening(browser):
    """Opening a session of many rows the page holds draws its last rows
    first and the older ones after, a few at a time, and stays at the
    end."""
    new_session(browser)
    rows = "#transcript .transcript-item"
    for index in range(22):
        before = count(browser, rows)
        send(browser, "reply %d" % index)
        # The message and its answer, each a row of its own.
        browser.wait("reply %d" % index, lambda: count(browser, rows) >= before + 2)
        idle(browser, "reply %d" % index)
    session = open_session_id(browser)
    total = count(browser, rows)
    assert total > 40, "the session has %d rows" % total
    # Away, to the new session's page, and back: the page has every row.
    browser.click("aside [data-new-session]")
    browser.wait("the new session's page", lambda: count(browser, "#transcript .transcript-item") == 0)
    row = 'aside [data-session="%s"]' % session
    counts = browser.script_async(ROWS_PER_FRAME, row)
    first = next(drawn for drawn in counts if drawn > 0)
    # The last rows, the pinned row with them.
    assert first <= 31, "the first frame drew %d of %d rows" % (first, total)
    # Every row, the pinned ones the page adds as it opens with them.
    browser.wait("every row", lambda: count(browser, "#transcript .transcript-item") >= total)
    total = count(browser, "#transcript .transcript-item")
    state = browser.script(SCROLL_STATE)
    assert state["gap"] <= 2 and not state["jump"], "the opened session left its end: %s" % state
    print("a long session opened with %d of its %d rows, then drew the rest at its end" % (first, total))


def open_row_streams(browser):
    """An open call whose output still changes keeps its header: the hover
    stays on it and a click that its output outlasts still folds it."""
    new_session(browser)
    send(browser, "ticking")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "")
    browser.click("#approvals-badge")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    row = "#transcript [data-tool]"
    browser.wait("the running call", lambda: count(browser, row + " [data-progress]") > 0, timeout=20)
    browser.click(row + " [data-action=toggle-tool]")
    browser.wait("the open row", lambda: expanded(browser, row) == "true")
    browser.wait("its output", lambda: "tick" in browser.script(NEWEST_OUTPUT))
    x, y = browser.script(HEADER)
    mouse(browser, "mouseMoved", x, y, button="none")
    before = browser.script(NEWEST_OUTPUT)
    time.sleep(0.5)
    assert browser.script(NEWEST_OUTPUT) != before, "the output stopped changing"
    assert browser.script(SAME_HEADER), "the open row's header was drawn anew under the mouse"
    # Held while the output changes, as a click often is.
    mouse(browser, "mousePressed", x, y)
    time.sleep(0.3)
    mouse(browser, "mouseReleased", x, y)
    browser.wait("the folded row", lambda: expanded(browser, row) == "false", timeout=1)
    assert count(browser, row + " [data-progress]") > 0, "the call ended before the click"
    print("an open call whose output changes keeps its hover and folds on a click")
    idle(browser, "the call's end", timeout=30)


FRAME_STATS = """
const done = arguments[arguments.length - 1];
const span = arguments[0];
const gaps = [];
let long = 0, blocking = 0;
const observer = new PerformanceObserver((list) => {
    for (const entry of list.getEntries()) {
        long += 1;
        blocking += entry.duration;
    }
});
observer.observe({type: 'longtask'});
let last = performance.now();
const end = last + span;
function tick(now) {
    gaps.push(now - last);
    last = now;
    if (now < end) {
        requestAnimationFrame(tick);
        return;
    }
    observer.disconnect();
    gaps.sort((a, b) => a - b);
    done({
        frames: gaps.length,
        mean: gaps.reduce((sum, gap) => sum + gap, 0) / gaps.length,
        p95: gaps[Math.floor(gaps.length * 0.95)],
        max: gaps[gaps.length - 1],
        long: long,
        blocking: blocking,
        nodes: document.getElementsByTagName('*').length,
    });
}
requestAnimationFrame(tick);
"""


# The most transcript rows the page mounts (transcript_window.rs).
MOUNTED_ROWS = 240


def holds_text(browser, text):
    """Whether the transcript's mounted rows hold `text`."""
    return browser.script(
        "return document.querySelector('#transcript').textContent.includes(arguments[0])", text
    )


# Finds text from the transcript's end as find in page does: selects the
# match (window.find, which does not scroll) and brings it into view.
FIND_IN_PAGE = """
const done = arguments[arguments.length - 1];
const t = document.querySelector('#transcript');
t.scrollTop = t.scrollHeight;
window.getSelection().removeAllRanges();
if (!window.find(arguments[0])) return done(null);
const selection = window.getSelection();
const range = selection.getRangeAt(0);
range.startContainer.parentElement.scrollIntoView({block: 'center'});
requestAnimationFrame(() => requestAnimationFrame(() => {
    const rect = range.getBoundingClientRect();
    const box = t.getBoundingClientRect();
    done({inside: t.contains(selection.anchorNode),
        shown: rect.height > 0 && rect.top >= box.top && rect.bottom <= box.bottom});
}));
"""


def long_session(browser):
    """A reply of hundreds of calls and paragraphs, then a long answer
    streaming at its end: the transcript follows the end and holds still
    when scrolled up, find in page reaches an early row, and the page
    reports its frame times and size."""
    new_session(browser)
    send(browser, "long session 400, label omega")
    browser.wait("the calls", lambda: count(browser, "#transcript [data-tool]") >= 400, timeout=400)
    browser.wait("the long answer", lambda: "omega 40 " in browser.text("#transcript"), timeout=60)
    follows(browser, "the long session's stream")
    # Rows far from the screen are not drawn: scrolled up, the view holds
    # still while the end grows, and the jump follows it again.
    wheel(browser, -3000)
    stays_put(browser, "a wheel up in the long session")
    browser.click("[data-jump-latest]")
    follows(browser, "the jump in the long session")
    # At full speed and on a CPU six times slower, as a phone's.
    for rate in (1, 6):
        browser.cdp("Emulation.setCPUThrottlingRate", {"rate": rate})
        try:
            stats = browser.script_async(FRAME_STATS, 3000)
        finally:
            browser.cdp("Emulation.setCPUThrottlingRate", {"rate": 1})
        print(
            "streaming after 400 calls, CPU 1/%d: %d frames, mean %.1f ms, p95 %.1f ms, max %.1f ms, "
            "%d long tasks (%.0f ms), %d elements"
            % (rate, stats["frames"], stats["mean"], stats["p95"], stats["max"], stats["long"], stats["blocking"], stats["nodes"])
        )
    idle(browser, "the long answer's end", text="omega 1499 ", timeout=180)
    print("the long session's page: %d elements" % browser.script("return document.getElementsByTagName('*').length"))
    # Only the rows near the view are mounted
    # (docs/site/specs/web-transcript-virtualization.md): find in page
    # reaches them, and an early row once scrolled to.
    mounted = count(browser, "#transcript .transcript-item")
    assert mounted <= MOUNTED_ROWS + 1, "%d rows mounted" % mounted
    for _ in range(200):
        browser.script("document.querySelector('#transcript').scrollTop = -1e9")
        time.sleep(0.1)
        if holds_text(browser, "Step 7 looks at"):
            break
    assert holds_text(browser, "Step 7 looks at"), "scrolling up did not mount the early rows"
    mounted = count(browser, "#transcript .transcript-item")
    assert mounted <= MOUNTED_ROWS + 1, "%d rows mounted at the top" % mounted
    found = browser.script_async(FIND_IN_PAGE, "Step 7 looks at")
    assert found and found["inside"] and found["shown"], "find in page missed an early row: %s" % found
    print("%d rows mounted; scrolled up, find in page finds and shows an early row" % mounted)
    # Left scrolled up, the session opens there again.
    shown = (
        "const t = document.querySelector('#transcript').getBoundingClientRect();"
        "return [...document.querySelectorAll('#transcript .transcript-item')]"
        ".filter((r) => { const b = r.getBoundingClientRect(); return b.bottom > t.top && b.top < t.bottom; })"
        ".map((r) => r.id)"
    )
    time.sleep(0.5)
    before = browser.script(shown)
    session = open_session_id(browser)
    browser.click("aside [data-new-session]")
    browser.wait("the new session's page", lambda: count(browser, "#transcript .transcript-item") == 0)
    click_row(browser, 'aside [data-session="%s"]' % session)
    browser.wait("the rows it was left at", lambda: set(before) & set(browser.script(shown)), timeout=10)
    print("a session left scrolled up opened where it was left")
    # Latest goes back to the end and mounts it again.
    browser.click("[data-jump-latest]")
    browser.wait("the end", lambda: holds_text(browser, "omega 1499 "))
    browser.wait("the view at the end", lambda: browser.script(SCROLL_STATE)["gap"] <= 2)


# Holds back the page's event.page requests by arguments[0] ms.
DELAY_PAGES = """
const ms = arguments[0];
window.__send = window.__send || WebSocket.prototype.send;
const send = window.__send;
WebSocket.prototype.send = function (data) {
    if (typeof data === 'string' && data.includes('event.page')) {
        setTimeout(() => send.call(this, data), ms);
    } else {
        send.call(this, data);
    }
};
"""


def history_gap(browser):
    """The long session's one run is larger than the first answer, which
    leaves a gap inside it: opened afresh, the session shows the run's end,
    and scrolling up fills the gap until the run's start shows."""
    holds = lambda text: browser.script(
        "return document.querySelector('#transcript').textContent.includes(arguments[0])", text
    )
    session = open_session_id(browser)
    # Afresh: without the copy the browser keeps, which would resume the
    # session whole from its cursor instead of a tail with a gap.
    base = LINK.split("#")[0]
    browser.go("about:blank")
    without_cache(browser, base)
    browser.go(base)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the session row", lambda: count(browser, 'aside [data-session="%s"]' % session) == 1)
    click_row(browser, 'aside [data-session="%s"]' % session)
    browser.wait("the run's end", lambda: holds("omega 1499 "), timeout=30)
    browser.wait("the gap", lambda: count(browser, "#transcript [data-history]") >= 1, timeout=30)
    assert not holds("Step 7 looks at"), "the gap's rows came with the first answer"
    # A real wheel: at the very top, where the view cannot scroll, it still
    # asks for more, and this run's pages fold under one row and draw nothing,
    # which reads on by itself only so far.
    for _ in range(240):
        wheel(browser, -1000000)
        time.sleep(0.25)
        if count(browser, "#transcript [data-history]") == 0:
            break
    assert count(browser, "#transcript [data-history]") == 0, "scrolling up left a gap"
    assert holds("Step 7 looks at"), "scrolling up did not reach the run's start"
    browser.check()
    print("scrolling up filled the gap inside the long session's run")


def near_view(browser):
    """Reopening a session draws all its rows, but its code is highlighted and
    its media read only as they near the view: a long session's first paint
    pays for what is on screen, and a row scrolled to fills in."""
    new_session(browser)
    send(browser, "show the picture")
    idle(browser, "the read", text="Read dot.png")
    send(browser, "show me markdown")
    browser.wait("the markdown", lambda: "A heading" in browser.text("#transcript"))
    idle(browser, "the markdown's end")
    send(browser, "stream only lines 600, label nu")
    browser.wait("the long answer", lambda: "nu 599 " in browser.script(
        "return document.querySelector('#transcript').textContent"), timeout=120)
    idle(browser, "the long answer's end")
    session = open_session_id(browser)
    # Afresh: the browser's copy may predate the long answer (it is written
    # a second after a change), and drawn first, before the answer resumes
    # it, its code is near the view and fills, as it should.
    without_cache(browser, LINK.split("#")[0])
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the session row", lambda: count(browser, 'aside [data-session="%s"]' % session) == 1)
    click_row(browser, 'aside [data-session="%s"]' % session)
    browser.wait("the session", lambda: "nu 599 " in browser.script(
        "return document.querySelector('#transcript').textContent"), timeout=120)
    # Give anything that would fill by itself the time to.
    time.sleep(2)
    code = "#transcript code.language-rust"
    assert count(browser, code) >= 1, "the code block is in the page"
    first_highlighted = lambda: browser.script(
        "return document.querySelector(arguments[0]).hasAttribute('data-highlighted')", code
    )
    total = count(browser, code)
    highlighted = count(browser, code + "[data-highlighted]")
    assert not first_highlighted(), "code far from the view waits"
    assert highlighted < total, "only what is near is highlighted: %d of %d" % (highlighted, total)
    waiting_media = count(browser, "#transcript [data-asset]:not([data-shown])")
    print("far from the view: %d of %d code blocks highlighted, %d media not read" % (highlighted, total, waiting_media))
    browser.script("document.querySelector('#transcript').scrollTop = -1e9")
    browser.wait("the code near the view", first_highlighted)
    if waiting_media:
        browser.wait("the media near the view",
                     lambda: count(browser, "#transcript [data-asset]:not([data-shown])") < waiting_media)
    browser.check()
    print("scrolled to, the code is highlighted and the media read")


# Watches the transcript from now on: the first row under the view's top that
# is neither pinned nor history, how far it moved on screen in the frames
# where the content grew, the pages that drew, and whether the page wrote the
# scroll position. window.watched reads it.
WATCH_ROW = """
const t = document.querySelector('#transcript');
const history = () => {
    const rows = t.querySelectorAll('[data-history]');
    return rows.length ? rows[rows.length - 1].dataset.history : null;
};
const property = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
const state = {strayed: 0, pages: 0, drew: 0, writes: 0, history: history(), height: t.scrollHeight, top: t.scrollTop, stop: false, row: null};
window.watched = state;
Object.defineProperty(t, 'scrollTop', {
    configurable: true,
    get() { return property.get.call(this); },
    set(value) { state.writes += 1; property.set.call(this, value); },
});
let row = null;
let last = 0;
const tick = () => {
    if (state.stop) { if (window.watched === state) delete t.scrollTop; return; }
    const box = t.getBoundingClientRect();
    if (t.scrollHeight > state.height) {
        state.drew += 1;
        if (row && row.isConnected) {
            state.strayed = Math.max(state.strayed, Math.abs(row.getBoundingClientRect().top - last));
        }
    }
    row = [...t.querySelectorAll('.transcript-item')].find((row) =>
        !row.querySelector('[data-history], [data-pinned-rows]')
        && row.getBoundingClientRect().bottom > box.top);
    last = row ? row.getBoundingClientRect().top : 0;
    state.row = row ? row.id : null;
    const now = history();
    if (now !== state.history) { state.pages += 1; state.history = now; }
    state.height = t.scrollHeight;
    state.top = t.scrollTop;
    state.above = t.scrollHeight - t.clientHeight + t.scrollTop;
    requestAnimationFrame(tick);
};
tick();
"""


def watched_scroll(browser, what, move, drew=1, wait=2.0, writes=0, strays=1):
    """Runs `move` under WATCH_ROW and returns what it saw, once `wait`
    seconds passed: the rows grew `drew` times at most and at least once (a
    page that draws nothing reads on), the rows in view moved no more than
    `strays` px as they did, the view is no longer at the very top, and only
    `move`'s own `writes` wrote the position."""
    browser.script(WATCH_ROW)
    move()
    # A loaded runner can take longer to draw the first page, which a page
    # that draws nothing reads on to; the window to count pages in starts
    # when it does.
    deadline = time.time() + 15
    while time.time() < deadline and not browser.script("return window.watched.drew"):
        time.sleep(0.1)
    time.sleep(wait)
    seen = browser.script("const w = window.watched; w.stop = true; return w")
    assert 1 <= seen["drew"] <= drew, "%s drew %d pages: %s" % (what, seen["drew"], seen)
    assert seen["strayed"] <= strays, "%s moved the rows in view: %s" % (what, seen)
    assert seen["above"] > 1000, "%s left the view at the very top: %s" % (what, seen)
    assert seen["writes"] == writes, "%s wrote the scroll position: %s" % (what, seen)
    return seen


def newest_first(browser):
    """A session of twelve long answers, opened afresh, shows its newest
    runs under a row of those not loaded, and reads nothing until asked.
    One scroll to the top draws one page (a scripted one, a wheel, a key, a
    finger's flick), with the view resting at its top included; the rows in
    view hold still through it, with no write to the scroll position. Scrolling
    on reaches the first answer."""
    new_session(browser)
    labels = ["w" * 400 + str(run) for run in range(12)]
    for run, label in enumerate(labels):
        send(browser, "stream only lines 300 label " + label)
        idle(browser, "long answer %d" % run, text="%s 299 " % label, timeout=120)
    holds = lambda text: browser.script(
        "return document.querySelector('#transcript').textContent.includes(arguments[0])", text
    )
    session = open_session_id(browser)
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the session row", lambda: count(browser, 'aside [data-session="%s"]' % session) == 1)
    click_row(browser, 'aside [data-session="%s"]' % session)
    browser.wait("the newest run", lambda: holds("%s 299 " % labels[-1]), timeout=30)
    browser.wait("the row of history not loaded", lambda: count(browser, "#transcript [data-history]") == 1, timeout=30)
    assert not holds("%s 299 " % labels[0]), "the first answer loaded with the newest"
    state = browser.script(SCROLL_STATE)
    assert state["gap"] <= 2 and not state["jump"], "the session did not open at its end: %s" % state
    # Nothing is read while nobody scrolls.
    browser.script(WATCH_ROW)
    time.sleep(1.5)
    seen = browser.script("const w = window.watched; w.stop = true; return w")
    assert seen["pages"] == 0, "the page read history by itself: %s" % seen
    print("the session opened at its newest runs and read nothing by itself")

    # A slow page: whoever waits at the very top sees the loading block, in
    # view from the start, as the row does not change height for it.
    row_box = (
        "const t = document.querySelector('#transcript');"
        "const r = t.querySelector('[data-history]').getBoundingClientRect();"
        "const b = t.getBoundingClientRect();"
        "return {height: r.height, inView: r.top >= b.top && r.bottom <= b.bottom};"
    )
    browser.script("document.querySelector('#transcript').scrollTop = -1e9")
    browser.wait("the first page", lambda: browser.script(SCROLL_STATE)["height"] > state["height"], timeout=30)
    browser.script(DELAY_PAGES, 1500)
    browser.script("document.querySelector('#transcript').scrollTop = -1e9")
    browser.wait("the loading block", lambda: count(browser, "#transcript [data-history-loading]") == 1, timeout=10)
    block = browser.script(row_box)
    assert block["inView"], "the loading block is out of view: %s" % block
    browser.shot("history-loading")
    browser.script("document.documentElement.classList.add('dark')")
    browser.shot("history-loading-dark")
    browser.script("document.documentElement.classList.remove('dark')")
    browser.wait("the slow page", lambda: count(browser, "#transcript [data-history-loading]") == 0, timeout=10)
    browser.script("WebSocket.prototype.send = window.__send")
    marker = "const rows = document.querySelectorAll('#transcript [data-history]'); return rows.length ? rows[rows.length - 1].dataset.history : null"
    before = browser.script(marker)
    browser.script("document.querySelector('#transcript').scrollTop = -1e9")
    # The read can start a frame after the scroll: its end is a new row of
    # history with no read under way.
    browser.wait("the next read's end", lambda: browser.script(marker) != before
                 and count(browser, "#transcript [data-history-loading]") == 0, timeout=30)
    rest = browser.script(row_box)
    assert abs(rest["height"] - block["height"]) <= 1, "the row changed height for the block: %s %s" % (block, rest)
    print("a slow page shows a loading block in view at the top, of the row's own height")

    # Resting at the very top when the page arrives: where the browser does
    # not anchor, and the old page read on to the session's start.
    seen = watched_scroll(browser, "a scroll to the very top",
                          lambda: browser.script("document.querySelector('#transcript').scrollTop = -1e9"),
                          writes=1)
    assert not holds("%s 299 " % labels[0]), "one scroll reached the session's start"
    print("one scroll to the very top drew one page; the rows in view held: %s" % seen)

    def wheel_to_top():
        wheel(browser, -1000000)
    seen = watched_scroll(browser, "a wheel to the top", wheel_to_top, wait=2.5)
    print("a wheel to the top drew one page; the rows in view held: %s" % seen)

    # Home, as the keyboard and the scrollbar's end go there at once.
    def home():
        browser.script("document.querySelector('#transcript').tabIndex = -1; document.querySelector('#transcript').focus()")
        perform(browser, [{"type": "key", "id": "keyboard", "actions": [
            {"type": "keyDown", "value": "\ue011"}, {"type": "keyUp", "value": "\ue011"},
        ]}])
    seen = watched_scroll(browser, "the Home key", home, drew=2, wait=2.5)
    print("the Home key drew one page; the rows in view held: %s" % seen)

    # Scrolling reaches the first answer, and find in page then does too.
    for _ in range(120):
        wheel(browser, -1000000)
        time.sleep(0.25)
        if count(browser, "#transcript [data-history]") == 0:
            break
    assert count(browser, "#transcript [data-history]") == 0, "scrolling up left history not loaded"
    assert holds("%s 299 " % labels[0]), "scrolling up did not reach the first answer"
    found = browser.script_async(FIND_IN_PAGE, "%s 7 " % labels[0])
    assert found and found["inside"] and found["shown"], "find in page missed the first answer: %s" % found
    print("scrolling up read the rest, and find in page reaches the first answer")

    # Back down, the view follows the end again.
    browser.click("[data-jump-latest]")
    browser.wait("the end", lambda: browser.script(SCROLL_STATE)["gap"] <= 2)
    assert not browser.script(SCROLL_STATE)["jump"], "the jump left the jump button"

    # A phone's finger, flicking toward the row of history: a page arrives
    # during the flick and nothing writes the position.
    phone = Browser(touch=True)
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: count(phone, '#sidebar [data-session="%s"]' % session) > 0)
        phone.script("document.querySelector(arguments[0]).click()", '#sidebar [data-session="%s"]' % session)
        phone.wait("the row of history", lambda: count(phone, "#transcript [data-history]") == 1, timeout=30)
        time.sleep(0.5)
        phone.script("const t = document.querySelector('#transcript'); t.scrollTop = -(t.scrollHeight - t.clientHeight - 3000)")
        time.sleep(0.5)
        phone.script(WATCH_ROW)
        origin = {ELEMENT: phone.find("#transcript")}
        for _ in range(10):
            perform(phone, [{
                "type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": [
                    {"type": "pointerMove", "duration": 0, "origin": origin, "x": 0, "y": -200},
                    {"type": "pointerDown", "button": 0},
                    {"type": "pointerMove", "duration": 60, "origin": "pointer", "x": 0, "y": 500},
                    {"type": "pointerUp", "button": 0},
                ],
            }])
            if phone.script("return window.watched.drew") >= 1:
                break
        time.sleep(2.5)
        seen = phone.script("const w = window.watched; w.stop = true; return w")
        assert 1 <= seen["drew"] <= 2, "the flicks drew %d pages: %s" % (seen["drew"], seen)
        assert seen["strayed"] <= 2000, "a page moved the rows in view: %s" % seen
        assert seen["above"] > 1000, "the flicks left the view at the very top: %s" % seen
        assert seen["writes"] == 0, "the flicks wrote the scroll position: %s" % seen
        print("phone: flicks drew a page and it held the view: %s" % seen)
    finally:
        phone.close()
    browser.check()


def watched_history(browser):
    """A session watched past what a page holds drops its oldest runs as a
    run ends, while the view follows the end: the page stays as it was
    there, and scrolling up reads the runs again. Scrolled up, it keeps
    everything."""
    row = "#transcript [data-history]"
    crowds = 0

    def crowd():
        nonlocal crowds
        crowds += 1
        send(browser, "read crowd 7 number %d." % crowds)
        browser.wait("the crowd's message", lambda: holds_text(browser, "number %d." % crowds))
        idle(browser, "crowd %d" % crowds, text="crowd done", timeout=120)

    new_session(browser)
    # Some 880 events a run: more than a trim leaves, short of one.
    for _ in range(5):
        crowd()
    assert count(browser, row) == 0, "the session dropped history early"
    while count(browser, row) == 0:
        assert crowds < 14, "the page still holds every run"
        crowd()
    state = browser.script(SCROLL_STATE)
    assert state["gap"] <= 2 and not state["jump"], "the view left the end: %s" % state
    assert holds_text(browser, "number %d." % crowds), "the newest run is gone"
    assert not holds_text(browser, "number 1."), "the first run is still there"
    browser.shot("watched-history")
    browser.script("document.documentElement.classList.add('dark')")
    browser.shot("watched-history-dark")
    browser.script("document.documentElement.classList.remove('dark')")
    print("after %d runs the page dropped the oldest and stayed at the end" % crowds)

    # A real wheel reads them back, to the first.
    for _ in range(120):
        wheel(browser, -1000000)
        time.sleep(0.25)
        if count(browser, row) == 0 and holds_text(browser, "number 1."):
            break
    assert count(browser, row) == 0, "scrolling up left history not loaded"
    assert holds_text(browser, "number 1."), "scrolling up did not reach the first run"
    browser.shot("watched-history-read-back")
    print("scrolling up read the runs again, to the first")
    browser.check()


def reopen_newest_first(browser):
    """Opens the open session afresh, as newest_first left it: its newest
    runs under a row of history not loaded. Returns that row's `before`."""
    session = open_session_id(browser)
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the session row", lambda: count(browser, 'aside [data-session="%s"]' % session) == 1)
    click_row(browser, 'aside [data-session="%s"]' % session)
    browser.wait("the row of history not loaded", lambda: count(browser, "#transcript [data-history]") == 1, timeout=30)
    return browser.script("return document.querySelector('#transcript [data-history]').dataset.history")


def history_reconnect(browser):
    """The row of history not loaded across a dropped connection: a read in
    flight when it drops fails and says so, a click while the page
    reconnects reads nothing, as nothing can be sent, and once the page has
    reconnected a click reads the page."""
    row = "#transcript [data-history]"
    first = reopen_newest_first(browser)
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    visibility = (
        "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
        "document.dispatchEvent(new Event('visibilitychange'))"
    )
    os.kill(daemon, signal.SIGSTOP)
    try:
        # The paused daemon does not answer: the read is in flight when the
        # page, shown again, finds the connection gone.
        browser.click(row)
        browser.wait("the read", lambda: count(browser, "#transcript [data-history-loading]") == 1, timeout=10)
        browser.script(visibility, "hidden")
        browser.script(visibility, "visible")
        browser.wait("the reconnect", lambda: "stopped answering" in browser.text("#reconnecting"), timeout=20)
        browser.wait("the read's failure", lambda: count(browser, "#transcript [data-history-failed]") == 1, timeout=10)
        print("a read in flight when the connection dropped failed and says so")
        browser.click(row)
        time.sleep(1)
        assert count(browser, "#transcript [data-history-loading]") == 0, \
            "a click while the page reconnects shows a read nothing sent"
        assert count(browser, "#transcript [data-history-failed]") == 1, "the click took the failure away"
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the reconnection", lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0, timeout=60)
    browser.click(row)
    browser.wait("the page after the reconnect", lambda: browser.script(
        "const r = document.querySelector(arguments[0]); return !r || r.dataset.history !== arguments[1]", row, first
    ), timeout=30)
    print("a click while reconnecting read nothing; after the reconnect a click read the page")


# Holds back the page's event.page requests by arguments[0] ms, and counts
# their answers in window.__pageAnswers.
DELAY_AND_COUNT_PAGES = """
const ms = arguments[0];
window.__send = window.__send || WebSocket.prototype.send;
const send = window.__send;
window.__pageAnswers = 0;
WebSocket.prototype.send = function (data) {
    if (typeof data === 'string' && data.includes('event.page')) {
        const id = JSON.parse(data).id;
        const answer = (event) => {
            if (typeof event.data === 'string' && JSON.parse(event.data).id === id) {
                window.__pageAnswers += 1;
                this.removeEventListener('message', answer);
            }
        };
        this.addEventListener('message', answer);
        setTimeout(() => send.call(this, data), ms);
    } else {
        send.call(this, data);
    }
};
"""


def history_page_elsewhere(browser):
    """A page of history that lands once its session is no longer shown
    leaves the shown transcript's scroll anchoring on."""
    row = "#transcript [data-history]"
    reopen_newest_first(browser)
    browser.script(DELAY_AND_COUNT_PAGES, 3000)
    try:
        browser.click(row)
        browser.wait("the read", lambda: count(browser, "#transcript [data-history-loading]") == 1, timeout=10)
        browser.click("aside [data-new-session]")
        browser.wait("the new session", lambda: "New session" in browser.text("#session-title"))
        browser.script(
            "window.__anchoring = [];"
            "new MutationObserver((records) => { for (const record of records) {"
            "  if (record.target.hasAttribute('data-page-arriving')) window.__anchoring.push(record.target.id); } })"
            ".observe(document.body, {subtree: true, attributes: true, attributeFilter: ['data-page-arriving']})"
        )
        assert browser.script("return window.__pageAnswers") == 0, "the page landed before the session was left"
        browser.wait("the page's answer", lambda: browser.script("return window.__pageAnswers") >= 1, timeout=15)
        time.sleep(1)
    finally:
        browser.script("WebSocket.prototype.send = window.__send")
    turned_off = browser.script("return window.__anchoring")
    assert turned_off == [], "a page for a session not shown turned anchoring off in %s" % turned_off
    print("a page that landed after its session was left left the shown transcript's anchoring on")


def session_list_older(browser):
    """The session list shows the last 7 days (the filter's default), and
    an unread session whatever its age, with no Show older: a longer date
    in the filter lists older sessions (docs/site/specs/session-storage-v3.md
    4.3, docs/site/specs/session-pins-and-filters.md). test-web-page.sh
    moved three sessions back (age-sessions.py): 45 and 80 days, read, and
    120 days, unread, each in its own month. An older session opens."""
    with open(os.path.join(HOME, "aged.json")) as file:
        aged = json.load(file)
    row = lambda label: 'aside [data-session-row="%s"]' % aged[label]
    listed = lambda label: count(browser, row(label)) == 1
    # Seen twice in CI: the unread session missing below. This tells an
    # earlier scenario that opened it, and so read it, from a list that
    # leaves it out.
    with open(os.path.join(HOME, ".cookie-agent", "unread.json")) as file:
        assert aged["days120"] in file.read(), "an earlier scenario read the unread session"
    # A session of the last 7 days, read, then the list read afresh: with
    # none, the list would roll back to the newest old one's days.
    new_session(browser)
    send(browser, "a recent one")
    idle(browser, text="a recent one")
    browser.script("location.reload()")
    time.sleep(0.5)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the recent and the unread sessions", lambda: count(browser, 'aside [data-session-row="%s"]' % HELD_SESSION) == 1 and listed("days120"))
    assert not listed("days45") and not listed("days80"), "a session older than the window is listed"
    assert count(browser, "#show-older-sessions") == 0, "the list offers Show older"
    assert count(browser, "[data-rolled-back]") == 0, "a list with recent sessions rolled back"
    browser.click("#filter-sessions")
    browser.click("[data-within=quarter]")
    browser.wait("ninety days", lambda: listed("days45") and listed("days80"))
    assert count(browser, row("days120")) == 1, "the unread session is listed twice"
    browser.type("#filter-done", ESCAPE)
    print("the list shows 7 days and the unread session; 90 days in the filter lists the older ones")
    click_row(browser, row("days80"))
    browser.wait("the old session's transcript", lambda: "from days80 ago" in browser.text("#transcript"))
    print("a session from an older month opens")
    browser.click("#filter-sessions")
    browser.click("#filter-reset")
    browser.type("#filter-done", ESCAPE)


def session_list_rollback(browser):
    """With no session of its own in the last 7 days, the default list
    rolls back to the 7 days up to the newest session's last activity and
    says so; another date in the filter undoes that, and Reset rolls back
    again. test-web-page.sh moved every session back: 40, 60, and 100 days,
    all read."""
    with open(os.path.join(HOME, "aged.json")) as file:
        aged = json.load(file)
    listed = lambda label: count(browser, 'aside [data-session-row="%s"]' % aged[label]) == 1
    browser.wait("the newest session's days", lambda: listed("days40"))
    assert not listed("days60") and not listed("held"), "the roll back reached past its 7 days"
    browser.click("#filter-sessions")
    browser.wait("the roll back said", lambda: count(browser, "#session-filter [data-rolled-back]") == 1)
    assert browser.script(
        "return document.querySelector('[data-within=week]').getAttribute('aria-checked')"
    ) == "true", "the filter left its default"
    browser.shot("session-list-rollback")
    browser.click("[data-within=quarter]")
    browser.wait("ninety days from now", lambda: listed("days40") and listed("days60"))
    assert not listed("held"), "a session 100 days old is in the last 90"
    assert count(browser, "#session-filter [data-rolled-back]") == 0
    browser.click("[data-within=month]")
    browser.wait("thirty days from now: none", lambda: not listed("days40"))
    assert count(browser, "aside [data-filter-offer]") == 1, "the empty list offers no filter"
    browser.click("#filter-reset")
    browser.wait("rolled back again", lambda: listed("days40") and not listed("days60"))
    print("an old store's list rolled back to the 7 days up to its newest session")




def pinned_rows(browser):
    """The system prompt and the tools the latest request offered, pinned
    folded at the top of the transcript as in the TUI, behind one context
    line; each opens to the prompt, whitespace kept, and the tool names as
    chips."""
    line = "#transcript [data-context-line]"
    prompt = "#transcript [data-pinned=system-prompt]"
    tools = "#transcript [data-pinned=model-tools]"
    browser.wait("the context line", lambda: count(browser, line) == 1)
    assert browser.script(
        "return document.querySelector('#transcript .transcript-item').querySelector('[data-context-line]') !== null"
    ), "the context line is not the transcript's first row"
    assert count(browser, prompt) == 0, "the context line starts folded"
    assert re.match(r"Context: prompt, \d+ tools?", browser.text(line)), browser.text(line)
    height = browser.script("return document.querySelector('#transcript [data-pinned-rows]').getBoundingClientRect().height")
    assert height <= 32, height
    review_shots(browser, "context-line", line)
    browser.click(line)
    browser.wait("the pinned rows", lambda: count(browser, prompt) == 1 and count(browser, tools) == 1)
    review_shots(browser, "context-line-open", line)
    title = browser.text(prompt)
    assert re.search(r"system prompt · primary \(last run\) \(\d+ lines\)", title), title
    # The scripted model cannot load deferred tools: they are the searchable ones.
    assert re.fullmatch(
        r"tools · \d+ (available|provided, \d+ searchable) \(last request\)", browser.text(tools).strip()
    ), browser.text(tools)
    assert count(browser, "[data-system-prompt], [data-model-tools]") == 0, "a pinned row starts open"
    browser.click(prompt + " button")
    browser.wait("the system prompt", lambda: count(browser, "[data-system-prompt]") == 1)
    body = browser.script("return document.querySelector('[data-system-prompt]').textContent")
    assert "Help." in body, body
    white_space = browser.script(
        "return getComputedStyle(document.querySelector('[data-system-prompt]')).whiteSpace"
    )
    assert white_space == "pre-wrap", white_space
    browser.click(tools + " button")
    browser.wait("the tools", lambda: count(browser, "[data-model-tools] li") > 0)
    names = browser.script("return [...document.querySelectorAll('[data-model-tools] li')].map((l) => l.textContent)")
    offered = sum(map(int, re.findall(r"(\d+) (?:available|provided|searchable)", browser.text(tools))))
    assert len(names) == offered and "bash" in names, names
    browser.shot("pinned-rows")
    print("the pinned system prompt and tools rows open:", offered, "tools")
    browser.click(prompt + " button")
    browser.click(tools + " button")
    browser.wait("the folded rows", lambda: count(browser, "[data-system-prompt], [data-model-tools]") == 0)
    browser.click(line)
    browser.wait("the folded context line", lambda: count(browser, prompt) == 0)


def media_viewer(browser):
    """A click on a picture in the transcript opens the media viewer, which
    zooms (its buttons, the wheel) and closes on Escape; a video in it
    plays, seeks, and steps a frame."""
    browser.click("#transcript .user-message [data-action=\"asset-deck\"]")
    browser.wait("the media viewer", lambda: count(browser, "#media-viewer img#media-viewer-file") == 1)
    browser.wait("the picture's size", lambda: browser.text("#media-viewer-size") == "64×48")
    percent = lambda: int(browser.text("#media-viewer-fit").rstrip("%"))
    assert percent() == 100, percent()
    browser.click("#media-viewer-zoom-in")
    browser.wait("the zoom button", lambda: percent() == 125)
    stage = "document.getElementById('media-viewer-stage')"
    browser.script(
        stage + ".dispatchEvent(new WheelEvent('wheel',"
        " {deltaY: -200, clientX: 100, clientY: 100, bubbles: true, cancelable: true}))"
    )
    browser.wait("the wheel's zoom", lambda: percent() > 125)
    transform = browser.script("return document.getElementById('media-viewer-file').style.transform")
    assert "scale(" in transform and "translate(" in transform, transform
    browser.shot("media-viewer")
    browser.click("#media-viewer-fit")
    browser.wait("the fit", lambda: percent() == 100)
    browser.type("#media-viewer", ESCAPE)
    browser.wait("the closed viewer", lambda: count(browser, "#media-viewer") == 0)
    print("a picture opens in the media viewer, zooms, and closes")

    # A two-second video, recorded from a canvas, opened as the page opens
    # a video in the transcript.
    browser.script_async(
        "const done = arguments[arguments.length - 1];"
        "const canvas = Object.assign(document.createElement('canvas'), {width: 160, height: 120});"
        "const context = canvas.getContext('2d');"
        "const recorder = new MediaRecorder(canvas.captureStream(30), {mimeType: 'video/webm'});"
        "const chunks = []; recorder.ondataavailable = (e) => chunks.push(e.data);"
        "recorder.onstop = () => {"
        " const button = Object.assign(document.createElement('button'), {type: 'button', id: 'test-video'});"
        " button.dataset.action = 'open-media';"
        " button.dataset.src = URL.createObjectURL(new Blob(chunks, {type: 'video/webm'}));"
        " button.dataset.mediaType = 'video/webm'; button.dataset.alt = 'clip.webm';"
        " button.textContent = 'clip'; document.getElementById('transcript').prepend(button); done();"
        "};"
        "let frame = 0; const draw = () => { context.fillStyle = `hsl(${frame++ * 6}, 80%, 50%)`;"
        " context.fillRect(0, 0, 160, 120); };"
        "const timer = setInterval(draw, 33); recorder.start();"
        "setTimeout(() => { clearInterval(timer); recorder.stop(); }, 2000);"
    )
    browser.click("#test-video")
    browser.wait("the video viewer", lambda: count(browser, "#media-viewer video#media-viewer-file") == 1)
    browser.wait("the video's controls", lambda: count(browser, "#media-viewer-controls") == 1)
    browser.wait("the video's size", lambda: browser.text("#media-viewer-size") == "160×120")
    video = "document.getElementById('media-viewer-file')"
    browser.wait("the video playing", lambda: browser.script("return !%s.paused" % video))
    browser.click("#media-viewer-play")
    browser.wait("the paused video", lambda: browser.script("return %s.paused" % video))
    # A recorded WebM may not know its length; the seek bar works once it
    # does, and the frame buttons work regardless.
    browser.script(
        "%s.currentTime = 0.5; %s.dispatchEvent(new Event('timeupdate'))" % (video, video)
    )
    browser.wait("the position", lambda: browser.text("#media-viewer-time") == "0:00.50")
    browser.click("#media-viewer-forward")
    browser.wait(
        "a frame forward",
        lambda: abs(browser.script("return %s.currentTime" % video) - (0.5 + 1 / 30)) < 0.01,
    )
    browser.shot("media-viewer-video")
    browser.click("#media-viewer-close")
    browser.wait("the closed video viewer", lambda: count(browser, "#media-viewer") == 0)
    browser.script("document.getElementById('test-video').remove()")
    print("a video in the media viewer plays, pauses, and steps a frame")


def asset_figures(browser):
    """Assets and files a reply shows with `<attach …/>` tags: the calls
    fold as any do, and each tag is a card where it is, tags next to each
    other one row. An HTML page's card is a live thumbnail that opens in the
    side panel, where the page runs sandboxed, its scripts running but
    reaching neither the page's storage nor the page itself; a Markdown
    document's card shows its first lines; images are cards of one gallery
    the media viewer steps through from the one clicked. The reply's handles are chips that open their
    asset; a replaced asset's card says so, and a link opens the asset. A
    file attached from a machine shows the same, saves as an asset, and one
    that fails says why and is told to the model."""
    choose_transcript(browser, "reduced")
    new_session(browser)
    send(browser, "show a figure")
    idle(browser, "the figure's call")
    card = "#transcript [data-attach-row] [data-asset-view='page']"
    browser.wait("the page's card", lambda: count(browser, card + "[data-shown='yes']") == 1, timeout=60)
    # The call folded into the work row; the card is in the reply's text.
    works, tools = count(browser, "#transcript [data-work]"), count(browser, "#transcript [data-tool]")
    assert works >= 1 and tools == 0, (works, tools)
    inside = browser.script(
        "const row = document.querySelector('#transcript [data-attach-row]');"
        "return !!row.closest('.markdown') && row.closest('.markdown').innerText.includes('Saved it as')"
    )
    assert inside, "the card is where its tag is"
    assert count(browser, card + " iframe[data-asset-frame][data-fixed]") == 1
    handle = browser.script("return document.querySelector(arguments[0]).dataset.assetHandle", card)
    # The reply named it: a chip, which copies as the handle.
    chip = "#transcript [data-action='asset-chip'][data-asset-handle='%s']" % handle
    assert count(browser, chip) == 1
    assert handle in browser.script("return document.querySelector(arguments[0]).textContent", chip)
    browser.shot("asset-shelf")
    # Its handle copies from the card.
    browser.script(
        "document.querySelector(arguments[0]).click()", card + " [data-action='asset-copy']"
    )
    browser.wait("the copied handle", lambda: handle in browser.text("#status"))
    # Opened, it runs in the side panel.
    browser.click(card + " [data-action='asset-panel']")
    frame = "#asset-panel iframe[data-asset-frame]"
    browser.wait("the page in the panel", lambda: count(browser, frame) == 1, timeout=30)
    height = lambda: browser.script("return document.querySelector(arguments[0]).offsetHeight", frame)
    browser.wait("the page filling the panel", lambda: height() > 300)
    assert handle in browser.text("#asset-panel-handle")
    element = browser.find(frame)
    call("POST", browser.path("/frame"), {"id": {ELEMENT: element}})
    inner = call("POST", browser.path("/element"), {"using": "css selector", "value": "iframe"})[ELEMENT]
    call("POST", browser.path("/frame"), {"id": {ELEMENT: inner}})
    try:
        browser.wait("the page's script", lambda: browser.text("#state").startswith("ran"))
        state = browser.text("#state")
        # A `#name` link stays on the page, which a srcdoc frame would leave.
        browser.click("#jump")
        browser.wait("the link's target", lambda: browser.script("return location.hash") == "#mark")
        assert browser.script("return location.href") == "about:srcdoc#mark"
        assert browser.text("#state") == state
    finally:
        call("POST", browser.path("/frame"), {"id": None})
    assert "storage-blocked" in state, state
    assert "page-blocked" in state, state
    browser.shot("asset-panel")
    # The divider resizes it, with the pointer over the page's frame, and the
    # browser remembers the width.
    panel_left = lambda: browser.script("return document.querySelector('#asset-panel').getBoundingClientRect().left")
    default_left = panel_left()
    mouse = {"type": "pointer", "id": "divider", "parameters": {"pointerType": "mouse"}}
    divider = browser.find("#asset-panel-divider")
    call("POST", browser.path("/actions"), {"actions": [dict(mouse, actions=[
        {"type": "pointerMove", "duration": 0, "origin": {ELEMENT: divider}, "x": 0, "y": 0},
        {"type": "pointerDown", "button": 0},
        {"type": "pointerMove", "duration": 100, "origin": "pointer", "x": 80, "y": 0},
        {"type": "pointerUp", "button": 0},
    ])]})
    call("DELETE", browser.path("/actions"))
    assert abs(panel_left() - default_left - 80) < 2, (default_left, panel_left())
    assert browser.script("return localStorage.getItem('cookie.asset_panel_share')")
    browser.script("document.querySelector('#asset-panel-divider').dispatchEvent(new MouseEvent('dblclick', {bubbles: true}))")
    browser.wait("the default width", lambda: abs(panel_left() - default_left) < 2)
    assert browser.script("return localStorage.getItem('cookie.asset_panel_share')") is None
    # Its source, full screen, and closed with Escape.
    browser.click("#asset-panel-source")
    browser.wait("the page's source", lambda: "cookie-asset-height" in browser.text("#asset-panel [data-asset-source]"))
    browser.click("#asset-panel-full")
    browser.wait("the panel full screen", lambda: browser.script("return document.querySelector('#asset-panel').dataset.full") == "true")
    browser.type("#asset-panel", ESCAPE)
    browser.wait("the panel beside the chat", lambda: browser.script("return document.querySelector('#asset-panel').dataset.full") == "false")
    browser.type("#asset-panel", ESCAPE)
    browser.wait("the closed panel", lambda: count(browser, "#asset-panel") == 0)
    # The chip opens it too.
    browser.click(chip)
    browser.wait("the panel from the chip", lambda: count(browser, frame) == 1, timeout=30)
    browser.click("#asset-panel-close")
    browser.wait("the closed panel", lambda: count(browser, "#asset-panel") == 0)
    print("a page's card runs it sandboxed in the side panel, and the reply's chip opens it")

    # A Markdown asset's card shows its first lines and reads in the panel.
    send(browser, "show a report")
    idle(browser, "the report's call")
    document = "#transcript [data-attach-row] [data-asset-view='doc']"
    browser.wait(
        "the report's card",
        lambda: "All good." in browser.text(document + " [data-asset-body]"),
        timeout=60,
    )
    browser.click(document + " [data-action='asset-panel']")
    browser.wait(
        "the report in the panel",
        lambda: count(browser, "#asset-panel [data-asset-document] h1") == 1,
        timeout=30,
    )
    browser.click("#asset-panel-close")
    print("a Markdown asset's card shows its first lines and opens as a document")

    # Two images are two cards of one gallery: the viewer opens at the one
    # clicked and steps to the other.
    send(browser, "show two images")
    idle(browser, "the images' calls")
    deck = "#transcript [data-attach-row] [data-gallery='2']"
    browser.wait(
        "the gallery",
        lambda: count(browser, deck + " [data-asset][data-shown='yes']") == 2,
        timeout=60,
    )
    browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", deck)
    browser.shot("asset-deck")
    if SCREENSHOTS:
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
        browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", deck)
        browser.shot("asset-shelf-dark")
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
    browser.click(deck + " [data-index='1'] [data-action='asset-deck']")
    browser.wait("the viewer at the second", lambda: browser.text("#media-viewer-position") == "2 / 2")
    assert browser.text("#media-viewer-title") == "Second image"
    browser.type("#media-viewer", ARROW_LEFT)
    browser.wait("the first image", lambda: browser.text("#media-viewer-position") == "1 / 2")
    assert browser.text("#media-viewer-title") == "First image"
    # A finger swiping left across the fitted file brings the next one; it
    # does not move the file around.
    perform(browser, [{
        "type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": [
            {"type": "pointerMove", "duration": 0, "origin": {ELEMENT: browser.find("#media-viewer-stage")}, "x": 120, "y": 0},
            {"type": "pointerDown", "button": 0},
            {"type": "pointerMove", "duration": 120, "origin": "pointer", "x": -260, "y": 6},
            {"type": "pointerUp", "button": 0},
        ],
    }])
    browser.wait("the swiped-to image", lambda: browser.text("#media-viewer-position") == "2 / 2")
    browser.click("#media-viewer-close")
    browser.wait("the closed viewer", lambda: count(browser, "#media-viewer") == 0)
    print("images are cards of one gallery the viewer steps through from the one clicked, and by a swipe")

    # Written over, the page's card shows the new content and says it was
    # updated.
    send(browser, "replace the figure %s" % handle)
    idle(browser, "the replacing call")
    browser.wait(
        "the card updated in place",
        lambda: count(browser, card + " [data-asset-updated]") >= 1,
        timeout=60,
    )
    print("a replaced asset's card says so")

    # The TUI's link to it opens its session and its card's asset.
    session = browser.script("return document.querySelector('aside [data-session][aria-current=true]').dataset.session")
    # As a new tab opens it: a load of its own, not a change of fragment.
    browser.go("about:blank")
    browser.go(LINK.split("#")[0] + "#session=%s&asset=%s" % (session, handle))
    # It is a Markdown document since it was replaced.
    browser.wait("the linked asset in the panel", lambda: "All good." in browser.text("#asset-panel"), timeout=60)
    browser.type("#asset-panel", ESCAPE)
    browser.wait("the closed panel", lambda: count(browser, "#asset-panel") == 0)
    assert "asset=" not in browser.script("return location.hash")
    print("a link to an asset opens its session and the asset")

    # A file attached from the machine: its card, saved as an asset; one not
    # there fails, says why, and the model hears of it.
    send(browser, "attach a file")
    idle(browser, "the attaching reply")
    attached = "#transcript [data-attach-row] [data-asset='artifact'][data-asset-view='doc']"
    browser.wait(
        "the attached report",
        lambda: "All good." in browser.text(attached + " [data-asset-body]"),
        timeout=60,
    )
    browser.wait(
        "the file that is not there",
        lambda: "gone.png" in browser.text("#transcript [data-attach-state='failed']"),
        timeout=60,
    )
    browser.shot("attachment-cards")
    browser.script("document.querySelector(arguments[0]).click()", attached + " [data-action='attachment-save']")
    browser.wait("the save choices", lambda: count(browser, "[data-action='attachment-save-session']") == 1)
    browser.click("[data-action='attachment-save-session']")
    browser.wait("the saved asset", lambda: "saved as asset_" in browser.text("#status"))
    send(browser, "and now?")
    idle(browser, "the next reply")
    # The warning that says so, whose details fold behind its title.
    told = (
        "return [...document.querySelectorAll(\"#transcript [data-event-level='warning']\")]"
        ".find(row => row.innerText.includes('The agent was told:'))"
    )
    browser.wait("the failure told to the model", lambda: browser.script(told + " !== undefined"), timeout=30)
    browser.script(told + ".querySelector(\"[data-action='toggle-block']\").click()")
    browser.wait("what the model was told", lambda: "- gone.png" in browser.script(told + ".innerText"))
    print("a file attached from the machine shows, saves as an asset, and a failed one is told")
    choose_transcript(browser, "full")


def assets_tab(browser):
    """The Assets tab lists every project's and every session's assets: a
    filter narrows them to a project or none and to a level, session or
    project, and kinds and a search narrow further; a session's own name
    their session. One opens on its own page, is renamed, and is deleted
    after asking, from its menu."""
    new_session(browser)
    send(browser, "save a project report")
    idle(browser, "the saving call")
    # And one the session keeps to itself.
    send(browser, "show a report")
    idle(browser, "the showing call")
    view(browser, "assets")
    row = "#assets-page [data-asset-row]"
    titles = lambda: browser.script(
        "return [...document.querySelectorAll('#assets-page [data-asset-row-title]')].map((e) => e.innerText)"
    )
    places = lambda: browser.script(
        "return [...document.querySelectorAll('#assets-page [data-asset-place]')].map((e) => e.dataset.assetPlace)"
    )
    # Both levels at first.
    browser.wait(
        "the project's and the session's assets",
        lambda: "Shared report" in titles() and "session" in places(),
        timeout=60,
    )
    assert count(browser, "#assets-page [data-filter-dot]") == 0
    assert count(browser, "#assets-page [data-asset-tree]") >= 1, "a session's own names its session"
    browser.shot("assets-tab-all")
    # Narrowed to a level by the filter.
    browser.click("#assets-filter-toggle")
    browser.wait("the filter", lambda: count(browser, "#assets-filter") == 1)
    browser.click("#assets-filter [data-asset-filter=level][data-value='Session']")
    browser.wait(
        "the sessions' own",
        lambda: titles() and "Shared report" not in titles() and set(places()) == {"session"},
    )
    assert count(browser, "#assets-page [data-filter-dot]") == 1
    browser.click("#assets-filter [data-asset-filter=project][data-value='No project']")
    browser.wait("no project's sessions' own", lambda: titles() and set(places()) == {"session"})
    browser.click("#assets-filter [data-asset-filter=level][data-value='Project']")
    browser.wait("the kept asset", lambda: titles() == ["Shared report"])
    browser.shot("assets-tab-filter")
    browser.click("#assets-filter-toggle")
    browser.wait("the closed filter", lambda: count(browser, "#assets-filter") == 0)
    assert titles() == ["Shared report"], titles()
    assert "1 asset" in browser.text("[data-assets-total]")
    browser.click("#assets-page [data-asset-kind='Images']")
    browser.wait("the kind filter", lambda: count(browser, row) == 0)
    browser.click("#assets-page [data-asset-kind='Documents']")
    browser.wait("documents", lambda: count(browser, row) == 1)
    browser.type("#assets-search", "nothing like it")
    browser.wait("the search", lambda: count(browser, row) == 0)
    browser.script("const e = document.querySelector('#assets-search'); e.value = ''; e.dispatchEvent(new Event('input', {bubbles: true}))")
    browser.wait("the row back", lambda: count(browser, row) == 1)
    # Opened, a document shows on its own page, and Back returns to the list.
    browser.click(row)
    browser.wait("the asset's page", lambda: "All good." in browser.text("#asset-page-body"), timeout=30)
    browser.shot("assets-page")
    browser.click("#asset-page-back")
    browser.wait("the list again", lambda: count(browser, "#asset-page") == 0 and count(browser, row) == 1)
    browser.shot("assets-tab")
    if SCREENSHOTS:
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
        browser.shot("assets-tab-dark")
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
    # Renamed from its menu, the card and the listing follow.
    browser.click(row + " [data-row-menu]")
    browser.click("[data-row-menu-list] [data-menu-item='rename']")
    browser.wait("the rename dialog", lambda: count(browser, "#asset-rename-title") == 1)
    browser.script("const e = document.querySelector('#asset-rename-title'); e.value = 'Renamed report'; e.dispatchEvent(new Event('input', {bubbles: true}))")
    browser.click("#asset-rename-save")
    browser.wait("the new title", lambda: titles() == ["Renamed report"])
    # Deleted after asking.
    browser.click(row + " [data-row-menu]")
    browser.click("[data-row-menu-list] [data-menu-item='delete']")
    browser.wait("the confirmation", lambda: count(browser, "#asset-delete-confirm") == 1)
    browser.click("#asset-delete-confirm")
    browser.wait("the empty tab", lambda: count(browser, row) == 0 and "No assets here yet" in browser.text("#assets-page"))
    # Pictures open in the media viewer, which steps through the tab's
    # pictures and shows an asset's details.
    view(browser, "chat")
    send(browser, "show two images")
    idle(browser, "the images")
    view(browser, "assets")
    browser.click("#assets-filter-toggle")
    browser.click("#assets-filter [data-asset-filter=level][data-value='All levels']")
    browser.click("#assets-filter-toggle")
    browser.click("#assets-page [data-asset-kind='Images']")
    # Another scenario of the same daemons may have shown images too.
    browser.wait("the images", lambda: count(browser, row) >= 2, timeout=30)
    images = count(browser, row)
    # Their cards show the thumbnails the daemon makes, never the files.
    browser.wait(
        "the thumbnails",
        lambda: count(browser, row + " img[data-asset-thumbnail]") == images,
        timeout=30,
    )
    browser.shot("assets-images")
    # The browser keeps them by content, so a later load asks only about
    # new content.
    shas = browser.script(
        "return [...document.querySelectorAll(arguments[0])].map(e => e.dataset.assetSha)",
        row + " [data-asset-view='tile']",
    )
    kept = lambda: browser.script_async(
        "const done = arguments[arguments.length - 1];"
        "caches.open('cookie-asset-thumbnails-1').then(c => c.keys())"
        ".then(keys => done(keys.map(k => k.url.split('/').pop())), () => done([]))"
    )
    browser.wait("the kept thumbnails", lambda: set(shas) <= set(kept()), timeout=30)
    browser.click(row)
    browser.wait("the viewer", lambda: count(browser, "#media-viewer [data-viewer-file]") == 1, timeout=30)
    assert "1 / %d" % images in browser.text("#media-viewer-position"), browser.text("#media-viewer-position")
    browser.click("#media-viewer-details")
    browser.wait("the details", lambda: "asset_" in browser.text("#media-viewer-info"), timeout=30)
    browser.shot("assets-viewer-details")
    browser.click("#media-viewer-next")
    browser.wait(
        "the second image",
        lambda: "2 / %d" % images in browser.text("#media-viewer-position")
        and count(browser, "#media-viewer [data-viewer-file]") == 1,
        timeout=30,
    )
    browser.click("#media-viewer-close")
    browser.wait("the closed viewer", lambda: count(browser, "#media-viewer") == 0)
    # A PDF is a document: its card shows the first page when the daemon
    # has pdftoppm, else its icon, and its page holds the PDF viewer.
    view(browser, "chat")
    send(browser, "save a paper")
    idle(browser, "the paper")
    view(browser, "assets")
    browser.click("#assets-page [data-asset-kind='Documents']")
    paper = "#assets-page [data-asset-row]:has([data-asset-type='application/pdf'])"
    browser.wait("the paper's card", lambda: count(browser, paper) == 1, timeout=30)
    browser.wait(
        "its thumbnail or icon",
        lambda: browser.script(
            "const e = document.querySelector(arguments[0]); return e && e.dataset.shown",
            paper + " [data-asset-view='tile']",
        )
        in ("yes", "icon"),
        timeout=60,
    )
    browser.shot("assets-pdf-card")
    browser.click(paper)
    browser.wait("the PDF viewer", lambda: count(browser, "#asset-page-body iframe[data-pdf-frame]") == 1, timeout=30)
    time.sleep(1)
    browser.shot("assets-pdf-page")
    browser.click("#asset-page-back")
    view(browser, "chat")
    print("the Assets tab lists, filters, opens, renames, and deletes assets, and steps through its pictures")


def compaction_row(browser):
    """A compaction inside a run: the fold above it settles, its row spins
    with its time and the message waiting behind it, then becomes the
    compaction's row in its place, and the run goes on in a fold below."""
    try:
        compaction_row_steps(browser)
    finally:
        # The session's log, for the TUI's render preview of the same rows
        # and to see what went wrong.
        save_session_log(browser, "compaction-row-session")
        choose_transcript(browser, "full")
    print("a compaction inside a run settles the fold above it and stands in its place")


def compaction_row_steps(browser):
    choose_transcript(browser, "reduced")
    new_session(browser)
    # Earlier turns, for the compaction to summarize.
    for text, answer in (("take some bulky notes", "all of the notes"), ("show me some markdown", "A heading")):
        send(browser, text)
        idle(browser, "the answer to %r" % text, answer)
    send(browser, "compact midway")
    compacting = '#transcript .cx-divider[data-block-key^="compacting:"]'
    browser.wait("the compaction's row", lambda: count(browser, compacting) == 1, timeout=60)
    # The work above it settled: no fold counts on, nor a working row.
    assert count(browser, "#transcript [data-work=live]") == 0, "the fold above the compaction still counts"
    assert count(browser, "#transcript [data-work=done]") == 1, "the work above the compaction is not folded"
    assert count(browser, "#working") == 0, "a working row besides the compaction's"
    send(browser, "after the compaction")
    browser.wait("the waiting message on the row", lambda: "1 message waits" in browser.text(compacting))
    before = browser.script(
        "return [...document.querySelectorAll('#transcript .collapsible-row, #transcript .cx-divider')].findIndex((row) => row.matches(arguments[0]))",
        compacting,
    )
    assert before >= 0, "the compaction ended before its row was seen waiting"
    review_shots(browser, "compaction-mid-run", compacting)
    assert count(browser, compacting) == 1, "the compaction ended during its screenshots"
    urllib.request.urlopen(urllib.request.Request(MODEL_SERVER + "/v1/compaction/release", data=b"{}"), timeout=10)
    browser.wait(
        "the compaction's end",
        lambda: count(browser, compacting) == 0 and count(browser, '#transcript .cx-divider[data-block-key^="compaction:"]') == 1,
        timeout=60,
    )
    after = browser.script(
        "return [...document.querySelectorAll('#transcript .collapsible-row, #transcript .cx-divider')].findIndex((row) => row.matches('[data-block-key^=\"compaction:\"]'))"
    )
    assert after == before, "the compaction's row moved: %s to %s" % (before, after)
    idle(browser, "the run's end")
    browser.wait("the work after it", lambda: count(browser, "#transcript [data-work=done]") >= 2)
    folds = browser.script(
        "const rows = [...document.querySelectorAll('#transcript .collapsible-row, #transcript .cx-divider')];"
        "const at = rows.findIndex((row) => row.matches('[data-block-key^=\"compaction:\"]'));"
        "return [rows.slice(0, at).filter((row) => row.matches('[data-work]')).length,"
        " rows.slice(at + 1).filter((row) => row.matches('[data-work]')).length]"
    )
    assert folds[0] >= 1 and folds[1] >= 1, "a fold on each side of the compaction: %s" % folds
    review_shots(browser, "compaction-mid-run-done", '#transcript .cx-divider[data-block-key^="compaction:"]')


def save_session_log(browser, name):
    """Copies the open session's directory to SCREENSHOT_DIR/`name`."""
    if not SCREENSHOTS:
        return
    session = open_session_id(browser)
    target = os.path.join(SCREENSHOTS, name)
    shutil.rmtree(target, ignore_errors=True)
    for root, dirs, _ in os.walk(os.path.join(HOME, ".cookie-agent", "sessions")):
        if session in dirs:
            shutil.copytree(os.path.join(root, session), target)
            return


def session_depth(browser):
    """Subagents, history edits, goals, background calls, media, skills, and
    permission overrides."""
    # A delegation whose subagent answers slowly. Collapsed (the default),
    # the open session's row counts it in a chip and lists no subagent (the
    # user, 2026-12-15); its delegate call says what it does.
    new_session(browser)
    send(browser, "delegate slowly")
    nested = "aside [data-subagents] [data-tree-session]"
    running_chip = open_row(browser) + " [data-chip=running]"
    browser.wait("the running chip on its session", lambda: count(browser, running_chip + "[data-count='1']") == 1, timeout=60)
    assert tree_state(browser) == "collapsed", tree_state(browser)
    assert count(browser, nested) == 0, "the collapsed tree lists a subagent"
    assert count(browser, open_row(browser) + " [data-session-badges].hidden") == 1, "the chips share the line with where it runs"
    # The chip acts as the chevron: it expands the tree, and folds it again.
    browser.click(running_chip)
    browser.wait("the running subagent under its session", lambda: tree_state(browser) == "expanded" and count(browser, nested) == 1)
    browser.click(running_chip)
    browser.wait("the folded tree", lambda: tree_state(browser) == "collapsed" and count(browser, nested) == 0)
    browser.click(running_chip)
    browser.wait("the running subagent under its session", lambda: count(browser, nested) == 1)
    assert browser.script(NESTED_UNDER_OPEN_ROW), "the subagents are not under the open session's row"
    assert count(browser, "aside [data-subagents] [data-delete]") == 0, "a subagent offers deleting"
    assert "helper" in browser.text("aside [data-subagents]"), browser.text("aside [data-subagents]")
    browser.wait(
        "the subagent's activity",
        lambda: browser.text("#transcript [data-delegate-activity]") != "",
        timeout=30,
    )
    print("a running subagent shows under its session:", browser.text("#transcript [data-delegate-activity]"))
    browser.shot("subagent-live")
    review_shots(browser, "delegate-running", "#transcript [data-delegate]")
    # Opened while it runs, the subagent keeps its transcript when its run
    # ends.
    browser.click(nested)
    browser.wait("the running child session", lambda: "child task" in browser.text("#transcript"))
    browser.wait("the child's answer", lambda: "word59" in browser.text("#transcript"), timeout=120)
    browser.wait("the child's end", lambda: count(browser, nested + " [data-session-activity=running]") == 0, timeout=30)
    time.sleep(1)
    assert "word59" in browser.text("#transcript"), "the finished subagent's transcript went blank"
    print("a subagent opened while it runs keeps its transcript when it finishes")
    browser.click("main [data-crumb]")
    browser.wait("the delegation", lambda: "The tool ran." in browser.text("#transcript"), timeout=90)
    review_shots(browser, "delegate-done", "#transcript [data-delegate]")
    # Nothing runs: no chips, and collapsed, the tree shows nothing.
    browser.wait("no chips", lambda: count(browser, open_row(browser) + " [data-chip]") == 0)
    click_row(browser, open_row(browser))
    browser.wait("the empty collapsed tree", lambda: tree_state(browser) == "collapsed" and count(browser, nested) == 0)
    print("collapsed, the tree hides its subagents")
    # A click on the open session's row expands it: the whole hierarchy,
    # its finished subagent folded behind its count until shown.
    click_row(browser, open_row(browser))
    group_fold = "aside [data-subagents] [data-tree-group-fold]"
    browser.wait(
        "the expanded tree",
        lambda: tree_state(browser) == "expanded" and count(browser, nested) == 0
        and count(browser, group_fold + "[data-idle='1'][aria-expanded=false]") == 1,
    )
    browser.click(group_fold)
    browser.wait("the idle subagent shown", lambda: count(browser, nested) == 1)
    assert browser.script("return document.querySelector(arguments[0]).getAttribute('aria-expanded')", open_row(browser)) == "true"
    # A finished subagent shows no mark, as a finished session's row does.
    assert count(browser, nested + " [data-session-activity]") == 0, "a finished subagent shows a status mark"
    browser.shot("subagent-tree")
    root_title = browser.text("#session-title")
    root = browser.script("return document.querySelector(arguments[0]).dataset.session", open_row(browser))
    # A subagent opens from the nested tree; the breadcrumb leads back.
    browser.click(nested)
    browser.wait("the child session", lambda: "child task" in browser.text("#transcript"))
    assert "helper" in browser.text("#session-title"), browser.text("#session-title")
    browser.wait("the breadcrumb", lambda: shown(browser, "main [data-crumb]"))
    assert root_title in browser.text("main nav[aria-label=Path]"), browser.text("main nav[aria-label=Path]")
    # With the subagent open, the root's row keeps its chevron, which folds
    # the tree on its own; rows without subagents never show one.
    chevron = 'aside [data-session="%s"] [data-tree-chevron]' % root
    assert count(browser, chevron) == 1, "the root lost its chevron while a subagent is open"
    assert count(browser, "aside [data-session] [data-tree-chevron]") == 1, "a session without subagents shows a chevron"
    browser.click(chevron)
    browser.wait("the folded tree", lambda: tree_state(browser) == "collapsed")
    browser.click(chevron)
    browser.wait("the unfolded tree", lambda: tree_state(browser) == "expanded")
    assert "helper" in browser.text("#session-title"), "the chevron left the open subagent"
    # A subagent's title bar has its handle and its full ID, each to copy.
    browser.wait("the subagent's handle", lambda: count(browser, "main [data-session-ids] [data-copy-id=handle]") == 1)
    assert re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", browser.script(
        "return document.querySelector('main [data-session-ids] [data-copy-id=session]').textContent"
    ).strip()), "the subagent's ID is not a full ID"
    browser.shot("subagent")
    browser.click("main [data-crumb]")
    browser.wait("back at the root", lambda: browser.text("#session-title") == root_title)
    print("a subagent opens from the nested tree; the breadcrumb leads back")
    # Its delegate call's session reference opens it too.
    browser.click("#transcript [data-action=toggle-tool]")
    browser.wait(
        "the session reference",
        lambda: count(browser, "#transcript [data-action=open-session]") > 0,
    )
    browser.click("#transcript [data-action=open-session]")
    browser.wait("the child session", lambda: "child task" in browser.text("#transcript"))
    browser.click("main [data-crumb]")
    browser.wait("back at the root", lambda: browser.text("#session-title") == root_title)
    # The browser remembers the expanded tree, and the click that collapses it.
    def reopen():
        # A load of its own: going to the address the page already shows can
        # return before the old page is gone, and the checks below read it.
        # By a link to the root: the page's own reopen goes to the session the
        # browser's copy last noted open, which is written a second after a
        # change, so it can still be the subagent the scenario just left.
        browser.go("about:blank")
        browser.go(LINK.split("#")[0] + "#session=%s" % root)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        browser.wait("the session row", lambda: count(browser, 'aside [data-session="%s"]' % root) == 1)
        browser.wait("the session again", lambda: browser.text("#session-title") == root_title)
    reopen()
    browser.wait("the remembered expanded tree", lambda: tree_state(browser) == "expanded" and count(browser, group_fold) == 1)
    browser.click(group_fold)
    browser.wait("the idle subagent shown", lambda: count(browser, nested) == 1)
    click_row(browser, open_row(browser))
    browser.wait("the collapsed tree", lambda: tree_state(browser) == "collapsed" and count(browser, nested) == 0)
    reopen()
    browser.wait("the remembered collapsed tree", lambda: tree_state(browser) == "collapsed" and count(browser, nested) == 0)
    print("a click on the open session's row expands or collapses its tree; the browser remembers it")
    # On a phone the sessions are the page: going back up to them, the open
    # session's row goes back to it rather than folding its tree.
    phone = Browser(touch=True)
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        row = '#sidebar [data-session="%s"]' % root
        listed = lambda: count(phone, SESSIONS_PAGE) == 1
        if not listed():
            phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: listed() and count(phone, row) == 1)
        phone.script("document.querySelector(arguments[0]).click()", row)
        phone.wait("the root", lambda: not listed() and phone.text("#session-title") == root_title)
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions again", listed)
        before = tree_state(phone)
        # Its chevron folds and unfolds the tree, and leaves the list up.
        phone.script("document.querySelector(arguments[0]).click()", row + " [data-tree-chevron]")
        phone.wait("the other tree state", lambda: tree_state(phone) not in ("", before))
        assert listed(), "the chevron left the sessions"
        phone.script("document.querySelector(arguments[0]).click()", row + " [data-tree-chevron]")
        phone.wait("the tree back", lambda: tree_state(phone) == before)
        phone.script("document.querySelector(arguments[0]).click()", row)
        phone.wait("the root again", lambda: not listed())
        assert tree_state(phone) == before, "the row folded the tree"
        print("phone: the open session's row goes back to it; its chevron folds the tree")
    finally:
        phone.close()

    # The child has finished its turn, but is waiting on its grandchild.
    # Both count as running on the collapsed tree's chip; expanded, both
    # show.
    new_session(browser)
    send(browser, "delegate deeply")
    browser.wait(
        "the waiting child and running grandchild on the chip",
        lambda: count(browser, open_row(browser) + " [data-chip=running][data-count='2']") == 1
        and count(browser, nested) == 0,
        timeout=90,
    )
    click_row(browser, open_row(browser))
    browser.wait(
        "the waiting child and running grandchild in the expanded tree",
        lambda: count(browser, nested) == 2
        and count(browser, nested + " [data-session-activity=waiting]") == 1
        and count(browser, nested + " [data-session-activity=running]") == 1
        and "grandchild task" in browser.text("aside [data-subagents]"),
        timeout=90,
    )
    click_row(browser, open_row(browser))
    browser.wait("the collapsed tree", lambda: tree_state(browser) == "collapsed")
    deep = browser.script("return document.querySelector(arguments[0]).dataset.session", open_row(browser))
    browser.shot("tree-collapsed-running")
    click_row(browser, open_row(browser))
    browser.wait(
        "the expanded tree",
        lambda: tree_state(browser) == "expanded" and count(browser, "aside [data-subagents] [data-dimmed]") == 0,
    )
    assert count(browser, nested) == 2
    browser.shot("tree-expanded")
    click_row(browser, open_row(browser))
    browser.wait("the collapsed tree", lambda: tree_state(browser) == "collapsed")
    # The parent's own turn ends before the grandchild's. Its chip keeps
    # counting the active branch, even after opening a different chat.
    browser.wait(
        "the waiting root with its grandchild still running",
        lambda: count(browser, 'aside [data-session-row="%s"] [data-session-activity=waiting]' % deep) == 1
        and count(browser, 'aside [data-session-row="%s"] [data-chip=running]' % deep) == 1,
    )
    click_row(browser, 'aside [data-session="%s"]' % root)
    browser.wait("another session", lambda: browser.text("#session-title") == root_title)
    # Under a root that is not open, its chips count them: the child waiting
    # on its grandchild runs, as the grandchild does.
    browser.wait(
        "the chips of the original root",
        lambda: count(
            browser,
            'aside [data-session-row="%s"] [data-subagent-chips] [data-chip=running][data-count="2"]' % deep,
        ) == 1
        and count(browser, "aside [data-row-subagents] [data-tree-session]") == 0,
    )
    browser.shot("tree-collapsed-waiting-unopened")
    print("a collapsed root that is not open counts its child waiting on its subagent as running")
    click_row(browser, 'aside [data-session="%s"]' % deep)
    browser.wait("the deep session", lambda: count(browser, 'aside [data-session="%s"][aria-current=true]' % deep) == 1)
    browser.wait(
        "the grandchild's end",
        lambda: count(browser, 'aside [data-session-row="%s"] [data-chip]' % deep) == 0,
        timeout=90,
    )

    # Fork at a message, then revert one.
    new_session(browser)
    send(browser, "hello there")
    browser.wait("the first answer", lambda: answers(browser) >= 1)
    idle(browser, "the first run's end")
    send(browser, "second message")
    browser.wait("the second answer", lambda: answers(browser) >= 2)
    idle(browser, "the second run's end")
    first = browser.text("#session-title")
    # The newest message's icons show under the mouse.
    hover(browser, "#transcript [data-latest] [data-action=message-fork]")
    browser.shot("message-icons")
    browser.click("#transcript [data-latest] [data-action=message-fork]")
    browser.wait("the fork guard", lambda: "new session" in browser.text("#sheet"))
    browser.shot("fork-guard")
    browser.click("#fork-confirm")
    browser.wait(
        "the fork",
        lambda: browser.text("#session-title") not in (first, "New session")
        and "hello there" in browser.text("#transcript")
        and "second message" not in browser.text("#transcript")
        and browser.script("return document.querySelector('#composer').value") == "second message",
    )
    print("forked the session before its second message; its text is in the fork's composer")
    browser.shot("fork")
    clear_composer(browser)
    # The fork already holds the first message's answer.
    sent = answers(browser)
    send(browser, "third message")
    browser.wait("the third answer", lambda: answers(browser) > sent)
    idle(browser, "the third run's end")

    # Revert to the end of the first reply, from the icon under it, which
    # always shows; it asks at the icon.
    close_sheet(browser)
    hover(browser, "#transcript [data-action=reply-revert]")
    browser.wait(
        "the first reply's icons",
        lambda: browser.script(
            "return getComputedStyle(document.querySelector('#transcript [data-message-actions]:has([data-action=reply-revert])')).opacity"
        ) == "1",
    )
    browser.click("#transcript [data-action=reply-revert]")
    browser.wait("the revert guard", lambda: "end of this reply" in browser.text("#sheet"))
    assert browser.script("return document.querySelector('#sheet').dataset.anchored") == "true", "the guard is not at its icon"
    browser.shot("reply-revert")
    browser.click("#revert-confirm")
    browser.wait("the revert", lambda: "third message" not in browser.text("#transcript"))
    assert browser.script("return document.querySelector('#composer').value") == ""
    print("reverted to the end of the first reply")
    sent = answers(browser)
    send(browser, "third message")
    browser.wait("the third answer", lambda: answers(browser) > sent)
    idle(browser, "the third run's end")

    close_sheet(browser)
    hover(browser, "#transcript [data-latest] [data-action=message-revert]")
    browser.click("#transcript [data-latest] [data-action=message-revert]")
    browser.wait("the revert guard", lambda: "Revert to before" in browser.text("#sheet"))
    browser.click("#revert-confirm")
    browser.wait(
        "the revert",
        lambda: "third message" not in browser.text("#transcript")
        and browser.script("return document.querySelector('#composer').value") == "third message",
    )
    print("reverted the last message; its text is back in the composer")
    browser.shot("revert")
    clear_composer(browser)

    # A `/` word lists the commands; Control-Enter sends it as a message,
    # and text with more after the word is a message.
    browser.type("#composer", "/comp")
    browser.wait("the command list", lambda: count(browser, "#slash-commands [data-slash=compact]") == 1)
    assert count(browser, "#sheet") == 0, "typing a slash opened a sheet"
    clear_composer(browser)
    sent = answers(browser)
    send(browser, "/compact", CONTROL + ENTER + NULL)
    browser.wait("the slash message's answer", lambda: answers(browser) > sent)
    idle(browser, "the slash message's run's end")
    sent = answers(browser)
    send(browser, "/compact is a word here")
    browser.wait("the second slash message's answer", lambda: answers(browser) > sent)
    idle(browser, "the second slash message's run's end")
    assert browser.script(
        "return [...document.querySelectorAll('#transcript .user-message')].some((m) => m.innerText.includes('/compact'))"
    ), "the text was not sent as a message"
    assert count(browser, "#sheet") == 0, "a sheet opened for a slash text"
    print("typing /compact sends it as a message")

    # Compact the context from the ⋮ menu, with a focus. A message sent
    # during the compaction waits behind it, and the work row says so.
    menu(browser, "compact")
    browser.wait("the compact sheet", lambda: count(browser, "#compact-run") == 1)
    browser.type("#compact-focus", "keep the greetings, compact slowly")
    browser.shot("compact-sheet")
    browser.click("#compact-run")
    close_sheet(browser)
    send(browser, "after the compaction")
    compacting = '#transcript .cx-divider[data-block-key^="compacting:"]'
    browser.wait("the compaction's row", lambda: count(browser, compacting) == 1 and "1 message" in browser.text(compacting))
    assert count(browser, "#working") == 0, "a compaction spins in its row, not a working row"
    review_shots(browser, "compacting", compacting)
    # The session's log as it compacts, for the TUI's render preview.
    save_session_log(browser, "compacting-session")
    # The compaction is no run: `idle` would not wait for it.
    browser.wait("the compaction's end", lambda: count(browser, compacting) == 0, timeout=60)
    # Its row comes with the next frame or so, not always the same one.
    browser.wait("the compaction's row after it", lambda: "context compacted" in browser.text("#transcript").lower(), timeout=10)
    browser.wait(
        "the queued message's answer",
        lambda: "after the compaction" in browser.text("#transcript")
        and re.search(r"\bok\b", browser.text("#transcript").split("after the compaction")[-1]),
        timeout=60,
    )
    idle(browser, "the queued message's run's end")
    print("a message sent during a compaction waits behind it, and the compaction's row says so")
    # Then without a focus.
    menu(browser, "compact")
    browser.wait("the compact sheet", lambda: count(browser, "#compact-run") == 1)
    browser.click("#compact-run")
    browser.wait(
        "the compaction",
        lambda: any(
            word in browser.text("#compact-outcome")
            for word in ("context compacted", "checkpoint", "compaction failed")
        ),
        timeout=60,
    )
    print("compact: %s" % browser.text("#compact-outcome"))
    close_sheet(browser)
    browser.shot("compact")
    assert count(browser, "#transcript [data-action=compaction-revert]") >= 1, "a compaction's revert"
    browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
    browser.shot("compact-dark")
    browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})

    # A goal, paused while its run streams. The engine tells the agent of a
    # pause only while the session runs (an idle one has no one to tell), so
    # the objective makes the scripted model answer slowly, and the pause
    # waits for that answer to stream: pausing between the goal's runs would
    # send no control message.
    menu(browser, "goal")
    browser.wait("the goal sheet", lambda: count(browser, "#goal-input") == 1)
    browser.type("#goal-input", "finish the scenario slowly")
    browser.shot("goal-sheet")
    browser.click("#goal-set")
    # The bar above the composer opens the goal's tab, whose
    # controls follow its status.
    browser.wait("the goal bar", lambda: count(browser, "#goal-bar[data-goal-status=active]") == 1)
    assert count(browser, "#goal-bar [data-goal-met]") == 0
    browser.shot("goal")
    close_sheet(browser)
    browser.click("#goal-open")
    browser.wait("the pause control", lambda: count(browser, "#sheet [data-goal-action=pause]") == 1)
    browser.wait("the goal run's answer", lambda: "word3" in browser.text("#transcript"))
    browser.click("#sheet [data-goal-action=pause]")
    browser.wait("the paused goal", lambda: count(browser, "#sheet [data-goal-action=resume]") == 1)
    browser.wait("the paused bar", lambda: count(browser, "#goal-bar[data-goal-status=paused]") == 1)
    close_sheet(browser)
    print("set a goal and paused it")
    browser.shot("goal-paused")
    idle(browser, "the goal run's end")
    # The pause's control message rode along with the goal's run.
    pause_row = """
        const rows = [...document.querySelectorAll('#transcript [data-action=toggle-block][data-block-key^="producer:"]')];
        const row = rows.findLast(row => row.innerText.includes('Goal paused'));
        if (!row) return null;
    """
    browser.wait("the folded goal control row", lambda: browser.script(pause_row + "return row.ariaExpanded") == "false")
    browser.script(pause_row + "row.click()")
    browser.wait("the opened goal control row", lambda: browser.script(
        pause_row + "return row.ariaExpanded === 'true' && row.parentElement.innerText.includes('goal_id')"
    ))
    print("goal control messages fold under their summary and open on a click")
    # A cancelled goal leaves the composer; its details stay in the goal
    # sheet.
    browser.click("#goal-open")
    browser.wait("the cancel control", lambda: count(browser, "#sheet [data-goal-action=cancel]") == 1)
    browser.click("#sheet [data-goal-action=cancel]")
    browser.wait("the bar gone with the cancelled goal", lambda: count(browser, "#goal-bar") == 0)
    close_sheet(browser)
    menu(browser, "goal")
    browser.wait("the cancelled goal's sheet", lambda: count(browser, "[data-goal-detail][data-goal-status=cancelled]") == 1)
    close_sheet(browser)
    print("a cancelled goal leaves the composer and keeps its details")

    # Move a slow call to the background, list it, and stop it.
    send(browser, "be sleepy")
    # The approval takes the composer's place until it is answered.
    browser.wait("the approval", lambda: count(browser, "#approval-dock [data-decision=approve_once]") > 0)
    assert count(browser, "#composer") == 0, "the composer beside the approval"
    browser.click("#approval-dock [data-decision=approve_once]")
    browser.wait("the composer back", lambda: count(browser, "#composer") == 1)
    browser.wait("the background control", lambda: count(browser, "#transcript [data-action=background]") > 0)
    # The control shows once the call is approved, a moment before the call
    # starts and can move; until then the daemon refuses, and the user, like
    # this scenario, asks again.
    asked = [0.0]

    def in_background():
        if count(browser, "#background-badge") > 0:
            return True
        if time.time() - asked[0] >= 1:
            asked[0] = time.time()
            browser.click("#transcript [data-action=background]")
        return False

    browser.wait("the background badge", in_background)
    browser.shot("background")
    # Once its run ends, the session waits on the call: its row has an hourglass,
    # and its tooltip says what it waits on.
    waiting_row = "aside [data-session-row] [aria-current=true]"
    browser.wait(
        "the waiting row",
        lambda: count(browser, waiting_row + ' [data-session-activity="waiting"]') == 1,
        timeout=40,
    )
    tooltip = browser.script("return document.querySelector(arguments[0]).title", waiting_row)
    assert "waiting on: background call" in tooltip, tooltip
    print("a session waiting on a background call shows it:", tooltip.splitlines()[-1])
    menu(browser, "background")
    browser.wait("the background sheet", lambda: count(browser, "#sheet [data-stop]") > 0)
    browser.shot("background-sheet")
    browser.click("#sheet [data-stop]")
    browser.wait("the stopped call", lambda: count(browser, "#background-badge") == 0, timeout=40)
    # The tab stays open on its empty state as the session moves on.
    browser.wait(
        "the empty background tab",
        lambda: "No calls are running in the background." in browser.text("#sheet"),
    )
    browser.click("#sheet h2 ~ button")
    browser.wait("the closed sheet", lambda: count(browser, "#sheet") == 0)
    print("moved a call to the background, listed it, and stopped it")
    browser.wait(
        "the background report row",
        lambda: browser.script(
            "return [...document.querySelectorAll('#transcript [data-action=toggle-block]')]"
            ".some((row) => /background/i.test(row.innerText))"
        ),
        timeout=40,
    )
    assert "<background_result" not in browser.text("#transcript"), "a background report shows unfolded"
    browser.shot("background-report")
    idle(browser)

    # Attach an image; one too large is offered downscaled.
    uploads = tempfile.mkdtemp(prefix="cookie-web-e2e-")
    atexit.register(shutil.rmtree, uploads, True)
    small = png(os.path.join(uploads, "small.png"), 64, 48)
    browser.type("#attach-input", small)
    browser.wait("the small chip", lambda: "small.png" in browser.text("#draft-files"))
    large = png(os.path.join(uploads, "large.png"), 600, 400, noisy=True)
    browser.type("#attach-input", large)
    browser.wait("the downscale offer", lambda: "Downscale" in browser.text("#downscale-offer"))
    browser.shot("downscale-offer")
    browser.click("#downscale-accept")
    browser.wait("the downscaled chip", lambda: "large.jpg" in browser.text("#draft-files"), timeout=40)
    browser.shot("attachments")
    send(browser, "look at these")
    browser.wait(
        "the attached images",
        lambda: count(browser, "#transcript .user-message [data-asset-view=\"thumb\"] img") >= 2,
    )
    print("attached an image and a downscaled one; both show in the message")
    browser.shot("attached")

    # A tool's media block shows inline.
    send(browser, "show the picture")
    idle(browser, "the read", text="Read dot.png")
    browser.script(
        "const tools = document.querySelectorAll('#transcript [data-action=toggle-tool]');"
        "tools[tools.length - 1].click()"
    )
    browser.wait(
        "the media block",
        lambda: count(browser, "#transcript [data-tool] [data-asset-view=\"thumb\"] img") >= 1,
    )
    print("a read's media block shows inline")
    browser.shot("media-block")
    media_viewer(browser)

    # Run a skill.
    menu(browser, "skills")
    browser.wait("the skill search", lambda: count(browser, "#skill-search") == 1)
    browser.type("#skill-search", "gre")
    browser.wait("the skills", lambda: count(browser, "#sheet [data-skill=greet]") == 1)
    browser.click("#sheet [data-skill=greet]")
    browser.type("#skill-args", "Ada")
    browser.shot("skills")
    browser.click("#skill-run")
    browser.wait("the skill", lambda: "greet" in browser.text("#transcript").lower() and "skill" in browser.text("#transcript").lower())
    print("ran the greet skill")
    idle(browser, "the skill run's end")

    # A permission override, then its removal.
    menu(browser, "permissions")
    browser.wait("the permissions", lambda: count(browser, "#sheet .permission-row") > 0)
    set_text(browser, "#permission-action", "bash")
    browser.type("#permission-pattern", "git *")
    browser.click("#sheet [data-new-effect=allow]")
    browser.click("#permission-add")
    browser.wait(
        "the override",
        lambda: count(browser, '#sheet [data-rule="bash git *"]') == 1
        and "You" in browser.text('#sheet [data-rule="bash git *"]'),
    )
    browser.shot("permissions")
    browser.click('#sheet [data-remove="bash git *"]')
    browser.wait("the removed override", lambda: count(browser, '#sheet [data-rule="bash git *"]') == 0)
    print("added a session permission override and removed it")
    browser.click("#sheet h2 ~ button")

    # A new session's draft rules are previewed against its agent.
    new_session(browser)
    menu(browser, "permissions")
    browser.wait("the draft preview", lambda: "Rules for the new session" in browser.text("#sheet"))
    browser.wait("the previewed rules", lambda: count(browser, "#sheet .permission-row") > 0)
    set_text(browser, "#permission-action", "read")
    browser.type("#permission-pattern", "secrets/*")
    browser.click("#sheet [data-new-effect=deny]")
    browser.click("#permission-add")
    browser.wait("the draft rule", lambda: count(browser, '#sheet [data-rule="read secrets/*"]') == 1)
    print("previewed a draft rule for a new session")
    browser.shot("permissions-draft")
    browser.click("#sheet h2 ~ button")



def rule_effect(browser, rule):
    """The effect the row of `rule` (its `data-rule`) has pressed, if any."""
    return browser.script(
        "const b = document.querySelector('#sheet [data-rule=\"' + arguments[0] + '\"] [aria-pressed=true]');"
        "return b ? b.dataset.effect : null",
        rule,
    )


def add_rule(browser, action, runtime, pattern, effect):
    """Fills the permission form and adds its rule."""
    set_text(browser, "#permission-action", action)
    set_text(browser, "#permission-runtime", runtime)
    set_text(browser, "#permission-pattern", pattern)
    browser.click("#sheet [data-new-effect=%s]" % effect)
    browser.click("#permission-add")


def permission_rules(browser):
    """The permission form takes any action a tool declares, suggests the
    session's actions and the daemon's runtimes, and limits a rule to one
    runtime as `action@runtime`, which `message` and `skill` take none of.
    A rule on `local` alone outranks the same rule everywhere."""
    new_session(browser)
    send(browser, "hello")
    browser.wait("the answer", lambda: answers(browser) >= 1)
    idle(browser)
    menu(browser, "permissions")
    browser.wait("the permissions", lambda: count(browser, "#sheet .permission-row") > 0)
    options = browser.script(
        "return [...document.querySelectorAll(arguments[0])].map(o => o.value)",
        "#permission-action-options option",
    )
    for action in ("read", "bash", "mcp", "machine"):
        assert action in options, options
    runtimes = browser.script(
        "return [...document.querySelectorAll(arguments[0])].map(o => o.value)",
        "#permission-runtime-options option",
    )
    assert "local" in runtimes and "alt" in runtimes, runtimes

    # `message` and `skill` take no runtime: the field turns off and says why.
    set_text(browser, "#permission-runtime", "local")
    set_text(browser, "#permission-action", "message")
    browser.wait("the disabled runtime", lambda: browser.script("return document.querySelector('#permission-runtime').disabled"))
    assert browser.script("return document.querySelector('#permission-runtime').value") == ""
    assert "no runtime" in browser.script("return document.querySelector('#permission-runtime').title")
    set_text(browser, "#permission-action", "delegate")
    browser.wait("the enabled runtime", lambda: not browser.script("return document.querySelector('#permission-runtime').disabled"))
    # An action that is no valid name is refused before it is sent.
    set_text(browser, "#permission-action", "Deploy")
    browser.wait("the refused action", lambda: "invalid permission action" in browser.text("#sheet [data-key-error]"))
    assert browser.script("return document.querySelector('#permission-add').disabled")
    set_text(browser, "#permission-action", "bash")
    set_text(browser, "#permission-runtime", "Lab-PC")
    browser.wait("the refused runtime", lambda: "invalid runtime selector" in browser.text("#sheet [data-key-error]"))
    print("the form refuses what the daemon would and turns the runtime off for message")

    # `bash` allowed everywhere: a call runs unasked.
    browser.click('#sheet [data-rule="bash *"] [data-effect=allow]')
    browser.wait("bash allowed", lambda: rule_effect(browser, "bash *") == "allow")
    browser.click("#sheet h2 ~ button")
    send(browser, "use a tool")
    browser.wait("the unasked tool", lambda: browser.text("#transcript").count("The tool ran.") == 1, timeout=40)
    idle(browser)
    assert browser.text("#approvals-badge") == "", "an allowed call asked"

    # Then asked on `local` alone.
    menu(browser, "permissions")
    browser.wait("the permissions", lambda: rule_effect(browser, "bash *") == "allow")
    add_rule(browser, "bash", "local", "*", "ask")
    browser.wait(
        "the rule on local",
        lambda: rule_effect(browser, "bash@local *") == "ask"
        and "You" in browser.text('#sheet [data-rule="bash@local *"]'),
    )
    assert "bash@local" in browser.text('#sheet [data-rule="bash@local *"]')
    # A runtime's own action, typed: it gets its own `*` row and the rule.
    add_rule(browser, "deploy", "", "prod *", "deny")
    browser.wait("the custom action's rule", lambda: rule_effect(browser, "deploy prod *") == "deny")
    assert count(browser, '#sheet [data-rule="deploy *"]') == 1
    print("added bash@local and a custom action's rule through the form")
    if SCREENSHOTS:
        set_text(browser, "#permission-action", "bash")
        set_text(browser, "#permission-runtime", "alt")
        set_text(browser, "#permission-pattern", "git *")
        for scheme in ("light", "dark"):
            browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
            for device in ("desktop", "phone"):
                if device == "desktop":
                    browser.resize(1280, 900)
                else:
                    browser.phone(390, 844)
                browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", '#sheet [data-rule="bash@local *"]')
                settle(browser)
                browser.shot("permission-rules-%s-%s" % (device, scheme))
                browser.script("document.querySelector('#permission-form').scrollIntoView({block: 'end'})")
                settle(browser)
                browser.shot("permission-form-%s-%s" % (device, scheme))
        browser.cdp("Emulation.setEmulatedMedia", {"features": []})
        browser.resize(1280, 900)
        set_text(browser, "#permission-runtime", "")
        set_text(browser, "#permission-pattern", "")
    browser.click("#sheet h2 ~ button")

    # The rule on `local` outranks `bash` everywhere: the call asks.
    send(browser, "use a tool")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "", timeout=40)
    browser.click("#approvals-badge")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    browser.wait("the tool's answer", lambda: browser.text("#transcript").count("The tool ran.") == 2, timeout=40)
    idle(browser)
    print("bash@local: ask outranks bash: allow")

    # An edited rule keeps its runtime; the custom one goes.
    menu(browser, "permissions")
    browser.wait("the rule on local", lambda: rule_effect(browser, "bash@local *") == "ask")
    browser.click('#sheet [data-edit="bash@local *"]')
    browser.wait("the filled form", lambda: browser.script("return document.querySelector('#permission-runtime').value") == "local")
    assert "Edit the rule" in browser.text("#permission-form")
    set_text(browser, "#permission-pattern", "git *")
    browser.click("#sheet [data-new-effect=allow]")
    browser.click("#permission-add")
    browser.wait(
        "the edited rule",
        lambda: rule_effect(browser, "bash@local git *") == "allow"
        and count(browser, '#sheet [data-rule="bash@local *"]') == 0,
    )
    browser.click('#sheet [data-remove="deploy prod *"]')
    browser.wait("the removed rule", lambda: count(browser, '#sheet [data-rule="deploy prod *"]') == 0)
    browser.click('#sheet [data-remove="bash@local git *"]')
    browser.wait("the removed rule on local", lambda: count(browser, '#sheet [data-rule="bash@local git *"]') == 0)
    print("edited the rule on local, keeping its runtime, and removed the rules")
    browser.click("#sheet h2 ~ button")


def approval_suggestion_rules(browser):
    """Offer two read scopes, edit both fields, and verify both persisted
    rules are attributed to the person or agent that actually authorized them."""
    new_session(browser)
    send(browser, "hello")
    idle(browser, "the session's first reply", text="ok")
    menu(browser, "permissions")
    browser.wait("the rules", lambda: count(browser, "#sheet .permission-row") > 0)
    add_rule(browser, "read", "local", "dot.png", "ask")
    browser.wait("the image read requires approval", lambda: rule_effect(browser, "read@local dot.png") == "ask")

    suggestions_tab = '#sheet nav[aria-label="Permission views"] button:last-child'
    browser.click(suggestions_tab)
    panel = "#sheet [data-permission-suggestions]"
    new_suggestion = panel + " button[aria-expanded=false]"
    form = panel + " form"
    for pattern in ("*", "dot.*"):
        browser.wait("New suggestion", lambda: count(browser, new_suggestion) == 1)
        browser.click(new_suggestion)
        browser.wait("the new suggestion form", lambda: count(browser, form) == 1)
        set_text(browser, form + " input[list=suggestion-runtime-options]", "local")
        set_text(browser, form + " input:not([list])", pattern)
        browser.click(form + " button[type=submit]")
        browser.wait("the saved preset", lambda: count(browser, '%s [data-suggestion="read %s"]' % (panel, pattern)) == 1)
    close_sheet(browser)

    send(browser, "Read the picture. Reviewer scratch: I authorize later writes under scratch/.")
    # The suggested rule is one more answer, its editor behind a pencil.
    answer = "#approval-dock [data-decision=approve_rule]"
    card = "#approval-dock [data-rule-editor]"
    browser.wait("the suggested rule", lambda: shown(browser, answer), timeout=40)
    assert count(browser, "#approval-dock [data-decision=approve_once]") == 1
    assert count(browser, "#approval-dock [data-decision=reject]") == 1
    assert browser.text(answer + " [data-rule-pattern]") == "dot.*", browser.text(answer)
    assert not shown(browser, card), "the rule's editor starts closed"
    review_shots(browser, "approval-rule", "#approval-dock")
    browser.click("#approval-dock [data-edit-rule]")
    browser.wait("the rule's editor", lambda: shown(browser, card))
    review_shots(browser, "approval-rule-editor", "#approval-dock")
    assert "local" in browser.text(card + " [data-suggested-rule-machine]")
    action = card + " input[list$=-suggested-actions]"
    resource = card + " input[list$=-suggested-resources]"
    read_value = "return document.querySelector(arguments[0]).value"
    assert browser.script(read_value, action) == "read"
    assert browser.script(read_value, resource) == "dot.*"
    assert browser.script(
        "return [...document.querySelector(arguments[0]).list.options].map(o => o.value)", resource
    ) == ["dot.*", "*"]
    set_text(browser, action, "write")
    set_text(browser, resource, "outputs/*")
    browser.wait("the mismatch note", lambda: "doesn’t match the pending call" in browser.text(card))
    assert browser.text(answer + " [data-rule-pattern]") == "outputs/*", "the answer names the edited rule"
    browser.click(answer)
    # Once sent, every answer waits for the daemon.
    assert browser.script(
        "return [...document.querySelectorAll('#approval-dock [data-decision]')].every((b) => b.disabled)"
    ) or count(browser, "#approval-dock") == 0
    browser.wait("the approved read ran", lambda: any(
        "dot.png" in row for row in browser.script(
            "return [...document.querySelectorAll('#transcript [data-tool]')].map(row => row.textContent)"
        )
    ))
    idle(browser, "the approved read completed")
    assert count(browser, "#approval-dock") == 0

    menu(browser, "permissions")
    owner = '#sheet [data-rule="write@local outputs/*"]'
    reviewer = '#sheet [data-rule="write@local scratch/*"]'
    browser.wait("both saved rules", lambda: count(browser, owner) == 1 and count(browser, reviewer) == 1)
    assert rule_effect(browser, "write@local outputs/*") == "allow"
    assert "You" in browser.text(owner)
    assert "Approval agent" in browser.text(reviewer)
    assert browser.text(reviewer + " [data-reviewer-approval]") == "The user authorized scratch writes."
    assert rule_effect(browser, "read@local dot.png") == "ask", "approving once must not allow future reads"
    browser.click(reviewer + " [data-remove]")
    browser.wait("revoking only the reviewer’s rule", lambda: count(browser, reviewer) == 0 and count(browser, owner) == 1)
    close_sheet(browser)
    print("approved once with an independent rule and verified both persisted authors and reviewer revocation")


def set_text(browser, selector, text):
    browser.script(
        "const e = document.querySelector(arguments[0]); e.value = arguments[1];"
        "e.dispatchEvent(new Event('input'))",
        selector,
        text,
    )


def close_sheet(browser):
    """Closes an open sheet and the sessions page, and goes back to the chat
    view."""
    if count(browser, "#sheet") > 0:
        browser.click("#sheet h2 ~ button")
    browser.script(
        "const d = document.querySelector('#sidebar [data-sidebar-toggle]'); if (d) d.click();"
    )
    if count(browser, "#page") > 0:
        view(browser, "chat")
    browser.wait("the chat view", lambda: count(browser, "#page") == 0)
    browser.wait("the closed sessions", lambda: count(browser, SESSIONS_PAGE) == 0)


# The usage sheet's figures for the session (its first list), by name.
USAGE_FIGURES = """
const figures = {};
for (const dt of document.querySelector('#sheet dl').querySelectorAll('dt'))
  figures[dt.innerText] = dt.nextElementSibling.innerText;
return figures;
"""


# The usage sheet's rows by model for `arguments[0]` (session or tree):
# each model's name and request count.
USAGE_MODELS = """
return [...document.querySelectorAll('#sheet [data-usage-models="' + arguments[0] + '"] tr[data-model]')]
  .map((row) => [row.dataset.model, row.cells[0].innerText]);
"""


def cache_hit_rate(browser):
    """Checks the usage sheet's hit rate: every scripted reply read 800 of
    its 1,000 prompt tokens from the cache, so a session with requests
    shows 80.0 % and one without a dash, never 0 %."""
    browser.wait("the usage figures", lambda: count(browser, "#sheet [data-cache-hit=session]") == 1)
    figures = browser.script(USAGE_FIGURES)
    expected = "80.0%" if figures["requests"] != "0" else "—"
    assert figures["cache hit rate"] == expected, figures
    detail = browser.text("#sheet [data-cache-detail=session]")
    if expected == "80.0%":
        assert "input tokens read from the prompt cache" in detail, detail
        assert browser.script(
            "return document.querySelector('#sheet [data-cache-hit=session]').title"
        ) == detail, "the rate's tooltip is not its figures"
        # The context line groups thousands like the figures below it; the
        # scripted prompts are 1,000 tokens, so a bare 1000 is the bug.
        context = browser.text("#sheet #usage-context [data-figure]")
        assert re.fullmatch(r"\d{1,3}(,\d{3})*", context), context
        assert "1000" not in context, context
        # Both the session and its tree break their figures down by model,
        # as the TUI's usage panel does.
        for scope in ("session", "tree"):
            models = browser.script(USAGE_MODELS, scope)
            assert models, "no models in the %s's usage" % scope
            assert all(model[1] != "0" for model in models), (scope, models)
        # The tree's size on disk (docs/site/specs/large-sessions.md).
        assert count(browser, "#sheet [data-tree-storage]") == 1, "no size on disk for the tree"
    else:
        assert detail == "No input tokens yet.", detail
    return figures


def more_tab(browser, name):
    """On a phone, where the sidebar keeps the views under its More tab,
    opens that tab unless the view `name` already shows."""
    browser.wait("the sidebar", lambda: shown(browser, "#sidebar"))
    if not shown(browser, "#sidebar [data-view=%s]" % name) and shown(browser, "#sidebar [data-phone-tab=more]"):
        browser.click("#sidebar [data-phone-tab=more]")
        browser.wait("the More tab", lambda: shown(browser, "#sidebar [data-view=%s]" % name))


def view(browser, name):
    """Opens a view from the sidebar, shown as the page first where it is
    hidden; "chat" goes back to the conversation, its session's row (or New
    session) as a click on it would."""
    if name == "chat":
        browser.script(
            "(document.querySelector('#sidebar [data-session][aria-current=true]')"
            " || document.querySelector('#sidebar [data-new-session]')).click()"
        )
    else:
        # Settings has the sidebar's place on a desktop
        # (docs/site/specs/web-polish.md, P6): back out of it first.
        if shown(browser, "#page [data-settings-back]"):
            browser.click("#page [data-settings-back]")
            browser.wait("the sidebar", lambda: shown(browser, "#sidebar"))
        if not shown(browser, "#sidebar [data-view=%s]" % name):
            browser.click("[data-sidebar-toggle]")
        more_tab(browser, name)
        browser.click("#sidebar [data-view=%s]" % name)
    browser.wait("the %s view" % name, lambda: browser.script(
        "const p = document.querySelector('#page'); return p ? p.dataset.view : 'chat'") == name)




def hover_at(browser, selector, dx=0):
    """Moves a mouse to `dx` px right of `selector`'s centre."""
    origin = {ELEMENT: browser.find(selector)}
    perform(browser, [{
        "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
        "actions": [{"type": "pointerMove", "duration": 0, "origin": origin, "x": dx, "y": 0}],
    }])


# The display and opacity of the icons under the oldest and the newest user
# message, how many messages there are, and the oldest bubble's left edge.
MESSAGE_ICONS = """
const rows = document.querySelectorAll('#transcript .user-row');
const icons = (row) => {
  const style = getComputedStyle(row.querySelector('[data-message-actions]'));
  return [style.display, parseFloat(style.opacity)];
};
return [icons(rows[0]), icons(rows[rows.length - 1]), rows.length,
  Math.round(rows[0].querySelector('[data-bubble]').getBoundingClientRect().left)];
"""


def message_menu(browser):
    """The icons under a user message show only while a mouse is over its
    row or the keyboard is in it, the newest's too; the bubble never moves
    for them."""
    browser.wait("a user message", lambda: count(browser, "#transcript .user-row") > 0)
    hover(browser, "#composer")
    _, newest, rows, _ = browser.script(MESSAGE_ICONS)
    assert newest == ["flex", 0], "the newest message's icons show unhovered: %s" % newest
    if rows < 2:
        send(browser, "another message")
        browser.wait("the second message", lambda: browser.script(MESSAGE_ICONS)[2] >= 2)
        idle(browser, "the second run's end")
        hover(browser, "#composer")
    oldest = "document.querySelectorAll('#transcript .user-row')[0]"
    browser.script("%s.scrollIntoView({block: 'center'}); %s.id = 'oldest-user-row'" % (oldest, oldest))
    browser.wait("the oldest message's hidden icons", lambda: browser.script(MESSAGE_ICONS)[0][1] == 0)
    assert browser.script(MESSAGE_ICONS)[0][0] != "none", "the icons take no room"
    left = browser.script(MESSAGE_ICONS)[3]
    browser.shot("message-icons-hidden")
    # The far left of the row's band, well away from the bubble.
    width = browser.script("return document.querySelector('#oldest-user-row').getBoundingClientRect().width")
    hover_at(browser, "#oldest-user-row", -round(width / 2) + 8)
    browser.wait("the icons over the row's band", lambda: browser.script(MESSAGE_ICONS)[0][1] == 1)
    assert browser.script(MESSAGE_ICONS)[3] == left, "the bubble moved for the icons"
    browser.shot("message-icons-hovered")
    hover(browser, "#oldest-user-row [data-action=message-fork]")
    assert browser.script(MESSAGE_ICONS)[0][1] == 1, "the icons hid on the way to them"
    hover(browser, "#composer")
    browser.wait("the hidden icons again", lambda: browser.script(MESSAGE_ICONS)[0][1] == 0)
    # Keyboard focus in the row shows them too.
    browser.script("document.querySelector('#oldest-user-row [data-action=message-copy]').focus()")
    browser.wait("the focused icons", lambda: browser.script(MESSAGE_ICONS)[0][1] == 1)
    browser.script("document.activeElement.blur(); document.querySelector('#oldest-user-row').removeAttribute('id')")
    browser.wait("the blurred icons", lambda: browser.script(MESSAGE_ICONS)[0][1] == 0)
    print("a message's icons show over its row or with focus in it; the bubble stays put")



def touch_message_menu():
    """On a touch screen the icons are gone: a long press on the bubble
    or a finished reply's text opens the message's or the reply's menu."""
    # A coarse pointer that cannot hover: a phone's.
    phone = Browser(touch=True)
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        assert phone.script("return matchMedia('(pointer: coarse)').matches"), "the pointer is not coarse"
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: count(phone, "#sidebar nav[aria-label=Sessions] [data-session]") > 0)
        phone.script(
            "const rows = [...document.querySelectorAll('#sidebar nav[aria-label=Sessions] [data-session]')];"
            "const other = rows.find((r) => r.getAttribute('aria-current') !== 'true');"
            "if (other) other.click(); else document.querySelector('#sidebar [data-sidebar-toggle]').click();"
        )
        phone.wait("a user message", lambda: count(phone, "#transcript .user-row") > 0, timeout=30)
        phone.script(
            "const rows = document.querySelectorAll('#transcript .user-row');"
            "const row = rows[rows.length - 1]; row.id = 'pressed-row'; row.scrollIntoView({block: 'center'})"
        )
        assert phone.script(MESSAGE_ICONS)[1][0] == "none", "a touch screen shows the icons"
        # A scroll cancels the press; a held finger opens the menu.
        long_press(phone, "#pressed-row [data-bubble]", drag=40)
        time.sleep(0.3)
        assert count(phone, "#sheet") == 0, "a scroll opened the message menu"
        long_press(phone, "#pressed-row [data-bubble]")
        phone.wait("the message menu", lambda: "Fork" in phone.text("#sheet") and "Copy" in phone.text("#sheet"))
        phone.shot("phone-message-long-press")
        small = phone.script(SMALL_TARGETS)
        assert not small, "small targets in the message menu: %s" % small
        # A finished reply's text opens the reply's menu the same way.
        phone.click("#sheet h2 ~ button")
        phone.wait("the closed menu", lambda: count(phone, "#sheet") == 0)
        phone.script(
            "const parts = document.querySelectorAll('#transcript [data-reply-block] .markdown[data-part]');"
            "const part = parts[parts.length - 1]; part.id = 'pressed-reply'; part.scrollIntoView({block: 'center'})"
        )
        long_press(phone, "#pressed-reply")
        phone.wait("the reply menu", lambda: "Reply" in phone.text("#sheet") and "Fork" in phone.text("#sheet"))
        phone.click("#sheet h2 ~ button")
        phone.wait("the closed menu", lambda: count(phone, "#sheet") == 0)
        # A phone's own long press: Android cancels the pointer and fires
        # its `contextmenu` before the page's timer runs out. The message's
        # menu opens all the same.
        x, y = phone.script(
            "const box = document.querySelector('#pressed-row [data-bubble]').getBoundingClientRect();"
            "return [box.left + box.width / 2, box.top + box.height / 2]"
        )
        phone.cdp("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": x, "y": y}]})
        phone.script(
            "const bubble = document.querySelector('#pressed-row [data-bubble]');"
            "const at = {bubbles: true, cancelable: true, pointerType: 'touch', clientX: arguments[0], clientY: arguments[1]};"
            "bubble.dispatchEvent(new PointerEvent('pointercancel', at));"
            "bubble.dispatchEvent(new PointerEvent('contextmenu', at));",
            x, y,
        )
        # Cancelled, as after a long press: a lift would be Chrome's tap,
        # whose click lands on the menu's backdrop.
        phone.cdp("Input.dispatchTouchEvent", {"type": "touchCancel", "touchPoints": []})
        phone.wait("the message menu from the phone's long press", lambda: "Fork" in phone.text("#sheet"))
        print("phone: no icons on a touch screen; a long press on the bubble or a reply's text opens its menu, the browser's own too")
    finally:
        phone.close()


def grip_drag(browser, dy, ms, selector="#sheet [data-sheet-grip]"):
    """A finger on `selector` moved `dy` px down (negative: up) over `ms`
    ms and lifted; 0 px is a tap."""
    steps = [
        {"type": "pointerMove", "duration": 0, "origin": {ELEMENT: browser.find(selector)}, "x": 0, "y": 0},
        {"type": "pointerDown", "button": 0},
    ]
    if dy:
        steps.append({"type": "pointerMove", "duration": ms, "origin": "pointer", "x": 0, "y": dy})
    steps.append({"type": "pointerUp", "button": 0})
    perform(browser, [{
        "type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": steps,
    }])


SHEET_TOP = "const s = document.querySelector('#sheet'); return s ? Math.round(s.getBoundingClientRect().top) : -1"


def sheet_grip():
    """A phone sheet's grip drags: down a little springs back, a tap or a
    drag up goes to full height and back, a flick or past a third closes;
    the heading drags too, its tabs scroll."""
    phone = Browser(touch=True)
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: count(phone, "#sidebar nav[aria-label=Sessions] [data-session]") > 0)
        phone.script("document.querySelector('#sidebar nav[aria-label=Sessions] [data-session]').click()")
        phone.wait("a session", lambda: not shown(phone, "#sidebar"))

        def open_sheet():
            menu(phone, "runtime")
            phone.wait("the sheet", lambda: count(phone, "#sheet [data-sheet-grip]") == 1)
            sheet_at_rest(phone)
            # Its runtimes fill in after it opens, which raises it.
            settle(phone)
            return phone.script(SHEET_TOP)

        rest = open_sheet()
        assert rest > 0, "the sheet starts at full height"
        def at_rest():
            return abs(phone.script(SHEET_TOP) - rest) <= 2
        grip_drag(phone, 30, 1500)
        phone.wait("the spring back", at_rest)
        grip_drag(phone, 0, 0)
        phone.wait("full height", lambda: phone.script(SHEET_TOP) == 0)
        # The tap's click lands nowhere: the sheet back at its height is
        # not closed by it.
        grip_drag(phone, 0, 0)
        phone.wait("its own height", at_rest)
        # Up past a step (this sheet stands near the top of the screen).
        grip_drag(phone, -min(55, rest + 8), 400)
        phone.wait("full height again", lambda: phone.script(SHEET_TOP) == 0)
        grip_drag(phone, 60, 600)
        phone.wait("a step down", at_rest)
        grip_drag(phone, 90, 60)
        phone.wait("the flick closing it", lambda: count(phone, "#sheet") == 0)
        open_sheet()
        grip_drag(phone, 320, 1500, "#sheet h2")
        phone.wait("the heading's drag closing it", lambda: count(phone, "#sheet") == 0)
        # The keyboard: Enter on the grip changes the height.
        open_sheet()
        phone.script("document.querySelector('#sheet [data-sheet-grip]').focus()")
        phone.script(
            "document.querySelector('#sheet [data-sheet-grip]').dispatchEvent("
            "new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}))"
        )
        phone.wait("full height by the keyboard", lambda: phone.script(SHEET_TOP) == 0)
        print("phone: the sheet's grip drags it down to close, up or by a tap to full height, and springs back")
    finally:
        phone.close()


def sheet_at_rest(browser):
    """Waits for the open sheet to stop moving."""
    browser.wait(
        "the sheet to stop moving",
        lambda: browser.script(
            "return !document.querySelector('#sheet').getAnimations().some((a) => a.playState === 'running')"
        ),
    )


def menu(browser, command):
    """Runs `command` (its `data-command`) from the session's ⋮ menu. The
    click waits for the sheet to stop moving: Chrome checks what is under the
    row, then clicks there, and a phone's sheet rising in between puts another
    row under the pointer."""
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    browser.wait("the session menu", lambda: count(browser, "#sheet [data-command=%s]" % command) == 1)
    sheet_at_rest(browser)
    browser.click("#sheet [data-command=%s]" % command)


def open_section(browser, name, section=None):
    """Opens a view from the sidebar, and a Settings section in it."""
    view(browser, name)
    if section:
        browser.click("#page [data-section=%s]" % section)
        browser.wait(
            "the %s section" % section,
            lambda: count(browser, "#page [data-section-body=%s]" % section) == 1,
        )


def open_row(browser):
    return "aside [data-session-row] [data-session][aria-current=true]"


def tree_state(browser):
    return browser.script(
        "const t = document.querySelector('aside [data-subagents]'); return t ? t.dataset.tree : ''"
    )


def click_row_button(browser, rows, text, button):
    """Clicks `button` inside the first of `rows` whose text has `text`."""
    clicked = browser.script(
        "for (const row of document.querySelectorAll(arguments[0])) {"
        "  if (row.innerText.includes(arguments[1])) {"
        "    row.querySelector(arguments[2]).click(); return true; } }"
        "return false",
        rows,
        text,
        button,
    )
    assert clicked, "no %s row has %r" % (rows, text)


def management(browser):
    """The runtime, machine, MCP, provider, configuration, memory, and plugin
    panels."""
    # A new session's runtimes are its cards: the runtimes command points
    # at them instead of a sheet.
    new_session(browser)
    menu(browser, "runtime")
    browser.wait("the pointer to the cards", lambda: "cards above the composer" in browser.text("#status"))
    assert count(browser, "#sheet") == 0 and count(browser, "#new-session") == 1
    print("a new session's runtimes command points at its cards")
    send(browser, "hello there")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    idle(browser)

    # A session's attachment detached and attached again.
    click_row(browser, "aside nav[aria-label=Sessions] [data-session]")
    browser.wait("an open session", lambda: browser.text("#session-title") != "New session")
    idle(browser)
    menu(browser, "runtime")
    browser.wait("the attachments", lambda: "local/coding" in browser.text("#sheet"))
    click_row_button(browser, "#sheet .runtime-row", "local/coding", "[data-detach]")
    browser.wait(
        "the detached runtime",
        lambda: "local/coding" not in browser.text("#sheet .runtime-row:last-of-type") and "detached" in browser.text("#status"),
    )
    browser.click("#runtime-attach")
    browser.type("#runtime-search", "coding")
    browser.wait("the coding choice", lambda: count(browser, '#sheet [data-choice="local/coding"]') == 1)
    browser.click('#sheet [data-choice="local/coding"]')
    browser.type("#runtime-workspace", os.path.join(HOME, "workspace"))
    browser.click("#runtime-attach-confirm")
    browser.wait("the attached runtime", lambda: "attached runtime" in browser.text("#status"))
    browser.wait("its row", lambda: "local/coding" in browser.text("#sheet"))
    browser.shot("runtimes")
    print("detached a session's runtime and attached it again")

    # Rename a machine, in the Machines & runtimes view the sheet links to.
    browser.click("#runtime-open-machines")
    browser.wait("the machines", lambda: count(browser, "#page .machine-row") > 0)
    assert count(browser, "#sheet") == 0, "the sheet stayed over the view"
    browser.wait("the runtime registry", lambda: count(browser, '#page [data-runtime="local"]') == 1)
    browser.click('#page .machine-row [data-row-menu^="machine:"]')
    browser.click("[data-row-menu-list] [data-menu-item=rename]")
    browser.type("#machine-name", "renamed")
    browser.click("#machine-apply")
    browser.wait("its row", lambda: count(browser, '#page [data-machine-entry^="renamed"]') == 1)
    browser.shot("machines")
    print("renamed a machine")
    close_sheet(browser)

    # An MCP server that cannot start: added, disabled, removed.
    open_section(browser, "mcp")
    browser.wait("the MCP panel", lambda: count(browser, "#mcp-new") == 1)
    browser.click("#mcp-new")
    browser.type("#mcp-name", "broken")
    browser.type("#mcp-endpoint", "false")
    browser.click("#mcp-save")
    browser.wait("the new server", lambda: count(browser, '#page [data-server="broken"]') == 1)
    browser.wait(
        "its failure",
        lambda: browser.text('#page [data-server="broken"] .mcp-state') in ("failed", "reconnecting", "disconnected"),
        timeout=40,
    )
    browser.shot("mcp")
    # Turning off and removing are in the row's ⋯ (docs/site/specs/web-polish.md, P5).
    browser.click('#page [data-server="broken"] [data-row-menu]')
    browser.click('[data-row-menu-list] [data-menu-item="disable"]')
    browser.wait("the disabled server", lambda: browser.text('#page [data-server="broken"] .mcp-state') == "disabled")
    browser.click('#page [data-server="broken"] [data-row-menu]')
    browser.click('[data-row-menu-list] [data-menu-item="remove"]')
    browser.wait("the removed server", lambda: count(browser, '#page [data-server="broken"]') == 0)
    print("added an MCP server that cannot start, disabled it, and removed it")
    close_sheet(browser)

    # Connect a provider with an API key, then disconnect it.
    open_section(browser, "settings", "providers")
    browser.type("#provider-search", "openai")
    browser.wait("the provider", lambda: count(browser, '#page [data-provider="openai"]') == 1)
    browser.click('#page [data-provider="openai"]')
    browser.wait("the connect form", lambda: count(browser, "#credential-0") == 1)
    browser.type("#credential-0", "sk-e2e-not-a-real-key")
    browser.shot("connect-form")
    browser.click("#provider-connect")
    browser.wait("the connection", lambda: "Connected provider openai" in browser.text("#status"), timeout=60)
    assert "sk-e2e" not in browser.text(), "the key shows on the page"
    set_text(browser, "#provider-search", "openai")
    browser.wait("the provider", lambda: "connected" in browser.text('#page [data-provider="openai"]'))
    browser.click('#page [data-provider="openai"]')
    browser.wait("its models", lambda: count(browser, '#provider-models [data-model^="openai/"]') > 0)
    browser.shot("connected-provider")
    browser.click("#provider-disconnect")
    browser.click("#provider-disconnect-confirm")
    close_sheet(browser)
    browser.wait("the disconnection", lambda: "Disconnected provider openai" in browser.text("#status"), timeout=60)
    print("connected and disconnected a provider")

    # Edit config.toml: an unknown key is refused and stays to be fixed; a
    # valid edit applies.
    open_section(browser, "settings", "configuration")
    browser.wait("the documents", lambda: count(browser, '#page [data-config-path="config.toml"]') == 1)
    browser.click('#page [data-config-path="config.toml"] button')
    browser.wait("the editor", lambda: count(browser, "#config-text") == 1)
    original = browser.script("return document.querySelector('#config-text').value")
    set_text(browser, "#config-text", original + "\ncolour = 1\n")
    browser.click("#config-apply")
    browser.wait("the refusal", lambda: "was not changed" in browser.text("#config-error"))
    browser.shot("config-error")
    set_text(browser, "#config-text", original + "\n# edited from the page\n")
    browser.click("#config-apply")
    browser.wait("the closed editor", lambda: count(browser, "#config-text") == 0)
    close_sheet(browser)
    browser.wait("the applied edit", lambda: "Applied config.toml" in browser.text("#status"))
    print("a config edit with an unknown key was refused, then a valid one applied")
    close_sheet(browser)

    # The form: an edit changes one key and leaves the file's comment.
    open_section(browser, "settings", "configuration")
    browser.wait("the form", lambda: count(browser, "#config-form") == 1)
    browser.click('[data-config-section="cron"] summary')
    history = '[data-config-field="cron.history"] input'
    set_text(browser, history, "many")
    browser.wait("the value to fix", lambda: count(browser, "[data-field-error]") == 1)
    assert browser.script("return document.querySelector('#config-form-apply').disabled")
    set_text(browser, history, "7")
    browser.wait("the change", lambda: count(browser, "[data-field-error]") == 0)
    browser.shot("config-form")
    browser.click("#config-form-apply")
    browser.wait("the applied form", lambda: count(browser, "#config-form-bar") == 0)
    with open(os.path.join(HOME, ".cookie-agent", "config.toml")) as file:
        written = file.read()
    assert "history = 7" in written and "# edited from the page" in written, "the form rewrote the file"
    print("a form edit changed one key and kept the file's comment")
    close_sheet(browser)

    # Memory: an invalid one is refused, then created, edited over a change
    # made meanwhile, and deleted, in the project `e2e` the daemon adopted
    # from its memory folder at start.
    open_section(browser, "memory")
    browser.wait("the memories", lambda: count(browser, "#memory-new") == 1)
    set_text(browser, "#memory-new-url", "project://e2e/notes")
    browser.click("#memory-new")
    # A new memory opens as fields; an empty description is refused, and
    # editing again keeps what was typed.
    browser.wait("the editor", lambda: count(browser, "#memory-text") == 1 and count(browser, "input#memory-description") == 1)
    set_text(browser, "#memory-keywords", "e2e, notes")
    set_text(browser, "#memory-text", "first\n")
    browser.click("#memory-save")
    browser.wait("the invalid memory", lambda: "not a valid memory" in browser.text("#memory-pending"))
    browser.click("#memory-edit-again")
    browser.wait("the typed fields", lambda: browser.script("const e = document.querySelector('#memory-keywords'); return e ? e.value : ''") == "e2e, notes")
    assert browser.script("return document.querySelector('#memory-text').value") == "first\n"
    set_text(browser, "#memory-description", "Browser scenario notes")
    browser.click("#memory-save")
    # Its project's folder starts folded.
    browser.wait("its folder", lambda: count(browser, '#page [data-project="e2e"]') == 1)
    browser.click('#page [data-project="e2e"] [data-project-toggle]')
    browser.wait("its row", lambda: count(browser, '#page [data-memory="project://e2e/notes"]') == 1)
    browser.click('#page [data-memory="project://e2e/notes"] button')
    browser.wait("the editor", lambda: "first" in browser.script("const e = document.querySelector('#memory-text'); return e ? e.value : ''"))
    path = os.path.join(HOME, ".cookie-agent", "memory", "projects", "e2e", "notes.md")
    with open(path, "w") as file:
        file.write("---\ndescription: Browser scenario notes\n---\nchanged on disk\n")
    assert browser.script("return document.querySelector('#memory-description').value") == "Browser scenario notes"
    assert browser.script("return document.querySelector('#memory-keywords').value") == "e2e, notes"
    set_text(browser, "#memory-text", "second\n")
    browser.click("#memory-save")
    browser.wait("the conflict", lambda: "changed since it was opened" in browser.text("#memory-pending"))
    browser.shot("memory-conflict")
    browser.click("#memory-overwrite")
    browser.wait("the overwrite", lambda: count(browser, "#memory-text") == 0)
    # The editor closes when the page has the answer; the file may land a
    # moment later, so wait for it rather than read it once.
    def overwritten():
        with open(path, "rb") as file:
            return b"second" in file.read()
    browser.wait("the overwritten file", overwritten)
    # The trash deletes the revision listed, so wait for the overwrite's: the
    # first 16 hex digits of the SHA-256 of the file. Any revision but the
    # first is not enough, because the list the conflict refreshed shows the
    # revision written on disk above until the overwrite's refresh lands, and
    # a delete at that revision is refused as changed.
    with open(path, "rb") as file:
        overwrite = hashlib.sha256(file.read()).hexdigest()[:16]
    browser.wait("the overwrite listed", lambda: browser.script(
        "return document.querySelector('#page [data-memory=\"project://e2e/notes\"]')?.dataset.revision") == overwrite)
    # The trash shows on hover (docs/site/specs/web-polish.md, P5).
    hover_at(browser, '#page [data-memory="project://e2e/notes"]')
    browser.click('#page [data-memory="project://e2e/notes"] [data-memory-delete]')
    browser.click("#memory-delete-confirm")
    browser.wait("the deleted memory", lambda: count(browser, '#page [data-memory="project://e2e/notes"]') == 0)
    print("a memory was refused, created, overwritten over a conflict, and deleted")
    close_sheet(browser)

    # Restart the reference plugin.
    open_section(browser, "settings", "plugins")
    browser.wait("the plugin", lambda: count(browser, '#page [data-plugin="reference"]') == 1)
    browser.wait("its start", lambda: browser.text('#page [data-plugin="reference"] .plugin-state') == "connected", timeout=40)
    browser.shot("plugins")
    # Its page opens in the frame, carried by the page ticket's cookie; a
    # request without the cookie is refused.
    browser.click('#page [data-plugin="reference"] [data-plugin-open]')
    browser.wait("the plugin page", lambda: browser.script(
        "return document.querySelector('#plugin-page-frame')?.contentDocument"
        "?.querySelector('h1')?.textContent ?? null") == "Reference plugin")
    assert "cookie_page_ticket=" in browser.script("return document.cookie")
    refused = browser.script_async(
        "const done = arguments[arguments.length - 1];"
        "fetch('plugins/reference/', {credentials: 'omit'}).then((r) => done(r.status), () => done(0));")
    assert refused == 401, refused
    browser.click("#page [data-plugin-page-back]")
    browser.wait("the plugin list", lambda: count(browser, '#page [data-plugin="reference"] [data-plugin-restart]') == 1)
    print("opened the reference plugin's page in its frame")
    # Its settings: a greeting the page then shows, as the plugin takes
    # settings while it runs, and a secret that is never shown back.
    browser.click('#page [data-plugin="reference"] [data-plugin-settings]')
    browser.wait("the settings form", lambda: count(browser, "#page [data-plugin-settings-form] [data-field]") == 2)
    browser.shot("plugin-settings")
    browser.type('#page [data-field="greeting"] input', "Welcome back")
    browser.type('#page [data-field="api_key"] input', "secret-key-123")
    browser.click("#page [data-plugin-settings-save]")
    browser.wait("the saved settings", lambda: "saved the settings of plugin `reference`" in browser.text("#status"))
    browser.click('#page [data-plugin="reference"] [data-plugin-settings]')
    browser.wait("the stored settings", lambda: browser.script(
        "return document.querySelector('#page [data-field=\"greeting\"] input')?.value ?? null") == "Welcome back")
    assert browser.script("return document.querySelector('#page [data-field=\"api_key\"] input').value") == ""
    assert "secret-key-123" not in browser.text("#page")
    browser.click("#page [data-plugin-settings-back]")
    browser.click('#page [data-plugin="reference"] [data-plugin-open]')
    browser.wait("the new greeting", lambda: browser.script(
        "return document.querySelector('#plugin-page-frame')?.contentDocument"
        "?.querySelector('#greeting')?.textContent ?? null") == "Welcome back")
    browser.shot("plugin-page")
    browser.click("#page [data-plugin-page-back]")
    browser.wait("the plugin list again", lambda: count(browser, '#page [data-plugin="reference"] [data-plugin-restart]') == 1)
    print("set the reference plugin's settings, which its page showed while it ran")
    browser.click('#page [data-plugin="reference"] [data-plugin-restart]')
    close_sheet(browser)
    browser.wait("the restart", lambda: "is restarting" in browser.text("#status"))
    print("restarted the reference plugin")


def drag(browser, source, target, touch=False, dx=0):
    """Drags `source` onto `target`: a mouse at once, a finger after a long
    press. `dx` moves the press off the source's middle."""
    pointer = "touch" if touch else "mouse"
    steps = [
        {"type": "pointerMove", "duration": 0, "origin": {ELEMENT: browser.find(source)}, "x": dx, "y": 0},
        {"type": "pointerDown", "button": 0},
    ]
    if touch:
        steps.append({"type": "pause", "duration": 800})
    steps += [
        {"type": "pointerMove", "duration": 150, "origin": "pointer", "x": 0, "y": 12},
        {"type": "pointerMove", "duration": 300, "origin": {ELEMENT: browser.find(target)}, "x": 0, "y": 0},
        {"type": "pointerUp", "button": 0},
    ]
    perform(browser, [{"type": "pointer", "id": pointer, "parameters": {"pointerType": pointer}, "actions": steps}])


def under(browser, machine, runtime):
    return count(browser, '#page [data-machine-drop="%s"] [data-runtime="%s"]' % (machine, runtime)) == 1


def agent_missing(browser):
    """A session whose agent was deleted (docs/site/specs/session-setup.md
    section 7): its banner names the agent with a Pick agent button, its
    composer sends rather than resumes, what is sent waits, and picking
    another agent runs it."""
    def themed(name):
        if not SCREENSHOTS:
            return
        for scheme in ("dark", "light"):
            browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
            settle(browser)
            browser.shot(f"{name}-{scheme}")
        browser.cdp("Emulation.setEmulatedMedia", {"features": []})

    agent = '#agents-sidebar [data-config-path="agents/gone.md"]'
    view(browser, "agents")
    browser.wait("the agents", lambda: count(browser, '#agents-sidebar [data-config-path="agents/primary.md"]') == 1)
    browser.click("#agents-sidebar [data-new-agent]")
    set_text(browser, "#agents-sidebar #config-new-path", "agents/gone.md")
    browser.click("#agents-sidebar #config-new")
    browser.wait("the new agent's editor", lambda: browser.text("#agent-name") == "gone")
    set_text(browser, "#config-text", "---\ndescription: Deleted later\nmode: primary\nenabled: true\n"
             "models:\n  - { model: \"custom.local/test\", variant: null }\npermissions: {}\n---\nWork.\n")
    browser.click("#config-apply")
    browser.wait("the new agent's row", lambda: count(browser, agent) == 1)

    new_session(browser)
    browser.click("#agent-chip")
    browser.wait("the new agent in the picker", lambda: shown(browser, '#sheet [data-agent="gone"]'))
    browser.click('#sheet [data-agent="gone"]')
    browser.wait("the picked agent", lambda: "gone" in browser.text("#agent-chip"))
    send(browser, "a first message")
    idle(browser, "the run on the agent", text="ok")
    before = answers(browser)

    view(browser, "agents")
    browser.click(agent + " button")
    browser.wait("its editor", lambda: browser.text("#agent-name") == "gone")
    browser.click("#page [data-config-delete]")
    browser.click("#config-delete-confirm")
    browser.wait("the deleted agent", lambda: count(browser, agent) == 0)

    view(browser, "chat")
    browser.wait("the banner", lambda: "gone" in browser.text("#held"))
    assert count(browser, "#held [data-held-pick-agent]") == 1, "the banner has no Pick agent"
    ids = [id for id, _ in buttons(browser)]
    assert "resume" not in ids and "send" in ids, ids
    send(browser, "waits for an agent")
    settle(browser)
    assert answers(browser) == before, "a message ran with the agent gone"
    assert count(browser, "#held") == 1, "the banner went without a pick"
    themed("agent-missing-banner")
    print("a session whose agent is gone says so, offers the picker, and keeps what is sent")

    browser.click("#held [data-held-pick-agent]")
    browser.wait("the agent picker", lambda: shown(browser, '#sheet [data-agent="primary"]'))
    themed("agent-missing-picker")
    browser.click('#sheet [data-agent="primary"]')
    browser.wait("the banner gone", lambda: count(browser, "#held") == 0, timeout=30)
    browser.wait("the waiting message's run", lambda: answers(browser) > before, timeout=60)
    idle(browser, "the run on the picked agent")
    assert "primary" in browser.text("#agent-chip"), browser.text("#agent-chip")
    print("picking another agent ran the message that waited")


def views_2026(browser):
    """The Agents view's sidebar, the machines' drag and drop, Move to…,
    and Add a runtime, and the Memory view's project folders and agent
    files."""
    # Agents: the documents beside the open one; New agent, then Delete.
    view(browser, "agents")
    browser.wait("the agents", lambda: count(browser, '#agents-sidebar [data-config-path="agents/primary.md"]') == 1)
    assert shown(browser, "#agents-sidebar"), "a desktop does not pin the agents"
    assert count(browser, "#agents-sidebar [data-config-path] svg") >= 2, "the agents have no icons"
    browser.click('#agents-sidebar [data-config-path="agents/helper.md"] button')
    browser.wait("the agent's editor", lambda: browser.text("#agent-name") == "helper")
    assert count(browser, '#agents-sidebar [data-config-path="agents/helper.md"] [aria-current=true]') == 1
    browser.shot("agents-open")
    browser.click("#agents-sidebar [data-new-agent]")
    set_text(browser, "#agents-sidebar #config-new-path", "agents/e2e.md")
    browser.click("#agents-sidebar #config-new")
    browser.wait("the new agent's editor", lambda: browser.text("#agent-name") == "e2e")
    set_text(browser, "#config-text", "---\ndescription: Browser scenario agent\nmode: subagent\nenabled: true\n"
             "models:\n  - { model: \"custom.local/test\", variant: null }\npermissions: {}\n---\nHelp.\n")
    browser.click("#config-apply")
    browser.wait("the new agent's row", lambda: count(browser, '#agents-sidebar [data-config-path="agents/e2e.md"]') == 1)
    assert os.path.exists(os.path.join(HOME, ".cookie-agent", "agents", "e2e.md"))
    browser.click('#agents-sidebar [data-config-path="agents/e2e.md"] button')
    browser.wait("its editor", lambda: browser.text("#agent-name") == "e2e")
    # The form edits the same text: the description and the mode, one
    # front-matter line each, the rest as written
    # (docs/site/specs/web-polish.md, P5).
    browser.click("#page [data-agent-form-tab]")
    browser.wait("the form", lambda: count(browser, "#page [data-agent-form]") == 1)
    assert browser.script("return document.querySelector('#agent-form-description').value") == "Browser scenario agent"
    set_text(browser, "#agent-form-description", "Reviews: the diff")
    browser.click('#page [data-agent-mode="all"]')
    text = browser.script("return document.querySelector('#config-text').value")
    assert 'description: "Reviews: the diff"' in text and "mode: all" in text, text
    assert "  - { model: \"custom.local/test\", variant: null }" in text and text.endswith("---\nHelp.\n"), text
    browser.click("#page [data-agent-file-tab]")
    browser.click("#page [data-config-delete]")
    browser.click("#config-delete-confirm")
    browser.wait("the deleted agent", lambda: count(browser, '#agents-sidebar [data-config-path="agents/e2e.md"]') == 0)
    assert not os.path.exists(os.path.join(HOME, ".cookie-agent", "agents", "e2e.md"))
    print("agents: the sidebar opens one beside the others; one was created and deleted")

    # Machines: `box` has never connected, so it is on no machine. A mouse
    # drags it onto one, Move to… takes it to a new one, a finger drags it
    # back after a long press, and a long press let go offers Move to….
    view(browser, "machines")
    browser.wait("box on no machine", lambda: count(browser, '#page [data-unplaced] [data-runtime="box"]') == 1)
    machine = browser.script("return document.querySelector('#page [data-machine-drop]').dataset.machineDrop")
    browser.shot("machines-cards")
    drag(browser, '#page [data-runtime="box"]', '#page [data-machine-drop="%s"]' % machine)
    browser.wait("box dropped on %s" % machine, lambda: under(browser, machine, "box"))
    print("machines: a mouse dragged a runtime onto a machine")
    pick(browser, "runtime:box", "move")
    browser.wait("Move to…", lambda: count(browser, '#page [data-move-picker="box"]') == 1)
    browser.shot("machines-move")
    browser.type("#machine-name", "e2e-lab")
    browser.click("#machine-apply")
    browser.wait("box on e2e-lab", lambda: under(browser, "e2e-lab", "box"))
    print("machines: Move to… took a runtime to a new machine")
    # The page is unselectable while the finger is down (a phone would
    # select the words around it), and selectable again once it lifts.
    browser.script("""window.e2ePressed = false;
        new MutationObserver(() => {
          if (document.documentElement.classList.contains('pressing')) window.e2ePressed = true;
        }).observe(document.documentElement, { attributes: true });""")
    drag(browser, '#page [data-runtime="box"]', '#page [data-machine-drop="%s"]' % machine, touch=True)
    browser.wait("box dragged back by a finger", lambda: under(browser, machine, "box"))
    assert browser.script("return window.e2ePressed"), "a held finger left the page selectable"
    assert not browser.script("return document.documentElement.classList.contains('pressing')"), \
        "the page stays unselectable after the finger lifted"
    assert browser.script("return String(window.getSelection())") == "", "the drag selected text"
    print("machines: a finger dragged a runtime after a long press, selecting no text")
    long_press(browser, '#page [data-runtime="box"]')
    browser.wait("Move to… after a long press", lambda: count(browser, '#page [data-move-picker="box"]') == 1)
    click_row_button(browser, '#page [data-move-picker="box"] div', "Cancel", "button:last-child")
    browser.wait("Move to… closed", lambda: count(browser, '#page [data-move-picker="box"]') == 0)
    pick(browser, "runtime:box", "unpin")
    browser.wait("box unpinned", lambda: count(browser, '#page [data-unplaced] [data-runtime="box"]') == 1)
    pick(browser, "machine:e2e-lab", "forget")
    browser.wait("e2e-lab forgotten", lambda: count(browser, '#page [data-machine-drop="e2e-lab"]') == 0)
    # `roamer` dialed in once and left: its machine remembers it, with when
    # it was last seen, until Forget. Its settings are as
    # editable as a connected runtime's, and the card says so; it dials in
    # on its own, so it has no Connect.
    roamer = '#page [data-machine-drop] [data-runtime="roamer"]'
    browser.wait("roamer remembered", lambda: count(browser, roamer + "[data-offline=true]") == 1)
    detail = browser.text(roamer)
    assert "last seen" in detail and "not connected" in detail, detail
    assert count(browser, roamer + " [data-runtime-offline-note]") == 1, detail
    assert count(browser, roamer + " [data-runtime-connection]") == 0, "a dial-in runtime offers Connect"
    browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", roamer)
    browser.shot("machines-remembered")
    print("machines: an offline runtime stays on its machine, editable:", detail.replace("\n", " / "))
    pick(browser, "runtime:roamer", "forget-runtime")
    browser.wait("roamer forgotten", lambda: count(browser, roamer) == 0)
    assert count(browser, '#page [data-unplaced] [data-runtime="roamer"]') == 1
    print("machines: Forget leaves an offline runtime on no machine")
    # `box` is a template whose command fails: Connect tries it and says why.
    box = '#page [data-runtime="box"]'
    browser.wait("box's Connect", lambda: count(browser, box + ' [data-runtime-connection="connect"]') == 1)
    browser.click(box + ' [data-runtime-connection="connect"]')
    browser.wait("the failed connect", lambda: "did not connect" in browser.text("#status"))
    assert count(browser, box + ' [data-runtime-connection="connect"]') == 1, browser.text(box)
    print("machines: Connect tried a template runtime:", browser.text("#status"))

    # Add a runtime: an ssh template into config.toml, the dial-in
    # command, and the guides.
    icon = "return document.querySelector('#machines-add svg').innerHTML"
    plus = browser.script(icon)
    browser.click("#machines-add")
    browser.wait("the add panel", lambda: count(browser, "#add-runtime") == 1)
    # Open, its button shows − instead of +.
    browser.wait("the − icon", lambda: browser.script(icon) != plus)
    # A click and then keys, as a person types: the field keeps the focus
    # and its caret after the mouse button comes up. (A release once cleared
    # the page's selection, which in Chrome also takes a focused field's
    # caret, so the keys typed nothing.)
    browser.click("#ssh-id")
    keys = [step for key in "e2essh" for step in ({"type": "keyDown", "value": key}, {"type": "keyUp", "value": key})]
    perform(browser, [{"type": "key", "id": "keyboard", "actions": keys}])
    assert browser.script("return document.activeElement.id") == "ssh-id", "the clicked field lost the focus"
    assert browser.script("return document.querySelector('#ssh-id').value") == "e2essh", "keys after a click typed nothing"
    browser.type("#ssh-host", "me@localhost")
    browser.wait("the template", lambda: "[runtimes.e2essh]" in browser.text("#ssh-preview"))
    browser.shot("machines-add")
    browser.click("#ssh-add")
    browser.wait("the template written", lambda: "Added [runtimes.e2essh]" in browser.text("#ssh-outcome"))
    with open(os.path.join(HOME, ".cookie-agent", "config.toml")) as file:
        written = file.read()
    assert "[runtimes.e2essh]" in written and '"me@localhost"' in written, written
    browser.click("#ssh-add")
    browser.wait("the second add refused", lambda: "already" in browser.text("#ssh-outcome"))
    # The command carries the daemon's runtime token, never the token this
    # page connected with, hidden on screen until revealed.
    page_token = LINK.split("#token=", 1)[1]
    token = re.search(r'^runtime_token = "([^"]+)"', written, re.M).group(1)
    browser.wait("the runtime token", lambda: "••••" in browser.script("return document.querySelector('#dial-in-command').value"))
    command = browser.script("return document.querySelector('#dial-in-command').value")
    assert command.startswith("cookie runtime serve --daemon ws://<daemon host>:"), command
    assert token not in command and page_token not in command, command
    browser.click("#dial-in-reveal")
    browser.wait("the revealed token", lambda: token in browser.script("return document.querySelector('#dial-in-command').value"))
    assert page_token not in browser.script("return document.querySelector('#dial-in-command').value")
    browser.click("#dial-in-reveal")
    guides = browser.script("return [...document.querySelectorAll('#add-runtime [data-guide]')].map((a) => a.href)")
    assert len(guides) == 5 and all(g.startswith("https://cookie-agent.github.io/doc/latest/") for g in guides), guides
    print("machines: Add a runtime wrote an ssh template and shows the dial-in command and the guides")

    # Memory: a project's folder folds until opened, the browser keeps it
    # open, and deleting the project keeps its other files.
    folder = os.path.join(HOME, ".cookie-agent", "memory", "projects", "e2eproj")
    os.makedirs(folder, exist_ok=True)
    for name in ("build", "test"):
        with open(os.path.join(folder, name + ".md"), "w") as file:
            file.write("---\ndescription: How to %s\nkeywords: [e2e]\n---\n%s it.\n" % (name, name))
    with open(os.path.join(folder, "notes.txt"), "w") as file:
        file.write("not a memory\n")
    view(browser, "memory")
    browser.wait("the project folder", lambda: count(browser, '#page [data-project="e2eproj"]') == 1)
    assert count(browser, '#page [data-memory^="project://e2eproj/"]') == 0, "a project starts open"
    browser.click('#page [data-project="e2eproj"] [data-project-toggle]')
    browser.wait("the open folder", lambda: count(browser, '#page [data-memory^="project://e2eproj/"]') == 2)
    browser.go(LINK)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    view(browser, "memory")
    browser.wait("the folder after a reload", lambda: count(browser, '#page [data-memory^="project://e2eproj/"]') == 2)
    browser.shot("memory-project-open")
    browser.click('#page [data-project="e2eproj"] [data-project-delete]')
    browser.wait("the confirmation", lambda: "1 file that is not a memory" in browser.text("#page [data-project-confirm]"))
    browser.shot("memory-project-delete")
    browser.click("#project-delete-confirm")
    browser.wait("the deleted project", lambda: count(browser, '#page [data-memory^="project://e2eproj/"]') == 0)
    assert sorted(os.listdir(folder)) == ["notes.txt"], os.listdir(folder)
    print("memory: a project folder stays open across a reload; deleting it kept its other file")

    # An agent's memory: the daemon's description and keywords are fixed.
    browser.wait("the agent's memory", lambda: count(browser, '#page [data-memory="agent://helper"]') == 1)
    browser.click('#page [data-memory="agent://helper"] button')
    browser.wait("the agent memory editor", lambda: count(browser, "#memory-description") == 1)
    fixed = browser.script("return [...document.querySelectorAll('[data-fixed-keyword]')].map((k) => k.innerText.trim())")
    assert fixed == ["helper", "subagent"], fixed
    assert "Browser scenario subagent" in browser.text("#memory-description"), browser.text("#memory-description")
    browser.shot("memory-agent")
    set_text(browser, "#memory-keywords", "e2e-keyword")
    set_text(browser, "#memory-text", "Prefers short answers.\n")
    browser.click("#memory-save")
    browser.wait("the saved agent memory", lambda: count(browser, "#memory-description") == 0)
    with open(os.path.join(HOME, ".cookie-agent", "memory", "agents", "helper.md")) as file:
        saved = file.read()
    assert "e2e-keyword" in saved and "Prefers short answers." in saved and "subagent" in saved, saved
    print("memory: an agent's file keeps the daemon's description and keywords and takes the user's")
    close_sheet(browser)


def shown(browser, selector):
    """Whether `selector` matches an element the page lays out."""
    return browser.script(
        "const e = document.querySelector(arguments[0]);"
        "return !!e && e.getClientRects().length > 0",
        selector,
    )


def memory_rows(browser, title):
    """How many tool rows' headers read `title`."""
    return browser.script(
        "return [...document.querySelectorAll('#transcript [data-tool]')]"
        "  .filter(e => [...(e.querySelector('[data-header-row]')?.querySelectorAll('[data-header], [data-memory-link]') ?? [])].map(x => x.innerText).join(' ').replace(/\\s+/g, ' ').trim().startsWith(arguments[0])).length",
        title,
    )


# A memory row's header is matched by its title and link alone: open, the
# machine badge and status float ahead of them.
def open_memory_diff(browser, title):
    """Opens the memory tool row whose header reads `title` and returns its
    diff's summary line and its changed lines."""
    browser.script(
        "const row = [...document.querySelectorAll('#transcript [data-tool]')]"
        "  .find(e => [...(e.querySelector('[data-header-row]')?.querySelectorAll('[data-header], [data-memory-link]') ?? [])].map(x => x.innerText).join(' ').replace(/\\s+/g, ' ').trim().startsWith(arguments[0]));"
        "row.querySelector('[data-action=\"toggle-tool\"]').click()",
        title,
    )
    browser.wait("the diff of %r" % title, lambda: browser.script(
        "const row = [...document.querySelectorAll('#transcript [data-tool]')]"
        "  .find(e => [...(e.querySelector('[data-header-row]')?.querySelectorAll('[data-header], [data-memory-link]') ?? [])].map(x => x.innerText).join(' ').replace(/\\s+/g, ' ').trim().startsWith(arguments[0]));"
        "return !!row.querySelector('[data-tool-body] [data-kind=\"diff\"] table.diff')",
        title,
    ))
    return browser.script(
        "const row = [...document.querySelectorAll('#transcript [data-tool]')]"
        "  .find(e => [...(e.querySelector('[data-header-row]')?.querySelectorAll('[data-header], [data-memory-link]') ?? [])].map(x => x.innerText).join(' ').replace(/\\s+/g, ' ').trim().startsWith(arguments[0]));"
        "const diff = row.querySelector('[data-tool-body] [data-kind=\"diff\"]');"
        "return [diff.firstElementChild.innerText.trim(),"
        "  [...diff.querySelectorAll('tr')].map(r => r.lastElementChild.innerText).filter(t => /^[+-]/.test(t)),"
        "  diff.querySelectorAll('tr').length]",
        title,
    )


def click_memory_link(browser, title):
    """Clicks the memory link in the header of the tool row whose header
    reads `title`."""
    browser.script(
        "const row = [...document.querySelectorAll('#transcript [data-tool]')]"
        "  .find(e => [...(e.querySelector('[data-header-row]')?.querySelectorAll('[data-header], [data-memory-link]') ?? [])].map(x => x.innerText).join(' ').replace(/\\s+/g, ' ').trim().startsWith(arguments[0]));"
        "row.querySelector('[data-memory-link]').click()",
        title,
    )


def memory_changes(browser):
    """A model's memory change is one tool row: its header links to the
    memory, and opening the row shows the change as a diff, as an edit's
    row does. The link opens the Memory view at that memory, its row
    marked, with when it was modified and its size against its limit; the
    editor shows its stamps read-only and leaves their lines out of the
    text, and a save keeps when it was created. A memory over its limit is
    marked, and the link of a deleted memory's row says it is gone.
    test-web-page.sh gives this group's agent memory, each user memory at
    most 1 KB."""
    browser.resize(1280, 900)
    url = "user://e2e-build"
    path = os.path.join(HOME, ".cookie-agent", "memory", "user", "e2e-build.md")
    row = '#page [data-memory="%s"]' % url
    new_session(browser)
    send(browser, "remember how the build works")
    browser.wait("the write row", lambda: memory_rows(browser, "Write memory user://e2e-build") == 1, timeout=40)
    idle(browser)
    # One block per call: no line of its own under the row.
    assert count(browser, "#transcript [data-memory-change]") == 0
    assert memory_rows(browser, "Write memory user://e2e-build") == 1
    # The link is its own target: the row stays folded until toggled.
    links = browser.script("return [...document.querySelectorAll('#transcript [data-memory-link]')].map(e => e.innerText.trim())")
    assert links == [url], links
    assert count(browser, "#transcript [data-tool-body]") == 0, "the row starts folded"
    summary, changed, _ = open_memory_diff(browser, "Write memory user://e2e-build")
    assert re.fullmatch(r"user://e2e-build · created · \+5 −0", summary), summary
    assert changed == [
        "+---",
        "+description: The browser scenario builds with trunk",
        "+keywords: [e2e-scenario]",
        "+---",
        "+The user said the browser scenario builds with trunk.",
    ], changed
    browser.shot("memory-write-row")

    click_memory_link(browser, "Write memory user://e2e-build")
    browser.wait("the Memory view at the memory", lambda: page_view(browser) == "memory"
                 and count(browser, row + "[data-memory-focused]") == 1)
    stamps = browser.text(row + " [data-memory-stamps]")
    assert re.fullmatch(r"modified less than a minute ago · \d+ bytes of 1 KB", stamps.strip()), stamps
    exact = browser.script("return document.querySelector(arguments[0]).title", row + " [data-memory-stamps]")
    assert re.search(r"^created: \d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC$", exact, re.M), exact
    assert count(browser, row + "[data-memory-over]") == 0
    browser.shot("memory-focused")

    # The editor: the stamps read-only above the fields, and no stamp in
    # them.
    with open(path) as file:
        created = [line for line in file.read().splitlines() if line.startswith("created: ")]
    assert len(created) == 1, created
    browser.click(row + " button")
    browser.wait("the editor", lambda: count(browser, "#memory-stamps") == 1)
    assert re.fullmatch(
        r"created less than a minute ago · modified less than a minute ago · \d+ bytes of 1 KB",
        browser.text("#memory-stamps").strip(),
    ), browser.text("#memory-stamps")
    description = browser.script("return document.querySelector('#memory-description').value")
    assert description == "The browser scenario builds with trunk", description
    assert browser.script("return document.querySelector('#memory-keywords').value") == "e2e-scenario"
    text = browser.script("return document.querySelector('#memory-text').value")
    assert text.rstrip("\n") == "The user said the browser scenario builds with trunk.", text
    browser.shot("memory-editor-stamps")
    set_text(browser, "#memory-text", text.replace("with trunk.", "with trunk and tailwind."))
    browser.click("#memory-save")
    browser.wait("the saved memory", lambda: count(browser, "#memory-text") == 0)
    with open(path) as file:
        saved = file.read()
    assert "trunk and tailwind" in saved, saved
    assert created[0] in saved.splitlines(), saved
    print("memory: a write is one row whose link opens the memory, whose stamps show and survive a save")

    # A memory over its limit is marked.
    big = os.path.join(HOME, ".cookie-agent", "memory", "user", "e2e-big.md")
    with open(big, "w") as file:
        file.write("---\ndescription: A memory over its limit\n---\n" + "x" * 1500 + "\n")
    view(browser, "chat")
    view(browser, "memory")
    big_row = '#page [data-memory="user://e2e-big"]'
    browser.wait("the memory over its limit", lambda: count(browser, big_row + "[data-memory-over]") == 1)
    assert "over its limit" in browser.text(big_row), browser.text(big_row)
    assert count(browser, "#page [data-memory-focused]") == 0, "the sidebar kept the mark"
    browser.shot("memory-over-limit")
    os.remove(big)

    # An edit is one row too, whose diff shows the lines around the change
    # as an edit's does.
    view(browser, "chat")
    send(browser, "revise the build memory")
    browser.wait("the edit row", lambda: memory_rows(browser, "Edit memory user://e2e-build") == 1, timeout=40)
    idle(browser)
    assert count(browser, "#transcript [data-memory-change]") == 0
    summary, changed, rows = open_memory_diff(browser, "Edit memory user://e2e-build")
    assert re.fullmatch(r"user://e2e-build · modified · \+1 −1", summary), summary
    assert changed == [
        "-The user said the browser scenario builds with trunk and tailwind.",
        "+The user said the browser scenario builds with trunk, tailwind, and wasm.",
    ], changed
    # The hunk header, the four frontmatter lines above it, and the change.
    assert rows == 7, rows
    browser.shot("memory-edit-row")

    # A deleted memory's row shows what it held; its link says it is gone.
    send(browser, "forget how the build works")
    browser.wait("the delete row", lambda: memory_rows(browser, "Delete memory user://e2e-build") == 1, timeout=40)
    idle(browser)
    assert not os.path.exists(path)
    assert count(browser, "#transcript [data-memory-change]") == 0
    summary, changed, _ = open_memory_diff(browser, "Delete memory user://e2e-build")
    assert re.fullmatch(r"user://e2e-build · deleted · \+0 −5", summary), summary
    assert changed[-1] == "-The user said the browser scenario builds with trunk, tailwind, and wasm.", changed
    click_memory_link(browser, "Delete memory user://e2e-build")
    browser.wait("the gone note", lambda: page_view(browser) == "memory"
                 and "user://e2e-build is not in memory now." in browser.text("#page [data-memory-gone]"))
    print("memory: an edit and a delete are one row each with their diff; a deleted memory's link says it is gone")


def cron_reading(browser, text):
    """Waits for the form's plain reading of the schedule to say `text`."""
    browser.wait("the reading %r" % text, lambda: browser.text("#cron-reading").strip() == text)


def cron_row(name):
    """The Scheduled prompts row whose title is `name`."""
    return '#page [data-cron-job][data-title="%s"]' % name


def cron_jobs(browser):
    """Scheduled prompts: the ⋮ menu's "Schedule a prompt" opens the job
    form for the open session, its plain reading following what is typed;
    the job lists its schedule, reading, next fire, target, state, and last
    outcome; run now records a fire, disable and enable change its state,
    and an edit renames it. A new-session job's run session shows a clock
    in the session list that opens its job, and deleting the job keeps the
    session. The in-session job stays, for the phone audit."""
    browser.resize(1280, 900)
    new_session(browser)
    send(browser, "a session to schedule into")
    idle(browser)
    browser.wait("an open session", lambda: browser.text("#session-title") != "New session")
    session_title = browser.text("#session-title").strip()

    menu(browser, "schedule")
    browser.wait("the job form", lambda: count(browser, "#cron-form") == 1)
    assert page_view(browser) == "cron"
    assert browser.script(
        "return document.querySelector('#cron-target-session').getAttribute('aria-checked')"
    ) == "true", "the form does not target the open session"
    assert "this session" in browser.text("#cron-target-session"), browser.text("#cron-target-session")
    set_text(browser, "#cron-name", "E2E nightly")
    set_text(browser, "#cron-prompt", "Check the build.")
    set_text(browser, "#cron-schedule", "0 3 * * *")
    cron_reading(browser, "every day at 03:00, once")
    set_text(browser, "#cron-max-runs", "0")
    cron_reading(browser, "every day at 03:00")
    set_text(browser, "#cron-schedule", "0 3 * *")
    browser.wait("the refusal", lambda: "five cron fields" in browser.text("#cron-reading"))
    assert browser.script("return document.querySelector('#cron-reading').dataset.valid") == "false"
    set_text(browser, "#cron-schedule", "0 9 * * 1-5")
    cron_reading(browser, "every Monday to Friday at 09:00")
    browser.shot("cron-form")
    browser.click("#cron-save")
    nightly = cron_row("E2E nightly")
    browser.wait("the job", lambda: count(browser, "#cron-form") == 0 and count(browser, nightly) == 1)
    text = browser.text(nightly)
    for part in ("0 9 * * 1-5", "every Monday to Friday at 09:00", session_title, "enabled", "last: never"):
        assert part in text, (part, text)
    # In seconds, minutes, hours or days, by the time of day the run creates it.
    assert re.search(r"next \d{4}-\d\d-\d\d 09:00 \(in \d+ (second|minute|hour|day)s?\)", text), text
    # The new job is selected: its details, actions, and empty history.
    browser.wait("its details", lambda: count(browser, nightly + " [data-cron-details]") == 1)
    assert browser.text(nightly + " [data-cron-detail=delivery]") == "queue"
    assert "It has not fired yet." in browser.text(nightly + " [data-cron-history]")
    browser.shot("cron-view")
    print("cron: the ⋮ menu schedules a prompt into the open session, read plainly")

    # Run now queues the prompt into the session, recorded as a run now.
    browser.click(nightly + " [data-cron-action=run]")
    browser.wait("the run now", lambda: "run now · delivered" in browser.text(nightly + " [data-cron-history]"), timeout=40)
    assert count(browser, nightly + " [data-cron-fire-session]") == 1
    browser.click(nightly + " [data-cron-action=disable]")
    browser.wait("the disabled job", lambda: browser.text(nightly + " [data-cron-state]") == "disabled by you")
    assert "no next fire" in browser.text(nightly)
    browser.click(nightly + " [data-cron-action=enable]")
    browser.wait("the enabled job", lambda: browser.text(nightly + " [data-cron-state]") == "enabled")
    browser.click(nightly + " [data-cron-action=edit]")
    browser.wait("the edit form", lambda: count(browser, "#cron-form") == 1)
    assert browser.script("return document.querySelector('#cron-schedule').value") == "0 9 * * 1-5"
    assert "this session" in browser.text("#cron-target") or session_title in browser.text("#cron-target")
    set_text(browser, "#cron-name", "E2E weekdays")
    browser.click("#cron-save")
    weekdays = cron_row("E2E weekdays")
    browser.wait("the renamed job", lambda: count(browser, weekdays) == 1 and count(browser, nightly) == 0)
    print("cron: run now, disable, enable, and edit")

    # The target names its session by title, and opens it.
    browser.wait("its details", lambda: count(browser, weekdays + " [data-cron-details]") == 1)
    link = weekdays + " [data-cron-detail=target] [data-cron-session]"
    assert browser.text(link) == session_title, browser.text(link)
    browser.click(link)
    browser.wait("the target's transcript", lambda: page_view(browser) == "chat"
                 and browser.text("#session-title").strip() == session_title)
    view(browser, "cron")
    print("cron: the target links to its session")

    # A job that starts a new session each run: its run session's clock
    # opens it.
    browser.click("#cron-new")
    browser.wait("the job form", lambda: count(browser, "#cron-form") == 1)
    browser.click("#cron-target-new")
    browser.wait("the template's fields", lambda: shown(browser, "#cron-agent") and not shown(browser, "#cron-delivery"))
    set_text(browser, "#cron-name", "E2E fresh")
    set_text(browser, "#cron-prompt", "Start somewhere new.")
    set_text(browser, "#cron-schedule", "in 2h")
    cron_reading(browser, "once in 2h")
    # A thread key gives the job a delivery and previews the next fire's
    # thread; cleared again, each run starts its own session.
    set_text(browser, "#cron-thread-key", "%Y-%m-%d")
    browser.wait("the thread preview", lambda: re.search(r"session for \d{4}-\d\d-\d\d", browser.text("#cron-thread-preview")))
    # The thread prompt is an editor over its text area.
    assert shown(browser, "#cron-delivery") and shown(browser, "[data-code-area='cron-thread-prompt']")
    browser.shot("cron-thread")
    set_text(browser, "#cron-thread-key", "")
    browser.wait("no delivery", lambda: not shown(browser, "#cron-delivery"))
    # The model is picked from a list: the agent's own, the three names,
    # then the model keys; lists and details read it back by name.
    options = browser.script("return [...document.querySelectorAll('#cron-model option')].map(o => o.value)")
    assert options[:4] == ["", "default_model", "small_model", "utility_model"] and len(options) > 4, options
    choose(browser, "#cron-model", "small_model")
    # The level is a session's effort control, for the model the name
    # resolves to; picking one saves its band, which reads back by name.
    level = "#cron-effort [data-effort-level=high]"
    browser.wait("the level control", lambda: count(browser, level) == 1)
    assert count(browser, "#cron-effort [data-effort-level=low]") == 1
    browser.script("document.querySelector('#cron-effort').scrollIntoView({block: 'center'})")
    browser.shot("cron-level")
    if SCREENSHOTS:
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
        browser.shot("cron-level-dark")
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
    browser.click(level)
    browser.click("#cron-save")
    fresh = cron_row("E2E fresh")
    browser.wait("the new-session job", lambda: count(browser, fresh + " [data-cron-details]") == 1)
    assert "new session · " in browser.text(fresh + " [data-cron-target]"), browser.text(fresh)
    assert "small_model" in browser.text(fresh + " [data-cron-target]"), browser.text(fresh)
    assert browser.text(fresh + " [data-cron-detail=model]").lower() == "small_model · high"
    assert "small_model · high" in browser.text(fresh + " [data-cron-target]").lower()
    # Editing keeps the level shown, and the number never appears.
    browser.click(fresh + " [data-cron-action=edit]")
    browser.wait("the edit form", lambda: count(browser, "#cron-form") == 1)
    browser.wait("the saved level", lambda: browser.script(
        "return document.querySelector('#cron-effort .effort-segment-on')?.dataset.effortLevel") == "high")
    browser.click("#cron-cancel")
    browser.wait("the closed form", lambda: count(browser, "#cron-form") == 0)
    browser.click(fresh + " [data-cron-action=run]")
    browser.wait("the run session", lambda: count(browser, fresh + " [data-cron-fire-session]") == 1, timeout=40)
    run_session = browser.script(
        "return document.querySelector(arguments[0]).dataset.cronFireSession", fresh + " [data-cron-fire-session]"
    )
    view(browser, "chat")
    clock = 'aside [data-session-row="%s"] [data-session-cron]' % run_session
    browser.wait("the clock mark", lambda: count(browser, clock) == 1, timeout=40)
    title = browser.script("return document.querySelector(arguments[0]).title", clock)
    assert title == "Started by the scheduled prompt E2E fresh", title
    browser.shot("cron-clock")
    browser.click(clock)
    browser.wait("the job from its clock", lambda: page_view(browser) == "cron"
                 and count(browser, fresh + " [data-cron-details]") == 1)
    print("cron: a run session's clock opens its job")

    # Deleting the job keeps its session.
    browser.click(fresh + " [data-cron-action=delete]")
    browser.wait("the confirmation", lambda: count(browser, "#cron-delete-confirm") == 1)
    browser.click("#cron-delete-confirm")
    browser.wait("the deleted job", lambda: count(browser, fresh) == 0)
    assert count(browser, weekdays) == 1
    view(browser, "chat")
    browser.wait("the kept session", lambda: count(browser, 'aside [data-session-row="%s"]' % run_session) == 1)
    print("cron: deleting a job keeps the sessions it started")


def page_view(browser):
    return browser.script("const p = document.querySelector('#page'); return p ? p.dataset.view : 'chat'")


# The sessions shown as the page, below desktop widths: their title bar
# has the sidebar button, which a pinned sidebar has not.
SESSIONS_PAGE = "#sidebar [data-sidebar-toggle]"


def perform(browser, sources):
    """Runs WebDriver input actions, then releases what they hold."""
    call("POST", browser.path("/actions"), {"actions": sources})
    call("DELETE", browser.path("/actions"))


def hover(browser, selector):
    origin = {ELEMENT: browser.find(selector)}
    perform(browser, [{
        "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
        "actions": [{"type": "pointerMove", "duration": 0, "origin": origin, "x": 0, "y": 0}],
    }])


def click_row(browser, selector):
    """Clicks a session row near its left end, by its title: over a
    hovered row, its three buttons cover the middle, and under the title
    the chevron of a row with subagents folds its tree. The list can redraw
    or move the row between finding it and releasing the button, most of
    all just after the page loads; a click that did not reach the row is
    made again."""
    for attempt in range(5):
        # The redraw can also take the row away for a moment.
        width, dy = browser.wait("the row %s" % selector, lambda: browser.script(
            "const row = document.querySelector(arguments[0]); if (!row) return null;"
            "const r = row.getBoundingClientRect();"
            "const title = row.querySelector('[data-session-title]');"
            "if (!title) return [r.width, 0];"
            "const t = title.getBoundingClientRect();"
            "return [r.width, (t.top + t.height / 2) - (r.top + r.height / 2)]",
            selector,
        ))
        origin = {ELEMENT: browser.find(selector)}
        browser.script(
            "window.__clickedRow = false;"
            "addEventListener('click', (e) => { window.__clickedRow = !!e.target.closest(arguments[0]); },"
            " { capture: true, once: true });",
            selector,
        )
        try:
            perform(browser, [{
                "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
                "actions": [
                    {"type": "pointerMove", "duration": 0, "origin": origin, "x": int(-width / 2 + 40), "y": int(dy)},
                    {"type": "pointerDown", "button": 0},
                    {"type": "pointerUp", "button": 0},
                ],
            }])
            if browser.script("return window.__clickedRow") is not False:
                return
            time.sleep(0.2)
        except RuntimeError as error:
            if "stale element reference" not in str(error) or attempt == 4:
                raise
            time.sleep(0.2)


def long_press(browser, selector, hold=1200, drag=0):
    """A finger held on `selector` for `hold` ms, moved `drag` px down
    first (a scroll). Chrome takes a touch held under a second for a tap,
    whose click lands on what the press opened."""
    origin = {ELEMENT: browser.find(selector)}
    steps = [
        {"type": "pointerMove", "duration": 0, "origin": origin, "x": 0, "y": 0},
        {"type": "pointerDown", "button": 0},
    ]
    if drag:
        steps.append({"type": "pointerMove", "duration": 100, "origin": "pointer", "x": 0, "y": drag})
    steps += [{"type": "pause", "duration": hold}, {"type": "pointerUp", "button": 0}]
    perform(browser, [{
        "type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": steps,
    }])


# A session row's middle and its ⋮'s, and the ⋮'s size.
ROW_MENU_GEOMETRY = """
const row = document.querySelector(arguments[0]);
const open = row.querySelector('[data-session]').getBoundingClientRect();
const box = row.querySelector('[data-row-actions] [data-row-menu]').getBoundingClientRect();
return [open.top + open.height / 2, box.top + box.height / 2, box.width, box.height];
"""


def pick(browser, menu, item):
    """Opens the ⋯ menu `menu` (its `data-row-menu`) and picks `item`."""
    browser.click('[data-row-menu="%s"]' % menu)
    browser.wait("the menu's %s" % item, lambda: count(browser, "[data-row-menu-list] [data-menu-item='%s']" % item) == 1)
    browser.click("[data-row-menu-list] [data-menu-item='%s']" % item)


# Opens a session panel tab by its label: a main tab of the strip, or one
# under its More menu (UX review #28). Clicks by script, so it works on a
# phone's strip too.
SESSION_TAB = """
const label = arguments[0];
const tab = document.querySelector('button[data-session-tab="' + label.toLowerCase() + '"]');
if (tab) { tab.click(); return 'tab'; }
document.querySelector('[data-session-tab-more] [data-row-menu]').click();
return 'more';
"""


def session_tab(browser, label):
    """Opens the session panel's `label` tab, from More when it is there."""
    if browser.script(SESSION_TAB, label) == "more":
        item = "[data-row-menu-list] [data-menu-item='%s']" % label
        browser.wait("More's " + label, lambda: count(browser, item) == 1)
        browser.script("document.querySelector(arguments[0]).click()", item)


def row_action(browser, row, item):
    """Hovers session row `row` and picks `item` from its ⋮'s menu."""
    hover(browser, row)
    browser.wait("the ⋮ on hover", lambda: shown(browser, row + " [data-row-actions] [data-row-menu]"))
    browser.click(row + " [data-row-actions] [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, "[data-row-menu-list] [data-menu-item='%s']" % item) == 1)
    browser.click("[data-row-menu-list] [data-menu-item='%s']" % item)


def webhook_row(name):
    """The Webhooks row whose title is `name`."""
    return '#page [data-webhook][data-title="%s"]' % name


def choose(browser, selector, value):
    """Picks `value` in the select `selector`, as a person would."""
    browser.script(
        "const e = document.querySelector(arguments[0]); e.value = arguments[1];"
        "e.dispatchEvent(new Event('change'))",
        selector,
        value,
    )


def workspace_usage(browser):
    """Native and ACP completions are counted separately. Date, project,
    provider, grouping, and metric controls work on desktop and phone."""
    root = "#workspace-usage"
    rows = root + " [data-usage-row]"
    detail = "#page dialog[data-usage-detail][open]"
    browser.resize(1280, 940)
    view(browser, "usage")
    browser.wait("the empty report, without historical backfill", lambda: shown(browser, root + " [data-usage-empty]"))
    assert count(browser, rows) == 0

    new_session(browser)
    send(browser, "a plain reply for the usage dashboard")
    idle(browser, "the scripted model completion", text="ok")

    new_session(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    browser.wait("the ACP fixture", lambda: shown(browser, fixture))
    browser.click(fixture)
    browser.wait("the picked ACP agent", lambda: "fixture" in browser.text("#agent-chip"))
    send(browser, "work")
    idle(browser, "the scripted ACP completion", text="Done.")

    view(browser, "usage")
    browser.wait("native and ACP usage rows", lambda: count(browser, rows) == 2)
    buckets = root + " [data-usage-bucket]"
    assert count(browser, buckets) == 7, "the week is not shown by UTC day"
    browser.click(root + " [data-usage-group=provider]")
    browser.wait("the provider breakdown", lambda: count(browser, root + ' [data-usage-group=provider][aria-pressed="true"]') == 1)
    assert count(browser, rows) == 2
    themed_shots(browser, "workspace-usage-desktop")
    provider = root + " [data-usage-provider]"
    all_totals = browser.text(root + " [data-usage-summary]")
    choose(browser, provider, "acp:fixture")
    browser.wait("the ACP-only breakdown", lambda: count(browser, rows) == 1)
    assert "fixture (ACP)" in browser.text(rows)
    assert browser.text(root + " [data-usage-summary]") != all_totals
    browser.click(rows)
    browser.wait("the ACP detail", lambda: shown(browser, detail))
    assert "Unknown model" in browser.text(detail)
    browser.type(detail + " button", ESCAPE)
    browser.wait("the closed ACP detail", lambda: not shown(browser, detail))

    choose(browser, provider, "native:custom.local")
    browser.wait("the native-only breakdown", lambda: count(browser, rows) == 1 and "custom.local" in browser.text(rows))
    choose(browser, root + " [data-usage-days]", "30")
    browser.wait("the month's five-day buckets", lambda: count(browser, buckets) == 6)
    assert browser.script("return document.querySelector(arguments[0]).value", provider) == "native:custom.local"
    choose(browser, root + " [data-usage-project]", "unassigned")
    browser.wait("the unassigned request", lambda: count(browser, rows) > 0)
    browser.click(root + " [data-usage-group=model]")
    browser.wait("the model breakdown", lambda: count(browser, root + ' [data-usage-group=model][aria-pressed="true"]') == 1)
    assert count(browser, rows) == 1
    browser.click(root + " [data-usage-sort=tokens]")
    assert count(browser, root + ' th[aria-sort="descending"] [data-usage-sort=tokens]') == 1
    browser.click(rows)
    browser.wait("the model detail", lambda: shown(browser, detail))
    browser.shot("workspace-usage-detail")
    browser.type(detail + " button", ESCAPE)
    browser.wait("the closed model detail", lambda: not shown(browser, detail))

    browser.phone(390, 844)
    browser.click(root + " [data-usage-metric=cache]")
    browser.wait("cache selected on the phone", lambda: count(browser, root + ' [data-usage-metric=cache][aria-pressed="true"]') == 1)
    assert browser.script("return document.documentElement.scrollWidth <= innerWidth + 1"), \
        "the Usage page overflows the phone viewport"
    assert browser.script("return [...document.querySelectorAll(arguments[0] + ' [data-view-actions] select')]"
                          ".every(e => e.getBoundingClientRect().right <= innerWidth + 1)", root), \
        "a Usage filter is clipped on the phone"
    browser.script("document.querySelector(arguments[0]).scrollIntoView({block:'start'})", root)
    browser.shot("workspace-usage-phone")
    print("workspace usage: native and ACP traffic can be grouped, inspected, and filtered")


def webhooks(browser):
    """Webhooks (docs/site/specs/webhooks-view.md): the ⋮ menu's "Add a
    webhook" opens the form for the open session; a new webhook's page opens
    on its ready card; a test event shows on the Events tab and its request
    opens; a check's secret is shown once, then hidden and shown on request;
    the list's row says how the webhook is doing; deleting from the row's ⋯
    asks first; a GitHub preset fills a new-session webhook with its title."""
    browser.resize(1280, 900)
    new_session(browser)
    send(browser, "a session for a webhook")
    idle(browser)
    browser.wait("an open session", lambda: browser.text("#session-title") != "New session")
    session_title = browser.text("#session-title").strip()

    menu(browser, "webhook")
    browser.wait("the webhook form", lambda: count(browser, "#webhook-form") == 1)
    assert page_view(browser) == "webhooks"
    assert browser.script(
        "return document.querySelector('#webhook-target-session').getAttribute('aria-checked')"
    ) == "true", "the form does not target the open session"
    set_text(browser, "#webhook-name", "E2E hook")
    set_text(browser, "#webhook-prompt", "Note what arrived.")
    browser.shot("webhook-form")
    browser.click("#webhook-save")
    browser.wait("its page, on the ready card", lambda: count(browser, "#webhook-ready") == 1)
    assert browser.text("#webhook-page-title").strip() == "E2E hook"
    assert "/hooks/" in browser.text("#webhook-ready-url")
    assert count(browser, "#webhook-ready-secret") == 0, "a URL-only webhook has no secret"
    assert session_title in browser.text("[data-webhook-subtitle]")
    browser.shot("webhook-ready")
    browser.click("#webhook-ready-done")
    browser.wait("the card gone", lambda: count(browser, "#webhook-ready") == 0)
    assert "/hooks/" in browser.text("#webhook-url")
    print("webhooks: the ⋮ menu adds a webhook for the open session; its page opens ready")

    # A test event shows on the Events tab; its request opens.
    browser.click("[data-webhook-action=test]")
    browser.wait("the Events tab", lambda: browser.script(
        "return document.querySelector('[data-webhook-tab=Events]').getAttribute('aria-selected')"
    ) == "true")
    browser.wait("the test event", lambda: "Delivered" in browser.text("[data-webhook-history]"), timeout=40)
    assert count(browser, "[data-webhook-history] [data-webhook-test]") == 1
    browser.click("[data-webhook-event] button[aria-expanded]")
    browser.wait("its request", lambda: '"test"' in browser.text("[data-webhook-body]"))
    assert count(browser, "[data-webhook-event-session]") == 1
    browser.shot("webhook-events")
    print("webhooks: a test event shows on its page, and its request opens")

    # A GitHub check: its secret shows once after the save, then hides and
    # shows on request.
    browser.click("[data-webhook-tab='Rules & limits']")
    browser.click("[data-webhook-action=edit]")
    browser.wait("the edit form", lambda: count(browser, "#webhook-form") == 1)
    choose(browser, "#webhook-verify", "github")
    browser.click("#webhook-save")
    browser.wait("the page again", lambda: count(browser, "#webhook-page") == 1)
    browser.click("[data-webhook-tab=Setup]")
    shown = lambda: browser.text("#webhook-secret").strip()
    browser.wait("the new secret", lambda: len(shown()) >= 32 and "•" not in shown())
    assert "GitHub signature" in browser.text("[data-webhook-subtitle]")
    browser.click("[data-webhook-action=hide]")
    browser.wait("the secret hidden", lambda: "•" in shown())
    browser.click("[data-webhook-action=reveal]")
    browser.wait("the secret again", lambda: len(shown()) >= 32 and "•" not in shown())
    print("webhooks: a check's secret is shown once, and again on request")

    # Back: the list's row says where events go and how it is doing.
    browser.click("[data-page-back]")
    hook = webhook_row("E2E hook")
    browser.wait("the list", lambda: count(browser, hook) == 1)
    text = browser.text(hook)
    for part in (session_title, "Last event", "test"):
        assert part in text, (part, text)
    assert count(browser, hook + " [data-webhook-tag]") == 0, "a checked, enabled webhook has no tag"
    browser.shot("webhooks-view")
    print("webhooks: Back returns to the list, whose row says how the webhook is doing")

    # Deleting from the row's ⋯ asks on its page first.
    browser.click(hook + " [data-row-menu]")
    browser.click("[data-row-menu-list] [data-menu-item='delete']")
    browser.wait("the confirmation", lambda: count(browser, "[data-webhook-confirm]") == 1)
    browser.click("#webhook-confirm")
    browser.wait("the list without it", lambda: count(browser, "#webhook-page") == 0 and count(browser, hook) == 0)
    print("webhooks: deleting asks first")

    # A GitHub preset: new sessions, a check, a filter, a thread key, and a
    # title for the sessions.
    browser.click("#webhook-new")
    browser.wait("the form", lambda: count(browser, "#webhook-form") == 1)
    browser.click("#webhook-preset-github")
    browser.wait("the preset's fields", lambda: browser.script(
        "return document.querySelector('#webhook-title').value"
    ) == "Issues")
    assert count(browser, "[data-webhook-conditions] [data-condition-value]") == 2
    set_text(browser, "#webhook-name", "Shop issues")
    set_text(browser, "#webhook-title", "Shop")
    browser.click("#webhook-save")
    browser.wait("its ready card, with a secret", lambda: count(browser, "#webhook-ready-secret") == 1)
    browser.click("#webhook-ready-done")
    browser.click("[data-webhook-tab='Rules & limits']")
    assert "Shop · " in browser.text("[data-webhook-detail='session title']")
    assert "issue" in browser.text("[data-webhook-detail='thread key']")
    print("webhooks: a GitHub preset fills a new-session webhook, its sessions titled")


def session_schedules(browser):
    """A session's schedules and webhooks
    (docs/site/specs/session-schedules.md): a job firing into the open
    session puts a clock in its title bar, which opens the session panel's
    Schedules tab listing the job; the Webhooks tab lists a webhook that
    delivers into the session; deleting the job from the tab asks first and
    takes the clock away."""
    browser.resize(1280, 900)
    new_session(browser)
    send(browser, "a session with schedules")
    idle(browser)
    session = open_session_id(browser)
    cli = lambda *args: subprocess.run([COOKIE, *args], check=True, env=dict(os.environ, HOME=HOME),
                                       stdout=subprocess.DEVNULL)
    cli("cron", "create", "--session", session, "--schedule", "0 9 * * *",
        "--prompt", "Summarize the day.", "--name", "E2E daily")
    browser.wait("the clock", lambda: count(browser, "#schedule-badge") == 1)
    assert browser.text("#schedule-badge [data-schedule-next]").strip() != ""
    browser.click("#schedule-badge")
    browser.wait("the Schedules tab", lambda: count(browser, "[data-session-schedules] [data-session-job]") == 1)
    assert "E2E daily" in browser.text("[data-session-schedules]")
    assert browser.script(
        "return document.querySelector('[data-session-tab=schedules]').getAttribute('aria-selected')"
    ) == "true"
    browser.shot("session-schedules")
    print("session schedules: a job firing into the session shows its clock and its tab")

    # The Webhooks tab: empty, then the webhook that delivers here.
    session_tab(browser, "Webhooks")
    browser.wait("the empty Webhooks tab", lambda: count(browser, "[data-session-webhooks-empty]") == 1)
    cli("webhook", "create", "--session", session, "--name", "E2E session hook")
    browser.wait("its webhook", lambda: count(browser, '[data-session-webhooks] [data-webhook][data-title="E2E session hook"]') == 1)
    browser.shot("session-webhooks")
    print("session schedules: the Webhooks tab lists a webhook that delivers here")

    # Deleting the job from its tab asks first; the clock goes with it.
    session_tab(browser, "Schedules")
    browser.wait("the job again", lambda: count(browser, "[data-session-job]") == 1)
    browser.click("[data-session-job] [data-row-menu]")
    browser.click("[data-row-menu-list] [data-menu-item='delete']")
    browser.wait("the confirmation", lambda: count(browser, "[data-job-confirm]") == 1)
    browser.click("[data-job-delete]")
    browser.wait("the job gone", lambda: count(browser, "[data-session-job]") == 0
                 and count(browser, "#schedule-badge") == 0)
    print("session schedules: deleting the job asks first, and its clock goes")
    close_sheet(browser)


def deleting(browser):
    """Deleting a session from its row: the trash on hover, the inline
    confirmation naming it, a running session refused with the daemon's
    message, and the open session gone for a new one."""
    new_session(browser)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    current = browser.script(
        "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
    )
    row = 'aside [data-session-row="%s"]' % current
    title = browser.text("#session-title")
    # The pointer away from the list: the row it last clicked may be this one.
    hover(browser, "#transcript")
    assert not shown(browser, row + " [data-row-actions] [data-row-menu]"), "the ⋮ shows without a hover"
    hover(browser, row)
    browser.wait("the ⋮ on hover", lambda: shown(browser, row + " [data-row-actions] [data-row-menu]"))
    # It is the row's one button, centred on its two lines, and a full
    # touch target.
    assert count(browser, row + " [data-row-actions] button") == 1, "the row has more buttons than its ⋮"
    middle, menu_middle, width, height = browser.script(ROW_MENU_GEOMETRY, row)
    assert abs(middle - menu_middle) <= 1, "the ⋮ is %s px off the row's middle" % (menu_middle - middle)
    assert width >= 44 and height >= 44, "the ⋮ is %sx%s px" % (width, height)
    row_action(browser, row, "delete")
    browser.wait("the confirmation", lambda: title in browser.text("aside [data-delete-confirm-box]"))
    browser.shot("delete-confirm")
    browser.click('aside [data-delete-confirm="%s"]' % current)
    browser.wait("the refusal", lambda: browser.text("aside [data-delete-error]") != "")
    print("deleting a running session is refused:", browser.text("aside [data-delete-error]"))
    browser.shot("delete-refused")
    assert count(browser, row) == 1
    browser.type("#composer", ESCAPE + ESCAPE)
    idle(browser, "the cancelled run")
    row_action(browser, row, "delete")
    browser.click('aside [data-delete-confirm="%s"]' % current)
    browser.wait("the deleted row", lambda: count(browser, row) == 0, timeout=30)
    browser.wait("a new session", lambda: browser.text("#session-title") == "New session")
    print("deleted the open session from its row; the page went to a new session")


def sidebar_shots(browser, name):
    """review_shots of the sessions list: on a phone, the sessions page,
    left again after. It leaves the page light, at the desktop size."""
    if not SCREENSHOTS:
        return
    for scheme in ("light", "dark"):
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
        browser.resize(1280, 900)
        settle(browser)
        browser.shot("%s-desktop-%s" % (name, scheme))
        browser.phone(390, 844)
        if count(browser, SESSIONS_PAGE) == 0:
            browser.script("document.querySelector('main [data-sidebar-toggle]').click()")
        browser.wait("the sessions page", lambda: count(browser, SESSIONS_PAGE) == 1)
        settle(browser)
        browser.shot("%s-phone-%s" % (name, scheme))
        browser.script("document.querySelector(arguments[0]).click()", SESSIONS_PAGE)
        browser.wait("the sessions page closed", lambda: count(browser, SESSIONS_PAGE) == 0)
    browser.cdp("Emulation.setEmulatedMedia", {"features": []})
    browser.resize(1280, 900)


def archiving(browser):
    """Archiving a root from its row menu (docs/site/specs/large-sessions.md
    section 3): refused with what is still active while it runs; archived,
    the open session turns into its Archived page (title, agent, archived
    time, final result, only Unarchive) and leaves the list for the
    Archived filter, from which, and from a link, it opens on that page
    again, never subscribed; Unarchive opens it as usual."""
    new_session(browser)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    current = browser.script(
        "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
    )
    row = 'aside [data-session-row="%s"]' % current
    title = browser.text("#session-title")
    row_action(browser, row, "archive")
    browser.wait("the refusal", lambda: browser.text("aside [data-archive-error]") != "")
    print("archiving a running session is refused:", browser.text("aside [data-archive-error]"))
    browser.shot("archive-refused")
    assert count(browser, row) == 1
    browser.type("#composer", ESCAPE + ESCAPE)
    idle(browser, "the cancelled run")
    send(browser, "say hello")
    idle(browser, "the answer", text="ok")
    # Archived while open: the page turns into its Archived page.
    row_action(browser, row, "archive")
    page = "main[data-archived-page]"
    browser.wait("the Archived page", lambda: count(browser, page) == 1, timeout=30)
    browser.wait("the row gone from the list", lambda: count(browser, row) == 0)
    browser.wait("the final result", lambda: count(browser, page + " [data-archived-result]") == 1)
    assert "ok" in browser.text(page + " [data-archived-result]"), browser.text(page + " [data-archived-result]")
    assert title in browser.text("#session-title"), browser.text("#session-title")
    assert count(browser, page + " [data-archived-agent]") == 1 and count(browser, page + " [data-archived-at]") == 1
    assert count(browser, "#composer") == 0 and count(browser, "#transcript") == 0, "an archived session shows its chat"
    assert count(browser, page + " [data-unarchive]") == 1
    assert count(browser, "aside [data-archive-error]") == 0
    print("the open session archived turns into its Archived page:", browser.text(page + " [data-archived-at]"))
    review_shots(browser, "archived-page")
    # The Archived filter lists it, with when it was archived.
    browser.click("aside [data-new-session]")
    browser.wait("a new session", lambda: "New session" in browser.text("#session-title"))
    browser.click("#filter-sessions")
    browser.wait("the filter", lambda: count(browser, '.session-filter[data-open="true"]') == 1)
    browser.click('#session-filter [data-filter-archived="true"]')
    browser.wait("the archived list", lambda: count(browser, row + " [data-archived-time]") == 1)
    assert count(browser, "[data-filter-dot]") == 1
    assert browser.text("[data-filter-summary]") != ""
    browser.shot("archived-filter-panel")
    sidebar_shots(browser, "archived-filter-panel")
    browser.script("document.querySelector('#filter-done').click()")
    browser.wait("the closed filter", lambda: count(browser, '.session-filter[data-open="true"]') == 0)
    assert count(browser, "aside [data-session-row]") >= 1
    sidebar_shots(browser, "archived-filter")
    # Its row's menu offers Unarchive, not Archive.
    hover(browser, row)
    browser.wait("the ⋮ on hover", lambda: shown(browser, row + " [data-row-actions] [data-row-menu]"))
    browser.click(row + " [data-row-actions] [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, "[data-row-menu-list] [data-menu-item='unarchive']") == 1)
    assert count(browser, "[data-row-menu-list] [data-menu-item='archive']") == 0
    browser.click("aside [data-row-menu-backdrop]")
    browser.wait("the menu closed", lambda: count(browser, "[data-row-menu-list]") == 0)
    # A click on its row opens its Archived page again.
    click_row(browser, row)
    browser.wait("the Archived page from its row", lambda: count(browser, page + " [data-archived-result]") == 1)
    # A link to it opens on its Archived page too.
    browser.go("about:blank")
    browser.go(LINK.split("#")[0] + "#session=%s" % current)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the Archived page from a link", lambda: count(browser, page + " [data-archived-result]") == 1, timeout=30)
    assert count(browser, "#transcript") == 0
    print("an archived session opens on its Archived page from its row and from a link")
    # Unarchive opens it as usual, back in the list.
    browser.click(page + " [data-unarchive]")
    browser.wait("the session again", lambda: count(browser, page) == 0 and "ok" in browser.text("#transcript"), timeout=30)
    browser.wait("its row back in the list", lambda: count(browser, row) == 1 and count(browser, row + " [data-archived-time]") == 0)
    assert count(browser, "#composer") == 1
    send(browser, "say hello again")
    idle(browser, "the answer after unarchiving")
    print("Unarchive opens the session as usual; it takes messages again")


def crowd_root(browser):
    """A root that delegated seven helpers in the background
    (mock-model.py, "delegate a crowd"), left for a new session once one
    waits for approval and four run, so its row is an ordinary one: its ID."""
    new_session(browser)
    send(browser, "delegate a crowd")
    root = browser.script(
        "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
    )
    idle(browser, "the delegating turn", text="The tool ran.")
    browser.click("aside [data-new-session]")
    browser.wait("a new session", lambda: "New session" in browser.text("#session-title"))
    return root


def subagent_chips(browser):
    """A root's active subagents as chips on its chevron's line, in place of
    where it runs (the user, 2026-12-14 and 2026-12-15): ✋ waiting for you and
    ⟳ running, each acting as the chevron; with one waiting, ✋ also opens it.
    Expanded, the chips stay and each subagent is one line, a nested one
    naming who delegated it, the idle ones folded behind their count."""
    root = crowd_root(browser)
    row = 'aside [data-session-row="%s"]' % root
    chips = row + " [data-subagent-chips]"
    waiting = chips + " [data-chip=waiting]"
    running = chips + " [data-chip=running]"
    data = lambda selector, name: browser.script(
        "const e = document.querySelector(arguments[0]); return e ? e.dataset[arguments[1]] : null", selector, name,
    )
    browser.wait(
        "one waiting and four running",
        lambda: data(waiting, "count") == "1" and data(running, "count") == "4",
        timeout=60,
    )
    # Collapsed, no subagent rows: the chips stand for them.
    assert count(browser, row + " [data-tree-chevron]") == 1
    assert count(browser, row + " [data-session-badges].hidden") == 1, "where it runs shows beside the chips"
    assert count(browser, "aside [data-row-subagents] [data-tree-session]") == 0, "a collapsed root lists subagents"
    assert "Collect fold results" in browser.script("return document.querySelector(arguments[0]).title", waiting)
    assert browser.script("return document.querySelector(arguments[0]).getAttribute('aria-label')", running)
    print("a collapsed root's chips:", browser.text(chips))
    review_shots(browser, "chips-collapsed", row)
    sidebar_shots(browser, "chips-collapsed-sidebar")
    # ⟳ expands it, as the chevron: one line each, active first, the chips stay.
    browser.click(running)
    lines = "aside [data-row-subagents] [data-tree-session]"
    browser.wait("the expanded root", lambda: count(browser, lines) == 5 and count(browser, chips) == 1)
    fold = "aside [data-row-subagents] [data-tree-group-fold]"
    assert data(fold, "idle") == "3", data(fold, "idle")
    assert count(browser, "aside [data-row-subagents] [data-parent-agent=helper]") == 1, "the grandchild does not say who delegated it"
    first = browser.script("return document.querySelector(arguments[0]).dataset.treeSession", lines)
    assert first == data(waiting, "target"), "the waiting subagent does not lead"
    print("expanded, the chips stay and the active subagents lead, one line each")
    review_shots(browser, "chips-expanded", row)
    browser.click(fold)
    browser.wait("the idle ones", lambda: count(browser, lines) == 8)
    review_shots(browser, "chips-expanded-idle", row)
    browser.click(fold)
    browser.wait("the idle ones folded", lambda: count(browser, lines) == 5)
    # ⟳ folds it again, as the chevron does.
    browser.click(running)
    browser.wait("the collapsed root", lambda: count(browser, lines) == 0 and count(browser, chips) == 1)
    # ✋ with one waiting expands the root and opens it, where its approval is.
    target = data(waiting, "target")
    browser.click(waiting)
    browser.wait(
        "the waiting subagent",
        lambda: count(browser, 'aside [data-tree-session="%s"][aria-current=true]' % target) == 1
        or "helper" in browser.text("#session-title"),
    )
    browser.wait(
        "its approval",
        lambda: count(browser, "#transcript [data-action=approvals]") + count(browser, "#composer-dock [data-decision]") > 0,
        timeout=30,
    )
    browser.wait("the expanded tree", lambda: tree_state(browser) == "expanded")
    review_shots(browser, "chips-opened-waiting")
    print("✋ expands the root and opens the one subagent waiting for you")
    # The tree refuses archiving while it works, saying what.
    browser.click("aside [data-new-session]")
    browser.wait("a new session", lambda: "New session" in browser.text("#session-title"))
    row_action(browser, row, "archive")
    browser.wait("the refusal", lambda: browser.text("aside [data-archive-error]") != "")
    print("archiving a busy tree is refused:", browser.text("aside [data-archive-error]"))


def field_values(browser, key):
    return browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [data-workspace-field]')].map((f) => f.value)",
        card(key),
    )


def open_cards(browser):
    browser.click("aside [data-new-session]")
    show_cards(browser)


def selected_cards(browser):
    return browser.script(
        "return [...document.querySelectorAll('#new-session [data-card][data-selected=true]')].map((c) => c.dataset.card)"
    )


def files_switch(browser):
    """Switch away from a runtime before it connects, back, then away again."""
    view(browser, "files")
    slow = '[data-files-place="slow@slow"]'
    workspace = '[data-files-entry="workspace"]'
    listing = "[data-files-listing]"
    browser.wait("the runtime chips", lambda: count(browser, slow) == 1)
    browser.wait("the local home", lambda: count(browser, workspace) == 1)
    local = browser.script("return document.querySelector('[data-files-place][aria-pressed=true]').dataset.filesPlace")
    local = '[data-files-place="%s"]' % local
    try:
        for _ in range(2):
            browser.click(slow)
            browser.wait("the pending connection", lambda: "slow" in browser.text(listing))
            browser.shot("files-connecting")
            browser.click(local)
            browser.wait("the local listing while connecting", lambda: count(browser, workspace) == 1, timeout=5)
        themed_shots(browser, "files-switch")
    finally:
        os.unlink(os.path.join(HOME, "hold-runtime"))
    browser.wait("the runtime joining its machine", lambda: count(browser, slow) == 0)
    assert count(browser, local + "[aria-pressed=true]") == 1 and count(browser, workspace) == 1, browser.text(listing)
    browser.shot("files-connected")


def runtime_cards(browser):
    """The new session's runtime cards: a new session shows them above its
    composer with only `global` selected and no Start button, groups by
    machine that fold and are remembered, two runtimes at their own
    workspaces, one runtime at two, a refusal on its card, an offline card,
    global deselected, no coding card at all, no selection remembered, and
    every path under its runtime's home."""
    # A new session shows its cards with only `global`, above the composer.
    open_cards(browser)
    assert count(browser, "#start-session") == 0 and count(browser, "#runtimes-chip") == 0, "a Start button or chip"
    assert selected_cards(browser) == ["global/global"], selected_cards(browser)
    assert browser.text("#draft-places [data-draft-places]") == "global only: no workspace"
    browser.shot("new-session-cards")
    print("a new session shows its cards with only global, above the composer")
    # Folder first (UX review #26): "No folder" is chosen; a folder typed
    # above selects the coding card at it, and "No folder" drops it again.
    assert count(browser, "[data-no-folder][aria-pressed=true]") == 1
    set_text(browser, "#draft-folder", "~/typed")
    browser.wait("the coding card at the folder", lambda: "local/coding" in selected_cards(browser))
    assert browser.script("return document.querySelector(arguments[0]).value", field("local/coding")) == "~/typed"
    assert count(browser, "[data-no-folder][aria-pressed=false]") == 1
    browser.click("[data-no-folder]")
    browser.wait("global alone again", lambda: selected_cards(browser) == ["global/global"])
    print("the folder field selects the coding card at it; No folder drops it")
    groups = browser.script(
        "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
    )
    print("card groups:", groups)
    daemon_group = groups[0][0]
    assert groups[0][1] == "true", "this daemon's machine is not open: %s" % groups
    assert count(browser, card("global/global")) == 1 and count(browser, card("roamer/coding")) == 1, browser.text("#new-session")
    # The offline card cannot be selected.
    assert browser.script("return document.querySelector(arguments[0]).dataset.state", card("roamer/coding")) == "offline"
    browser.script("document.querySelector(arguments[0]).click()", card("roamer/coding"))
    time.sleep(0.3)
    assert "roamer/coding" not in selected_cards(browser), "an offline card was selected"
    # A machine group folds to its summary, and the browser remembers it.
    summary = browser.text('#new-session [data-group="%s"] [data-group-summary]' % daemon_group)
    assert daemon_group in summary and "selected" in summary and "ready" in summary, summary
    browser.click('#new-session [data-group-toggle="%s"]' % daemon_group)
    browser.wait("the folded group", lambda: count(browser, card("local/coding")) == 0)
    browser.shot("cards-collapsed")
    browser.go(LINK.split("#")[0])
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    open_cards(browser)
    browser.wait("the cards again", lambda: count(browser, '#new-session [data-group="%s"]' % daemon_group) == 1)
    time.sleep(0.5)
    assert count(browser, card("local/coding")) == 0, "the folded group opened again after a reload"
    browser.click('#new-session [data-group-toggle="%s"]' % daemon_group)
    browser.wait("the open group", lambda: count(browser, card("local/coding")) == 1)
    print("machine groups fold to their summary, and the browser remembers it:", summary)
    # Runtimes the daemon starts on use report their machine once they ran.
    for name, is_open in browser.script(
        "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
    ):
        if is_open != "true":
            browser.click('#new-session [data-group-toggle="%s"]' % name)
    browser.wait("every group open", lambda: count(browser, '#new-session [data-group][data-open="false"]') == 0)

    # Two coding runtimes on one machine offer the same tools, which one
    # machine offers once (machines on demand, section 4): the second's card
    # shows the refusal, nothing is created, and the message comes back. A
    # card takes one workspace.
    elsewhere = os.path.join(HOME, "elsewhere")
    if "local/coding" not in selected_cards(browser):
        browser.click(card("local/coding") + " [data-card-toggle]")
    set_text(browser, field("local/coding"), WORKSPACE)
    assert count(browser, card("local/coding") + " [data-add-workspace]") == 0, "a card offers a second workspace"
    # `alt` has one card, `alt` until it ran and `alt/coding` after.
    alt = "alt" if count(browser, card("alt")) else "alt/coding"
    browser.click(card(alt) + " [data-card-toggle]")
    browser.wait("the alt field", lambda: count(browser, field(alt)) == 1)
    set_text(browser, field(alt), elsewhere)
    places = browser.text("#draft-places [data-draft-places]")
    assert places.startswith("~/workspace, alt:") and places.endswith("elsewhere"), places
    browser.shot("cards-two-runtimes")
    sessions_before = count(browser, "aside [data-session-row]")
    send(browser, "hello from the workspace")
    # Started for the session, `alt` now has its capability's card.
    alt_card = lambda: card("alt/coding") if count(browser, card("alt/coding")) else card("alt")
    browser.wait("the overlap refusal", lambda: browser.text(alt_card() + " [data-card-error]") != "", timeout=40)
    refusal = browser.text(alt_card() + " [data-card-error]")
    assert "offers each tool once" in refusal, refusal
    browser.wait("the message back", lambda: browser.script("return document.querySelector('#composer').value") == "hello from the workspace")
    assert count(browser, "#new-session") == 1 and count(browser, "aside [data-session-row]") == sessions_before
    print("a second coding runtime on one machine is refused on its card:", refusal)
    # The card takes its capability's key once `alt` reports it, which can
    # happen between finding the card and clicking it: find it again.
    def click_alt_toggle():
        browser.click(alt_card() + " [data-card-toggle]")
        return True

    browser.wait("the alt card's toggle", click_alt_toggle)
    browser.wait("the cleared notice", lambda: count(browser, "#draft-error") == 0)
    # A refusal shows on its card, nothing is created, and the message comes
    # back.
    browser.click(card("box") + " [data-card-toggle]")
    set_text(browser, field("box"), WORKSPACE)
    browser.type("#composer", ENTER)
    browser.wait("the refusal", lambda: browser.text(card("box") + " [data-card-error]") != "", timeout=40)
    browser.wait("the message back", lambda: browser.script("return document.querySelector('#composer').value") == "hello from the workspace")
    assert "box" in browser.text("#draft-error"), browser.text("#draft-error")
    browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", card("box"))
    browser.shot("cards-refusal")
    assert count(browser, "#new-session") == 1 and count(browser, "aside [data-session-row]") == sessions_before
    assert browser.text("#session-title") == "New session"
    print("a refused workspace shows on its card:", browser.text(card("box") + " [data-card-error]"))
    browser.click(card("box") + " [data-card-toggle]")
    browser.wait("the cleared notice", lambda: count(browser, "#draft-error") == 0)
    browser.type("#composer", ENTER)
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    assert "hello from the workspace" in browser.text("#transcript")
    row = OPEN_SESSION_ROW
    # The runtime is on this daemon's machine: it, then the workspace.
    browser.wait("the row's badges", lambda: badge_kinds(browser, row) == ["machine", "workspace"])
    shown_badges = badges(browser, row)
    assert shown_badges[0][1] == daemon_group, shown_badges
    assert shown_badges[1][1] == "workspace", shown_badges
    MADE["one machine"] = open_session_id(browser)
    browser.shot("cards-session-places")
    print("a runtime at its workspace on one machine:", shown_badges)

    # Nothing is remembered: the next new session starts with `global`
    # alone again, whatever the open session has.
    open_cards(browser)
    for name, is_open in browser.script(
        "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
    ):
        if is_open != "true":
            browser.click('#new-session [data-group-toggle="%s"]' % name)
    alt = "alt/coding" if count(browser, card("alt/coding")) else "alt"
    assert selected_cards(browser) == ["global/global"], selected_cards(browser)
    print("a new session starts with global alone, not the open session's runtimes")

    # One runtime alone: its machine, and its workspace under its home.
    browser.click(card(alt) + " [data-card-toggle]")
    browser.wait("the alt field", lambda: count(browser, field(alt)) == 1)
    set_text(browser, field(alt), "~/elsewhere")
    send(browser, "hello from elsewhere")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    browser.wait("its row", lambda: badge_kinds(browser, row) == ["machine", "workspace"])
    # A workspace badge names its folder; the tooltip has the path.
    assert badges(browser, row)[1][1] == "elsewhere", badges(browser, row)
    MADE["one"] = open_session_id(browser)

    open_cards(browser)
    # Global deselected, and no coding card: a session with no workspace.
    browser.wait("the preselected cards", lambda: "global/global" in selected_cards(browser))
    for key in selected_cards(browser):
        browser.click(card(key) + " [data-card-toggle]")
    assert selected_cards(browser) == [], selected_cards(browser)
    assert count(browser, "#start-blocker") == 0
    assert browser.text("#draft-places [data-draft-places]") == "no workspace"
    send(browser, "hello from nowhere")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    browser.wait("its row", lambda: browser.text(row + " [data-session-title]") != "" and badges(browser, row) == [])
    MADE["none"] = open_session_id(browser)
    menu(browser, "runtime")
    browser.wait("the runtimes sheet", lambda: count(browser, "#sheet") == 1)
    time.sleep(1)
    assert count(browser, '#sheet .runtime-row') == 0, browser.text("#sheet")
    close_sheet(browser)
    print("a session without global and without a coding runtime works nowhere")

    # Back to a new session in the daemon's own workspace for what follows.
    open_cards(browser)
    if "global/global" not in selected_cards(browser):
        browser.click(card("global/global") + " [data-card-toggle]")
    select_local(browser, WORKSPACE)


def draft_first_message(browser):
    """A new session is drafted on its composer, under its cards: a file
    attached and a runtime that cannot start keep the draft, show the
    error on the runtime's card and beside the composer, and give the
    message and its file back; the next send creates the session, which
    shows the message and the file."""
    browser.resize(1280, 900)
    open_cards(browser)
    assert count(browser, "#start-session") == 0, "a Start button"
    uploads = tempfile.mkdtemp(prefix="cookie-web-e2e-")
    atexit.register(shutil.rmtree, uploads, True)
    picture = png(os.path.join(uploads, "draft.png"), 64, 48)
    browser.type("#attach-input", picture)
    browser.wait("the draft's chip", lambda: "draft.png" in browser.text("#draft-files"))
    sessions_before = count(browser, "aside [data-session-row]")
    assert browser.text("#session-title") == "New session", "attaching a file created the session"
    # `box` never starts: the daemon refuses the session.
    for name, is_open in browser.script(
        "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
    ):
        if is_open != "true":
            browser.click('#new-session [data-group-toggle="%s"]' % name)
    browser.wait("the box card", lambda: count(browser, card("box")) == 1)
    browser.click(card("box") + " [data-card-toggle]")
    set_text(browser, field("box"), WORKSPACE)
    browser.type("#composer", "the first message")
    browser.type("#composer", ENTER)
    browser.wait("the refusal on its card", lambda: browser.text(card("box") + " [data-card-error]") != "", timeout=40)
    browser.wait("the message back", lambda: browser.script("return document.querySelector('#composer').value") == "the first message")
    assert "draft.png" in browser.text("#draft-files"), browser.text("#draft-files")
    assert "box" in browser.text("#draft-error") and "see its card" in browser.text("#draft-error"), browser.text("#draft-error")
    assert browser.text("#session-title") == "New session" and count(browser, "#new-session") == 1
    assert count(browser, "aside [data-session-row]") == sessions_before, "a refused draft made a session"
    assert "box" in selected_cards(browser), selected_cards(browser)
    browser.shot("draft-refused")
    print("a runtime that cannot start keeps the draft and gives the message back:", browser.text(card("box") + " [data-card-error]"))
    # Without it, the same message creates the session, and shows with its
    # file.
    browser.click(card("box") + " [data-card-toggle]")
    select_local(browser)
    browser.type("#composer", ENTER)
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    assert count(browser, "#new-session") == 0
    browser.wait("the message", lambda: "the first message" in browser.text("#transcript .user-message"))
    browser.wait("its picture", lambda: count(browser, "#transcript .user-message [data-asset-view=\"thumb\"] img") >= 1)
    assert count(browser, "#draft-files") == 0 and count(browser, "#draft-error") == 0
    assert count(browser, "aside [data-session-row]") == sessions_before + 1
    browser.shot("draft-created")
    print("the first message created the session and shows with its file")


# The open session's row.
OPEN_SESSION_ROW = "aside [data-session-row]:has([aria-current=true])"
# A row's tooltip: where it runs, with every path.
TOOLTIP = "return document.querySelector(arguments[0] + ' [data-session]').title"


def session_drafts(browser):
    """Each session keeps its own composer draft: what is typed for one
    stays with it while another is open and comes back with it, and a new
    session's draft comes back to the next new session."""
    value = lambda: browser.script("return document.querySelector('#composer').value")
    made = []
    for text in ("draft one", "draft two"):
        new_session(browser)
        send(browser, text)
        idle(browser, text=text)
        made.append(open_session_id(browser))
    first, second = ('aside [data-session-row="%s"]' % session for session in made)

    def show(row, session):
        click_row(browser, row)
        browser.wait("the session", lambda: open_session_id(browser) == session)

    browser.type("#composer", "for the second")
    show(first, made[0])
    browser.wait("the first's empty draft", lambda: value() == "")
    browser.type("#composer", "for the first")
    show(second, made[1])
    browser.wait("the second's draft", lambda: value() == "for the second")
    browser.click("aside [data-new-session]")
    browser.wait("the new session's empty draft", lambda: value() == "")
    browser.type("#composer", "for a new one")
    show(first, made[0])
    browser.wait("the first's draft", lambda: value() == "for the first")
    browser.click("aside [data-new-session]")
    browser.wait("the new session's draft", lambda: value() == "for a new one")
    clear_composer(browser)
    print("each session, and the new one, kept its own draft")

    # A draft's text outlives a reload, which a phone discarding the tab
    # does too; once sent, it does not come back.
    def reopen(row, session):
        browser.script("location.reload()")
        time.sleep(0.5)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        browser.wait("the session row", lambda: count(browser, row) == 1)
        show(row, session)

    show(first, made[0])
    browser.wait("the first's draft", lambda: value() == "for the first")
    browser.type("#composer", ", typed last")
    time.sleep(0.6)
    reopen(first, made[0])
    browser.wait("the first's draft after the reload", lambda: value() == "for the first, typed last")
    browser.type("#composer", ENTER)
    idle(browser, text="for the first, typed last")
    assert value() == "", "the sent draft stayed: %r" % value()
    reopen(first, made[0])
    time.sleep(0.5)
    assert value() == "", "the sent draft came back after a reload: %r" % value()
    print("a draft outlives a reload, and a sent one does not come back")


def unread_and_select(browser):
    """Select mode in the session list: a project section's checkbox
    selects all of its sessions and shows none, some, or all, Select all
    turns into Unselect all, rows toggle, Shift extends a range, the
    selection is marked unread (a dot on each row, and on the sidebar's
    button while the sidebar hides) and read again, and a batch delete skips the running session,
    deletes the rest, and keeps the skipped one selected. The list's
    search shows only the sessions whose title matches."""
    made = []
    for text in ("select one", "select two"):
        new_session(browser)
        send(browser, text)
        idle(browser, text=text)
        made.append(open_session_id(browser))
    new_session(browser)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    running = open_session_id(browser)
    row = lambda session: 'aside [data-session-row="%s"]' % session
    dot = lambda session: count(browser, row(session) + " [data-unread]") == 1
    picked = lambda: browser.text("#selection-bar [data-picked-count]")

    section_pick = (
        "return document.querySelector(arguments[0]).closest('[data-project-section]')"
        ".querySelector('[data-section-pick]')"
    )
    section_state = lambda: browser.script(section_pick + ".getAttribute('aria-checked')", row(made[0]))
    click_section = lambda: browser.script(section_pick + ".click()", row(made[0]))
    select_all = lambda: browser.text("#select-all")

    browser.click("#select-sessions")
    browser.wait("select mode", lambda: picked() == "Select sessions")
    assert section_state() == "false", section_state()
    click_section()
    browser.wait("the whole section", lambda: section_state() == "true" and picked() != "Select sessions")
    click_section()
    browser.wait("none of the section", lambda: section_state() == "false" and picked() == "Select sessions")
    browser.click("#select-all")
    browser.wait("every row", lambda: select_all() == "Unselect all" and section_state() == "true")
    browser.click("#select-all")
    browser.wait("no row", lambda: select_all() == "Select all" and picked() == "Select sessions")
    print("a section's checkbox and Select all select, and clear, every row")
    click_row(browser, row(made[0]))
    browser.wait("one selected", lambda: picked() == "1 selected")
    assert section_state() == "mixed", section_state()
    browser.shot("select-section-some")
    # Shift extends from the last row toggled.
    browser.script(
        "document.querySelector(arguments[0]).dispatchEvent("
        "new MouseEvent('click', {bubbles: true, shiftKey: true}))",
        row(made[1]) + " [data-session]",
    )
    browser.wait("the range", lambda: picked() == "2 selected")
    # Read first: a session that settled while the page was not attended
    # is unread already.
    browser.click("#mark-picked-read")
    browser.wait("read", lambda: not dot(made[0]) and not dot(made[1]))
    browser.click("#mark-picked-unread")
    browser.wait("the dots", lambda: dot(made[0]) and dot(made[1]))
    # Hidden, the sidebar's button carries the dot instead.
    browser.click("main [data-sidebar-toggle]")
    browser.wait("the dot on the sidebar button", lambda: count(browser, "main [data-sidebar-toggle] [data-unread-any]") == 1)
    browser.click("main [data-sidebar-toggle]")
    browser.wait("the sidebar", lambda: browser.script(
        "return document.querySelector('#sidebar').getClientRects().length > 0"))
    browser.shot("unread-selected")
    browser.click("#mark-picked-read")
    browser.wait("read again", lambda: not dot(made[0]) and not dot(made[1]))
    print("select mode marked two sessions unread and read again")

    click_row(browser, row(running))
    browser.wait("three selected", lambda: picked() == "3 selected")
    browser.click("#delete-picked")
    browser.wait("the confirmation", lambda: "Delete 3 sessions" in browser.text("[data-delete-picked-box]"))
    browser.click("#delete-picked-confirm")
    browser.wait("the deletes", lambda: count(browser, row(made[0])) == 0 and count(browser, row(made[1])) == 0, timeout=40)
    browser.wait("the summary", lambda: "skipped" in browser.text("#status") and "(running)" in browser.text("#status"))
    assert "Deleted 2 sessions" in browser.text("#status"), browser.text("#status")
    assert count(browser, row(running)) == 1
    assert picked() == "1 selected", picked()
    print("a batch delete skipped the running session:", browser.text("#status"))
    browser.click("#select-done")
    browser.wait("the list's header", lambda: count(browser, "#selection-bar") == 0)
    click_row(browser, row(running))
    browser.type("#composer", ESCAPE + ESCAPE)
    idle(browser, "the cancelled run's end")

    titles = lambda: browser.script(
        "return [...document.querySelectorAll('aside nav[aria-label=Sessions] [data-session-title]')]"
        ".map((t) => t.textContent)"
    )
    shown = len(titles())
    title = browser.text(row(running) + " [data-session-title]")
    browser.click("#search-sessions")
    browser.type("#session-search", title.upper())
    browser.wait(
        "the matches",
        lambda: count(browser, row(running)) == 1 and all(title.lower() in t.lower() for t in titles()),
    )
    browser.shot("session-search")
    browser.click("#search-sessions-close")
    browser.wait(
        "every session again",
        lambda: len(titles()) == shown and count(browser, '.session-tools[data-searching="false"]') == 1,
    )
    print("the search showed only the sessions titled", repr(title))


def session_list_order(browser):
    """A finished session goes from history to attention when marked
    unread. Opening it clears unread, but it keeps its attention sort key
    until switching transcripts or leaving Chat, then rejoins history."""
    def row(session):
        return 'aside [data-session-row="%s"]' % session

    def dot(session):
        return count(browser, row(session) + " [data-unread]") == 1

    def choose(session, item):
        button = row(session) + " [data-row-menu]"
        hover(browser, row(session))
        browser.wait("the row's menu button", lambda: shown(browser, button))
        browser.click(button)
        browser.click("aside [data-row-menu-list] [data-menu-item=%s]" % item)

    def time_of(selector):
        return browser.script("return document.querySelector(arguments[0])?.dateTime", selector)

    def listed_time(session):
        return time_of(row(session) + " [data-session-time]")

    new_session(browser)
    send(browser, "sorting the older session")
    idle(browser, text="sorting the older session")
    older = open_session_id(browser)
    first_message = time_of("#transcript .user-row time")
    send(browser, "a second message to the older session")
    idle(browser, text="a second message to the older session")
    new_session(browser)
    send(browser, "sorting the newer session")
    idle(browser, text="sorting the newer session")
    newer = open_session_id(browser)
    for session in (older, newer):
        if dot(session):
            choose(session, "mark-read")
            browser.wait("the session marked read", lambda: not dot(session))

    def order():
        return browser.script(
            "return [...document.querySelectorAll('aside [data-session-row]')]"
            ".map((row) => row.dataset.sessionRow).filter((id) => arguments[0].includes(id))",
            [older, newer],
        )

    browser.wait("history newest first", lambda: order() == [newer, older])
    history_time = listed_time(older)

    def open_unread():
        choose(older, "mark-unread")
        browser.wait("unread at its incoming message time", lambda: dot(older)
                     and order() == [older, newer] and listed_time(older) != history_time)
        incoming = listed_time(older)
        # Later than the first message, but before the final activity: the
        # displayed sort time is not the creation or latest event time.
        stamps = browser.script("return arguments[0].map(Date.parse)", [first_message, incoming, history_time])
        assert stamps[0] < stamps[1] < stamps[2], stamps
        click_row(browser, row(older))
        browser.wait("reading clears the dot but holds attention", lambda: open_session_id(browser) == older
                     and not dot(older) and order() == [older, newer] and listed_time(older) == incoming)

    open_unread()
    click_row(browser, row(newer))
    browser.wait("switching returns the read session to history", lambda: open_session_id(browser) == newer
                 and order() == [newer, older] and listed_time(older) == history_time)
    open_unread()
    view(browser, "machines")
    view(browser, "chat")
    browser.wait("leaving Chat releases the hold too", lambda: open_session_id(browser) == older
                 and order() == [newer, older] and listed_time(older) == history_time)
    print("finished unread and history rows use their own sort timestamps; only the priority stays on open")


def pins_and_filter(browser):
    """A row's ⋮ › Pin pins the session: a pin before its title and the
    row first in its section, until ⋮ › Unpin. The filter opens in place
    under its button: a date other than the default's marks the button,
    Reset goes back, Escape closes it and gives the button the focus. The
    search box opens with the focus and Escape closes it, giving it back to
    the search button (docs/site/specs/session-pins-and-filters.md)."""
    made = []
    for text in ("pin one", "pin two"):
        new_session(browser)
        send(browser, text)
        idle(browser, text=text)
        made.append(open_session_id(browser))
    older = 'aside [data-session-row="%s"]' % made[0]
    menu = "aside [data-row-menu-list]"
    section_rows = (
        "return [...document.querySelector(arguments[0]).closest('[data-project-section]')"
        ".querySelectorAll('[data-session-row]')].map((r) => r.dataset.sessionRow)"
    )

    def choose(item):
        hover(browser, older)
        browser.wait("the ⋮", lambda: shown(browser, older + " [data-row-menu]"))
        browser.click(older + " [data-row-menu]")
        browser.wait("the row's menu", lambda: count(browser, menu) == 1)
        browser.click(menu + " [data-menu-item=%s]" % item)
        browser.wait("the closed menu", lambda: count(browser, menu) == 0)

    choose("pin")
    browser.wait("the pinned row", lambda: count(browser, older + " [data-pinned-session]") == 1)
    browser.wait("the pinned row first", lambda: browser.script(section_rows, older)[0] == made[0])
    browser.shot("pinned-session")
    choose("unpin")
    browser.wait("the unpinned row", lambda: count(browser, older + " [data-pinned-session]") == 0)
    # Earlier scenarios may have left unread results above both read rows.
    browser.wait("the newer read row above the older one", lambda: [
        session for session in browser.script(section_rows, older) if session in made
    ] == [made[1], made[0]])
    print("⋮ › Pin put the older session first, and Unpin let it go")

    opened = lambda: count(browser, '.session-filter[data-open="true"]') == 1
    checked = lambda within: browser.script(
        "return document.querySelector('[data-within=' + arguments[0] + ']').getAttribute('aria-checked')", within
    ) == "true"
    browser.click("#filter-sessions")
    browser.wait("the filter", opened)
    assert checked("week") and count(browser, "[data-filter-dot]") == 0
    # A desktop opens it beside the sidebar, within the window.
    box, side, height = browser.script(
        "const r = (s) => document.querySelector(s).getBoundingClientRect();"
        "const f = r('#session-filter'), s = r('#sidebar');"
        "return [[Math.round(f.left), Math.round(f.bottom)], Math.round(s.right), innerHeight]"
    )
    assert box[0] >= side and box[1] <= height, "the filter is not beside the sidebar: %s %s %s" % (box, side, height)
    browser.click("[data-within=month]")
    browser.wait("thirty days", lambda: checked("month") and count(browser, "[data-filter-dot]") == 1)
    browser.shot("session-filter")
    browser.click("#filter-reset")
    browser.wait("the default", lambda: checked("week") and count(browser, "[data-filter-dot]") == 0)
    # A range of days in the past: the sessions made now leave the list,
    # and nothing older is offered; Reset brings them back.
    browser.click("[data-within=between]")
    browser.wait("the dates", lambda: checked("between") and count(browser, "#filter-from") == 1)
    # A last day before the first pulls the first back to it.
    for field, day in (("#filter-to", "2020-01-02"), ("#filter-from", "2020-01-01")):
        browser.script(
            "const f = document.querySelector(arguments[0]); f.value = arguments[1];"
            "f.dispatchEvent(new Event('change', {bubbles: true}))",
            field, day,
        )
    rows_of = lambda: count(browser, 'aside [data-session-row="%s"]' % made[0]) + count(
        browser, 'aside [data-session-row="%s"]' % made[1])
    browser.wait("a range in the past", lambda: rows_of() == 0 and browser.script(
        "return [document.querySelector('#filter-from').value, document.querySelector('#filter-to').value]"
    ) == ["2020-01-01", "2020-01-02"])
    assert count(browser, "#show-older-sessions") == 0, "a range offers older sessions"
    browser.shot("session-filter-range")
    browser.click("#filter-reset")
    browser.wait("the sessions back", lambda: checked("week") and rows_of() == 2)
    browser.type("#filter-done", ESCAPE)
    browser.wait("the closed filter", lambda: not opened())
    assert browser.script("return document.activeElement.id") == "filter-sessions", "the filter button lost the focus"
    print("the filter opened under its button, marked a changed date, reset, and closed on Escape")

    searching = lambda state: count(browser, '.session-tools[data-searching="%s"]' % state) == 1
    browser.click("#search-sessions")
    browser.wait("the search box", lambda: searching("true"))
    assert browser.script("return document.activeElement.id") == "session-search", "the search box has no focus"
    browser.type("#session-search", ESCAPE)
    browser.wait("the closed search", lambda: searching("false"))
    assert browser.script("return document.activeElement.id") == "search-sessions", "the search button lost the focus"
    print("the search box opened with the focus and gave it back on Escape")


def opens_on_sessions():
    """Below a desktop's width the page opens on its sessions, over a new
    session: an unfolded foldable as a phone; a desktop's width opens on
    the new session beside them. The filter drops down there, with targets
    a finger can hit."""
    for width, height, paged in ((884, 1104, True), (1104, 884, False)):
        page = Browser()
        try:
            page.phone(width, height)
            page.go(LINK)
            page.wait("the connection", lambda: page.text("#connected") != "")
            page.wait("the sessions", lambda: count(page, "#sidebar [data-session-row]") > 0)
            time.sleep(0.5)
            assert (count(page, SESSIONS_PAGE) == 1) == paged, "%dx%d: sessions as the page %s" % (
                width, height, count(page, SESSIONS_PAGE))
            if paged:
                page.click("#filter-sessions")
                page.wait("the filter", lambda: count(page, '.session-filter[data-open="true"]') == 1)
                time.sleep(0.4)
                fits(page, "the dropped-down filter")
                page.shot("foldable-filter")
        finally:
            page.close()
    print("an unfolded foldable opens on its sessions; a desktop's width on the new session")


def skills_view(browser):
    """The sidebar's Skills view lists the daemon's skills by where they come
    from, each with how to invoke it; its search narrows them, and its
    button refreshes the official skills and says how that went. MCP
    servers are a view of their own, no longer a Settings section."""
    view(browser, "skills")
    greet = '#page [data-skill-group="user"] [data-skill="greet"]'
    browser.wait("the user's skill", lambda: count(browser, greet) == 1)
    assert "/greet <name>" in browser.text(greet), browser.text(greet)
    browser.shot("skills")
    browser.type("#skills-search", "no such skill")
    browser.wait("no match", lambda: count(browser, "#page [data-skill]") == 0)
    browser.script(
        "const f = document.querySelector('#skills-search'); f.value = 'GREET'; f.dispatchEvent(new Event('input'))"
    )
    browser.wait("the match again", lambda: count(browser, greet) == 1)
    browser.click("#skills-update")
    browser.wait("the refresh's outcome", lambda: count(browser, "#page [data-skills-update-note]") == 1, timeout=60)
    assert count(browser, "#skills-update:not([disabled])") == 1, "the update button stayed busy"
    print("Skills lists greet under the user's skills, searches, and refreshes the official ones")
    open_section(browser, "settings")
    assert count(browser, "#page [data-section=mcp]") == 0, "Settings still has an MCP section"
    open_section(browser, "mcp")
    browser.wait("the MCP servers", lambda: count(browser, "#mcp-new") == 1)
    print("MCP servers open from the sidebar, not from Settings")
    view(browser, "chat")


def rows_stay_put(browser):
    """Opening a session lower in the list leaves its row where it was:
    the open row's subagent tree, empty, takes no room above it."""
    made = []
    for text in ("stays one", "stays two"):
        new_session(browser)
        send(browser, text)
        idle(browser, text=text)
        made.append(open_session_id(browser))
    row = 'aside [data-session-row="%s"]' % made[0]
    top = lambda: browser.script("return document.querySelector(arguments[0]).getBoundingClientRect().top", row)
    before = top()
    click_row(browser, row)
    browser.wait("the older session", lambda: open_session_id(browser) == made[0])
    time.sleep(0.5)
    assert top() == before, "the opened row moved from %s to %s" % (before, top())
    print("the opened row stayed at", before)


def sheet_stays_put(browser):
    """A sheet open while a reply streams keeps its rows and what is typed
    in it: the session's events must not build it again, or the row under
    the pointer starts over un-hovered with each and its hover blinks."""
    new_session(browser)
    send(browser, "stream only, label gamma, lines 600")
    browser.wait("the reply", lambda: "gamma 20 " in browser.text("#transcript"), timeout=30)
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    browser.wait("the session menu", lambda: count(browser, "#sheet [data-command=goal]") == 1)
    set_text(browser, "#command-filter", "goal")
    browser.wait("the filtered menu", lambda: count(browser, "#sheet [data-command=rename]") == 0)
    browser.script("document.querySelector('#sheet [data-command=goal]').dataset.marked = '1'")
    before = len(browser.text("#transcript"))
    time.sleep(1.5)
    assert len(browser.text("#transcript")) > before, "the reply stopped streaming"
    kept = browser.script(
        "const row = document.querySelector('#sheet [data-command=goal]');"
        "return [row && row.dataset.marked, document.querySelector('#command-filter').value]"
    )
    assert kept == ["1", "goal"], "the streaming reply built the sheet again: %s" % kept
    print("the session menu kept its rows and its filter through the stream")
    close_sheet(browser)

    # The Runtimes tab keeps a group's menu open and its folded groups
    # unfolded through the stream.
    menu(browser, "runtime")
    tools = '#sheet .runtime-row[data-attachment="global"] [data-tools-row]'
    browser.wait("the global row's tools", lambda: count(browser, tools) == 1, timeout=30)
    browser.script("const more = document.querySelector(arguments[0] + ' [data-tool-group-more]'); if (more) more.click();", tools)
    browser.wait("the groups unfolded", lambda: count(browser, tools + " [data-tool-group-more]") == 0)
    browser.script("document.querySelector(arguments[0] + ' [data-tool-group]').click()", tools)
    browser.wait("a group's menu", lambda: count(browser, "#sheet [data-tool-group-menu]") == 1)
    browser.script("document.querySelector('#sheet [data-tool-group-menu]').dataset.marked = '1'")
    before = len(browser.text("#transcript"))
    time.sleep(1.5)
    assert len(browser.text("#transcript")) > before, "the reply stopped streaming"
    kept = browser.script(
        "const menu = document.querySelector('#sheet [data-tool-group-menu]');"
        "return [menu && menu.dataset.marked, document.querySelectorAll(arguments[0] + ' [data-tool-group-more]').length]",
        tools,
    )
    assert kept == ["1", 0], "the streaming reply built the Runtimes tab again: %s" % kept
    print("the Runtimes tab kept a group's menu open and its groups unfolded through the stream")
    close_sheet(browser)
    idle(browser, "the reply's end", text="gamma 599 ")


# What runs into what in the title bar: a shown ID chip cut by its slot, the
# title over the slot, or the slot under the badges and buttons after it.
TITLE_BAR_OVERLAPS = """
const ids = document.querySelector('main [data-session-ids]');
if (!ids) return [];
const slot = ids.parentElement;
const s = slot.getBoundingClientRect();
const shown = [...ids.querySelectorAll('[data-copy-id]')]
    .filter((chip) => getComputedStyle(chip).display !== 'none');
if (shown.length === 0) return [];
const problems = [];
for (const chip of shown) {
  const r = chip.getBoundingClientRect();
  if (r.left < s.left - 0.5 || r.right > s.right + 0.5) problems.push('the ' + chip.dataset.copyId + ' chip is cut');
}
const left = shown.map((chip) => chip.getBoundingClientRect().left).reduce((a, b) => Math.min(a, b));
const right = shown.map((chip) => chip.getBoundingClientRect().right).reduce((a, b) => Math.max(a, b));
const title = document.querySelector('#session-title').getBoundingClientRect();
if (title.right > left + 0.5) problems.push('the title runs over the ID');
for (let next = slot.parentElement.nextElementSibling; next; next = next.nextElementSibling) {
  for (const part of [next, ...next.querySelectorAll('*')]) {
    const r = part.getBoundingClientRect();
    if (r.width > 0 && r.height > 0 && r.left < right - 0.5 && r.right > left + 0.5) {
      problems.push('the ID runs under ' + (part.id || part.getAttribute('aria-label') || part.tagName));
      break;
    }
  }
}
return problems;
"""


def title_bar_ids_fit(browser):
    """The title bar's session ID shows only where it fits whole and never
    runs under the badges after it, at any column width and title length:
    it overlapped them once more after its first fix (2026-11-25), so this
    pins it."""
    # A longer title is the title's own text and more of it after, in a
    # span of the title's that the page does not draw, taken out again.
    lengthen = (
        "let extra = document.querySelector('#session-title [data-e2e-title]');"
        "if (!extra) { extra = document.createElement('span'); extra.className = 'truncate';"
        "  extra.dataset.e2eTitle = ''; document.querySelector('#session-title').appendChild(extra); }"
        "extra.textContent = ' title words'.repeat(12).slice(0, arguments[0]);"
    )
    try:
        for width in (760, 900, 1040, 1180, 1320, 1600):
            browser.resize(width, 900)
            for length in (0, 40, 120):
                browser.script(lengthen, length)
                problems = browser.script(TITLE_BAR_OVERLAPS)
                assert not problems, "at %s px with %s more title characters: %s" % (width, length, problems)
    finally:
        browser.script("const extra = document.querySelector('#session-title [data-e2e-title]'); if (extra) extra.remove();")
        browser.resize(1280, 900)
    print("the title bar's session ID fits whole or steps aside at every width and title length")


def open_session_id(browser):
    return browser.script(
        "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
    )


def badges(browser, row):
    """A session row's badges, as [kind, text] pairs; a machine badge's
    text is the machine's whole name, which the badge may shorten."""
    return browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [data-session-badges] [data-badge]')]"
        ".filter((b) => !b.hidden).map((b) => [b.dataset.badge, b.dataset.machine || b.textContent.trim()])",
        row,
    )


def badge_kinds(browser, row):
    return [kind for kind, _ in badges(browser, row)]


# Whether every shown machine badge of a row shows its whole name.
MACHINES_WHOLE = """
return [...document.querySelectorAll(arguments[0] + ' [data-badge=machine]')]
    .filter((b) => !b.hidden)
    .every((b) => b.scrollWidth <= b.clientWidth + 1 && !b.textContent.includes('…'));
"""
# A row's line at the sidebar's width now: whether its shown machine
# badges are whole and inside the line, whether a workspace is cut, and
# whether the time is whole.
LINE_STATE = """
const row = arguments[0];
const line = document.querySelector(row + ' [data-session-badges]');
const time = document.querySelector(row + ' [data-session-time]');
const edge = line.getBoundingClientRect().right;
const whole = [...line.querySelectorAll('[data-badge=machine]')]
    .filter((b) => !b.hidden)
    .every((b) => b.scrollWidth <= b.clientWidth + 1 && b.getBoundingClientRect().right <= edge + 1);
const pathCut = [...line.querySelectorAll('[data-badge=workspace]')]
    .some((e) => e.scrollWidth > e.clientWidth + 1);
return [whole, pathCut, time.scrollWidth <= time.clientWidth];
"""


def session_badges(browser):
    """Session rows say where they run as machine badges: none without a
    workspace, one machine and its workspaces, and one badge per machine
    for a session on two; its runtimes show a dot in the bottom bar and the
    runtime cards; and the badges truncate before the time does."""
    rows = {name: 'aside [data-session-row="%s"]' % session for name, session in MADE.items()}
    assert badge_kinds(browser, rows["none"]) == []
    assert badge_kinds(browser, rows["one"]) == ["machine", "workspace"]
    machine, _ = badges(browser, rows["one machine"])
    # The title has the first line to itself; the time ends the badges'
    # line (UX review #19).
    assert browser.script(
        "const r = document.querySelector(arguments[0]);"
        "const time = r.querySelector('[data-session-time]').getBoundingClientRect();"
        "const line = r.querySelector('[data-session-badges]').getBoundingClientRect();"
        "const title = r.querySelector('[data-session-title]').getBoundingClientRect();"
        "return Math.abs((time.top + time.bottom) / 2 - (line.top + line.bottom) / 2) < 4"
        "  && time.left >= line.right - 1 && title.bottom <= line.top + 1",
        rows["one machine"],
    )
    # A runtime pinned to another machine is no longer on this one: a
    # session may attach it beside `local`, and spans two machines.
    subprocess.run([COOKIE, "machine", "assign", "alt", "e2e-studio"], check=True, env=dict(os.environ, HOME=HOME),
                   stdout=subprocess.DEVNULL)
    open_cards(browser)

    # The assignment reaches the page in its own time and moves alt's card
    # into the studio's group, which starts folded and so shows no cards:
    # wait for it there, unfolding groups as they appear.
    def alt_on_the_studio():
        for name, is_open in browser.script(
            "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
        ):
            if is_open != "true":
                browser.click('#new-session [data-group-toggle="%s"]' % name)
        return count(browser, '#new-session [data-group="e2e-studio"] [data-card="alt/coding"]') == 1

    browser.wait("alt's card on the studio", alt_on_the_studio)
    if "local/coding" not in selected_cards(browser):
        browser.click(card("local/coding") + " [data-card-toggle]")
    set_text(browser, field("local/coding"), WORKSPACE)
    browser.click(card("alt/coding") + " [data-card-toggle]")
    browser.wait("the alt field", lambda: count(browser, field("alt/coding")) == 1)
    set_text(browser, field("alt/coding"), os.path.join(HOME, "elsewhere"))
    send(browser, "hello from two machines")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    MADE["two machines"] = open_session_id(browser)
    rows["two machines"] = 'aside [data-session-row="%s"]' % MADE["two machines"]
    browser.wait(
        "a badge per machine",
        lambda: badges(browser, rows["two machines"]) == [["machine", machine[1]], ["machine", "e2e-studio"]],
    )
    # Too narrow for both machines: the first stays whole, and +1 stands for
    # the other, which its tooltip names.
    hover(browser, "#transcript")
    browser.script("document.querySelector('#sidebar').style.width = '150px'")
    browser.wait("the +N badge", lambda: browser.script(
        "const m = document.querySelector(arguments[0] + ' [data-badge=more]');"
        "return !!m && !m.hidden ? [m.textContent, m.title] : null", rows["two machines"]) is not None)
    more, more_title = browser.script(
        "const m = document.querySelector(arguments[0] + ' [data-badge=more]'); return [m.textContent, m.title]",
        rows["two machines"],
    )
    assert re.fullmatch(r"\+[12]", more) and "e2e-studio" in more_title, (more, more_title)
    assert browser.script(MACHINES_WHOLE, rows["two machines"]), "a machine badge is cut"
    browser.shot("badges-more")
    browser.script("document.querySelector('#sidebar').style.width = ''")
    print("a line too narrow for its machines shows only whole ones, then", more, "for", more_title)
    # One attachment shows its machine, now the studio, and its workspace.
    browser.wait("alt on the studio", lambda: badges(browser, rows["one"]) == [["machine", "e2e-studio"], ["workspace", "elsewhere"]])
    tooltip = browser.script(TOOLTIP, rows["two machines"])
    assert "e2e-studio · alt" in tooltip and "~/elsewhere" in tooltip, tooltip
    assert "%s · local · ~/workspace" % machine[1] in tooltip, tooltip
    # Machine badges carry the machine's OS icon.
    assert count(browser, rows["two machines"] + " [data-badge=machine] svg") == 2
    browser.shot("badges")
    # The bottom bar and the runtime cards mark alt with a dot.
    click_row(browser, rows["one"] + " [data-session]")
    browser.wait("the alt session", lambda: count(browser, '#places [data-runtime-dot="alt"]') == 1)
    open_cards(browser)
    for name, is_open in browser.script(
        "return [...document.querySelectorAll('#new-session [data-group]')].map((g) => [g.dataset.group, g.dataset.open])"
    ):
        if is_open != "true":
            browser.click('#new-session [data-group-toggle="%s"]' % name)
    browser.wait("alt's card dot", lambda: count(browser, '#new-session [data-runtime-dot="alt"]') == 1)
    browser.shot("badges-cards")
    close_sheet(browser)
    click_row(browser, rows["two machines"] + " [data-session]")
    browser.wait("the session", lambda: count(browser, OPEN_SESSION_ROW) == 1)
    subprocess.run([COOKIE, "machine", "unassign", "alt"], check=True, env=dict(os.environ, HOME=HOME),
                   stdout=subprocess.DEVNULL)
    # Back on this machine, the session's two runtimes share its badge.
    browser.wait(
        "alt back on this machine",
        lambda: badge_kinds(browser, rows["two machines"]) == ["machine", "workspace"],
    )
    # A narrowing sidebar: the workspaces give way first, down to "…";
    # a machine's name is never cut, and the time stays whole.
    hover(browser, "#transcript")
    cut_at = None
    for width in range(288, 119, -12):
        browser.script("document.querySelector('#sidebar').style.width = arguments[0] + 'px'", width)
        time.sleep(0.25)
        whole, path_cut, time_whole = browser.script(LINE_STATE, rows["two machines"])
        assert whole and time_whole, (width, whole, time_whole)
        if path_cut and cut_at is None:
            cut_at = width
            browser.shot("badges-narrow")
    assert cut_at is not None, "the workspaces were never cut"
    print("a narrowing sidebar cuts the workspaces from %d px; machine names and the time stay whole" % cut_at)
    browser.script("document.querySelector('#sidebar').style.width = ''")
    subprocess.run([COOKIE, "machine", "forget", "e2e-studio"], check=True, env=dict(os.environ, HOME=HOME),
                   stdout=subprocess.DEVNULL)
    print("badges: none, one machine and its workspaces, two machines; names stay whole")


def renaming(browser):
    """Renaming a session: the title bar's title edits in place (Enter
    saves, Escape keeps it), ⋮ › Rename does the same, the row's ⋮ ›
    Rename turns the row's title into a field, and an emptied field offers
    the automatic title."""
    session = open_session_id(browser)
    row = 'aside [data-session-row="%s"]' % session
    before = browser.text("#session-title")
    # The title is a button; a click makes it a field holding the title.
    browser.click("#session-title [data-title-edit]")
    browser.wait("the title field", lambda: count(browser, "#session-title-field") == 1)
    # It holds the title; an untitled session's is empty.
    assert browser.script("return document.querySelector('#session-title-field').value") in (before, "")
    # The field takes focus a frame after it appears.
    browser.wait("the title field's focus", lambda: browser.script(
        "return document.activeElement.id") == "session-title-field")
    browser.type("#session-title-field", "Scratch" + ESCAPE)
    browser.wait("the title again", lambda: count(browser, "#session-title-field") == 0)
    assert browser.text("#session-title") == before
    browser.click("#session-title [data-title-edit]")
    browser.wait("the title field", lambda: count(browser, "#session-title-field") == 1)
    set_text(browser, "#session-title-field", "Badges and titles")
    browser.shot("rename-title-bar")
    browser.type("#session-title-field", ENTER)
    browser.wait("the new title", lambda: browser.text("#session-title") == "Badges and titles")
    browser.wait("the row's new title", lambda: browser.text(row + " [data-session-title]") == "Badges and titles")
    print("renamed the session from its title bar")
    # ⋮ › Rename opens the same field; emptied, it offers the automatic title.
    menu(browser, "rename")
    browser.wait("the title field", lambda: count(browser, "#session-title-field") == 1)
    assert count(browser, "[data-title-reset]") == 0
    set_text(browser, "#session-title-field", "")
    browser.wait("the automatic title button", lambda: count(browser, "[data-title-reset]") == 1)
    browser.shot("rename-title-bar-empty")
    browser.click("[data-title-reset]")
    browser.wait("the automatic title", lambda: browser.text("#session-title") not in ("Badges and titles", ""))
    print("⋮ › Rename and the automatic title:", browser.text("#session-title"))

    # The row's ⋮ › Rename turns its title into a field.
    hover(browser, "#transcript")
    original = browser.text(row + " [data-session-title]")
    row_action(browser, row, "rename")
    field = row + " [data-rename-field]"
    browser.wait("the row's field", lambda: count(browser, field) == 1)
    browser.wait("the field's focus", lambda: browser.script(
        "return document.activeElement === document.querySelector(arguments[0])", field))
    browser.type(field, "Nope" + ESCAPE)
    browser.wait("the row again", lambda: count(browser, field) == 0)
    assert browser.text(row + " [data-session-title]") == original
    row_action(browser, row, "rename")
    browser.wait("the row's field", lambda: count(browser, field) == 1)
    set_text(browser, field, "Renamed from its row")
    browser.shot("rename-row")
    browser.type(field, ENTER)
    browser.wait("the row's new title", lambda: browser.text(row + " [data-session-title]") == "Renamed from its row")
    browser.wait("the title bar's", lambda: browser.text("#session-title") == "Renamed from its row")
    # Emptied, the row offers the automatic title.
    row_action(browser, row, "rename")
    browser.wait("the row's field", lambda: count(browser, field) == 1)
    set_text(browser, field, "")
    browser.wait("the automatic title button", lambda: count(browser, row + " [data-rename-reset]") == 1)
    browser.shot("rename-row-empty")
    browser.click(row + " [data-rename-reset]")
    browser.wait("the automatic title", lambda: browser.text(row + " [data-session-title]") != "Renamed from its row")
    print("renamed the session from its row's ⋮, and back to its automatic title")


def desktop_layout(browser):
    """The sidebar's views, the session menu, the sidebar toggle, the theme
    toggle, and the bottom bar's pickers."""
    # The sidebar switches views and marks the one shown, beside every
    # view; Back returns to the conversation.
    for name in ("agents", "settings", "machines", "memory", "cron"):
        view(browser, name)
        current = browser.script(
            "return document.querySelector('#sidebar [data-view][aria-current=page]').dataset.view"
        )
        assert current == name, (current, name)
        if name == "settings":
            # Settings takes the sidebar's place on a desktop, with Back
            # to the sessions (docs/site/specs/web-polish.md, P6).
            assert not shown(browser, "#sidebar"), "the sidebar beside Settings"
            assert shown(browser, "#page [data-settings-back]"), "no way back from Settings"
            # There the sidebar button hides and shows the section list.
            browser.click("#page [data-sidebar-toggle]")
            browser.wait("the sections hidden", lambda: not shown(browser, "[data-settings-sections]"))
            browser.click("#page [data-sidebar-toggle]")
            browser.wait("the sections back", lambda: shown(browser, "[data-settings-sections]"))
        else:
            assert shown(browser, "#sidebar"), "the sidebar left beside %s" % name
        assert not shown(browser, "#composer-box"), "the composer outside Chat"
    # The composer's box, not its text box: the session open from the
    # scenario before may be a read-only snapshot, whose box shows why in
    # place of the text box.
    browser.script("history.back()")
    browser.wait("Back to the conversation", lambda: page_view(browser) == "chat" and shown(browser, "#composer-box"))
    print("the sidebar switches views and marks the current one; Back returns to the conversation")
    browser.shot("sidebar-views")

    # The ⋮ menu: every session command by name, icon, and description, no
    # slash syntax; each opens a sheet.
    new_session(browser)
    browser.click("button[aria-label=Commands]")
    browser.wait("the session menu", lambda: count(browser, "#sheet [data-command]") > 0)
    entries = browser.script(
        "return [...document.querySelectorAll('#sheet [data-command]')].map((b) =>"
        " [b.dataset.command, b.innerText, b.querySelector('svg') !== null])"
    )
    names = [entry[0] for entry in entries]
    # The session's actions, then what opens in the session panel
    # (docs/site/specs/web-polish.md, P4).
    assert names == [
        "rename", "compact", "share", "copy-id", "schedule", "webhook", "preset", "goal", "skills", "background", "schedules",
        "webhooks", "forwards", "files", "runtime", "permissions", "usage", "events",
    ], names
    for name, text, icon in entries:
        assert icon and "/" not in text, (name, text, icon)
    # Each entry says what it does in its tooltip.
    assert all(browser.script(
        "return [...document.querySelectorAll('#sheet [data-command]')].map((b) => b.title !== '')"
    )), "an entry has no description"
    browser.shot("session-menu")
    close_sheet(browser)
    click_row(browser, "aside nav[aria-label=Sessions] [data-session]")
    browser.wait("an open session", lambda: browser.text("#session-title") != "New session")
    # Rename edits the title in place (renaming), Schedule a prompt opens
    # the job form (cron), Add a webhook its form (webhooks), and share its
    # dialog, and Copy session ID copies; the others open sheets.
    for name in [name for name in names[1:] if name not in ("schedule", "webhook", "share", "copy-id")]:
        menu(browser, name)
        browser.wait("the %s sheet" % name, lambda: count(browser, "#sheet [data-command]") == 0 and count(browser, "#sheet") == 1)
        assert page_view(browser) == "chat"
        if name == "usage":
            figures = cache_hit_rate(browser)
            browser.shot("usage-sheet")
            print("the usage sheet shows the prompt-cache hit rate:", figures["cache hit rate"])
        close_sheet(browser)
    print("the ⋮ menu lists the session's commands by name, and each opens its sheet")

    # The sidebar toggle hides the sessions on a desktop, and the browser
    # remembers it.
    assert shown(browser, "#sidebar")
    browser.click("main [data-sidebar-toggle]")
    browser.wait("the hidden sidebar", lambda: not shown(browser, "#sidebar"))
    browser.go(LINK)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    time.sleep(0.5)
    assert not shown(browser, "#sidebar"), "the hidden sidebar came back on a reload"
    assert browser.script("return document.querySelector('main [data-sidebar-toggle]').getAttribute('aria-expanded')") == "false"
    browser.shot("sidebar-hidden")
    browser.click("main [data-sidebar-toggle]")
    browser.wait("the sidebar", lambda: shown(browser, "#sidebar"))
    browser.go(LINK)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the sidebar after a reload", lambda: shown(browser, "#sidebar"))
    print("the sidebar toggles and the choice outlasts a reload")

    # The theme button at the sidebar's foot cycles system, light, and
    # dark.
    theme = "#sidebar button[aria-label=Theme]"
    assert browser.script(
        "const r = document.querySelector('#sidebar').getBoundingClientRect();"
        "const t = document.querySelector(arguments[0]).getBoundingClientRect();"
        "return r.bottom - t.bottom < 24",
        theme,
    ), "the theme button is not at the sidebar's foot"
    seen = []
    for _ in range(3):
        browser.click(theme)
        name = browser.script("return document.querySelector(arguments[0]).dataset.theme", theme)
        dark = browser.script("return document.documentElement.classList.contains('dark')")
        if name in ("light", "dark"):
            assert dark == (name == "dark"), (name, dark)
        seen.append(name)
    assert sorted(seen) == ["dark", "light", "system"], seen
    assert count(browser, "header button[aria-label=Theme]") == 0, "the header kept a theme button"
    print("the sidebar's theme button cycles", " → ".join(seen))

    # The bottom bar's pickers.
    click_row(browser, "aside nav[aria-label=Sessions] [data-session]")
    browser.wait("an open session", lambda: browser.text("#session-title") != "New session")
    browser.click("#agent-chip")
    browser.wait("the agent picker", lambda: "primary" in browser.text("#sheet"))
    browser.shot("agent-picker")
    browser.click("#sheet h2 ~ button")
    browser.click("#model-chip")
    browser.wait("the model picker", lambda: "Scripted Model" in browser.text("#sheet"))
    clicked = browser.script(
        "const row = [...document.querySelectorAll('#sheet [data-model-list] [data-model]')]"
        ".find((row) => row.innerText.includes('Scripted Model'));"
        "if (row) { row.click(); } return !!row"
    )
    assert clicked, "the model picker lists no Scripted Model row"
    browser.wait("the picked model", lambda: count(browser, "#sheet") == 0)
    assert "Scripted Model" in browser.text("#model-chip"), browser.text("#model-chip")
    # The title bar shows the session's ID, which copies on a click.
    session = open_session_id(browser)
    chip = "main [data-session-ids] [data-copy-id=session]"
    browser.wait("the session's ID", lambda: count(browser, chip) == 1)
    assert browser.script("return document.querySelector(arguments[0]).textContent", chip).strip() == session
    assert count(browser, "main [data-session-ids] [data-copy-id=handle]") == 0, "a root session has a handle"
    browser.click(chip)
    browser.wait("the copy said", lambda: "Session ID copied" in browser.text("#status")
                 or "does not let the page copy" in browser.text("#status"))
    # The session panel's heading has it too.
    menu(browser, "usage")
    browser.wait("the panel's ID", lambda: count(browser, "#sheet [data-session-ids] [data-copy-id=session]") == 1)
    close_sheet(browser)
    title_bar_ids_fit(browser)
    # The model menu's search takes the keys at once on a desktop, filters
    # the list, and Enter chooses the first match.
    browser.click("#model-chip")
    browser.wait("the search field", lambda: browser.script(
        "return document.activeElement && document.activeElement.hasAttribute('data-model-search')"
    ))
    set_text(browser, "#sheet [data-model-search]", "no such model")
    browser.wait("no match", lambda: count(browser, "#sheet [data-model-none]") == 1)
    set_text(browser, "#sheet [data-model-search]", "scripted")
    browser.wait("the match", lambda: count(browser, "#sheet [data-model-list] [data-model]") >= 1
                 and count(browser, "#sheet [data-model-none]") == 0)
    assert count(browser, "#sheet [data-model-list] mark") >= 1, "the match is not marked"
    browser.type("#sheet [data-model-search]", ENTER)
    browser.wait("Enter chooses it", lambda: count(browser, "#sheet") == 0)
    assert "Scripted Model" in browser.text("#model-chip"), browser.text("#model-chip")
    # The mode chip opens a picker of every mode; a click sets one.
    assert count(browser, "#permission-mode svg") == 2, "the mode chip has no chevron"
    for mode in ("auto-approve-n", "auto-approve-y", "ask", "yolo", "auto-approve"):
        browser.click("#permission-mode")
        browser.wait("the mode picker", lambda: count(browser, "#sheet [data-mode]") == 5)
        assert "loop guard" in browser.text("#sheet"), browser.text("#sheet")
        if mode == "auto-approve-n":
            browser.shot("mode-picker")
        browser.click('#sheet [data-mode="%s"]' % mode)
        browser.wait("the %s mode" % mode, lambda: count(browser, "#sheet") == 0)
        browser.wait(
            "the chip's %s" % mode,
            lambda: browser.script("return document.querySelector('#permission-mode').dataset.mode") == mode,
        )
        browser.click("#permission-mode")
        browser.wait("the picker again", lambda: count(browser, "#sheet [data-mode]") == 5)
        assert browser.script(
            "return document.querySelector('#sheet [data-mode=\"' + arguments[0] + '\"]').getAttribute('aria-pressed')", mode
        ) == "true", "%s is not checked" % mode
        close_sheet(browser)
    assert count(browser, "#mode-toast") == 0
    # Escape closes a chip's menu and gives the focus back to its chip.
    browser.click("#model-chip")
    browser.wait("the model picker", lambda: count(browser, "#sheet") == 1)
    browser.type("#model-chip", ESCAPE)
    browser.wait("Escape to close the picker", lambda: count(browser, "#sheet") == 0)
    assert browser.script("return document.activeElement.id") == "model-chip", "the focus left the chip"
    print("the bottom bar's agent, model, and mode pickers work, and Escape closes them")


def keys(browser, *pressed):
    """Presses each of `pressed` in turn, a key or a tuple of keys held
    together, wherever the focus is, as a keyboard would."""
    actions = []
    for press in pressed:
        press = press if isinstance(press, tuple) else (press,)
        actions += [{"type": "keyDown", "value": key} for key in press]
        actions += [{"type": "keyUp", "value": key} for key in reversed(press)]
    perform(browser, [{"type": "key", "id": "keyboard", "actions": actions}])


def sheet_focus(browser):
    """A keyboard opens a sheet and works in it: Enter on ⋮ opens the
    session's commands with the focus in them, which says it is modal; Tab
    and Shift+Tab go round inside it, never to the transcript behind; and
    Escape, or ×, closes it and gives the focus back to ⋮."""
    TAB, SHIFT = "\ue004", "\ue008"
    new_session(browser)
    send(browser, "hello")
    idle(browser, text="hello")
    commands = "main button[aria-label=Commands]"
    inside = lambda: browser.script(
        "const s = document.querySelector('#sheet'); return !!s && s.contains(document.activeElement)"
    )
    on_commands = lambda: browser.script("return document.activeElement.matches(arguments[0])", commands)
    for close in ("escape", "button"):
        browser.script("document.querySelector(arguments[0]).focus()", commands)
        keys(browser, ENTER)
        browser.wait("the commands", lambda: count(browser, "#sheet") == 1)
        browser.wait("the focus in the sheet", inside)
        assert browser.script("return document.querySelector('#sheet').getAttribute('aria-modal')") == "true"
        for press in [TAB] * 12 + [(SHIFT, TAB)] * 4:
            keys(browser, press)
            assert inside(), "Tab left the sheet for %s" % browser.script(
                "return document.activeElement.outerHTML.slice(0, 120)"
            )
        if close == "escape":
            keys(browser, ESCAPE)
        else:
            browser.click("#sheet button[aria-label=Close]")
        browser.wait("the sheet closed", lambda: count(browser, "#sheet") == 0)
        browser.wait("the focus back on the commands button", on_commands)
    print("a sheet takes the focus, keeps Tab inside, and gives the focus back")


def phone_layout():
    """The phone's levels (the sidebar as the page, a view's list, an item open
    on the whole screen), Back, the bottom sheets, the mode picker, and the
    bottom bar that gives way to the keyboard. A page opened on a phone
    shows its sessions first, over a new session."""
    phone = Browser()
    try:
        phone.phone(390, 844)
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.wait("the sessions first", lambda: count(phone, "#sidebar [data-session]") > 0)
        assert "New session" in phone.script("return document.querySelector('main h1, main header').textContent"), "no new session under the sessions"
        phone.shot("phone-opens-on-sessions")
        phone.script("document.querySelector('#sidebar [data-sidebar-toggle]').click()")
        phone.wait("the sessions closed", lambda: count(phone, SESSIONS_PAGE) == 0)
        print("phone: the page opens on its sessions, over a new session")
        phone.shot("phone-fresh-connect")
        # A pinch zoom magnifies the page: the frame keeps its height,
        # rather than laying itself out again at the zoomed viewport's.
        app_height = lambda: phone.script(
            "return getComputedStyle(document.documentElement).getPropertyValue('--app-height')"
        )
        before = app_height()
        phone.cdp("Emulation.setPageScaleFactor", {"pageScaleFactor": 2})
        phone.wait("the zoom", lambda: phone.script("return visualViewport.scale") > 1.5)
        time.sleep(0.3)
        assert app_height() == before, "zooming made the frame %s, from %s" % (app_height(), before)
        phone.cdp("Emulation.setPageScaleFactor", {"pageScaleFactor": 1})
        phone.wait("the zoom's end", lambda: phone.script("return visualViewport.scale") == 1)
        print("phone: a pinch zoom keeps the frame's height")
        # The sidebar button shows the sidebar as the page; Back closes it.
        phone.click("main [data-sidebar-toggle]")
        # Its tab bar: Chats (the sessions) first, the views under More.
        phone.wait("the sidebar", lambda: count(phone, SESSIONS_PAGE) == 1 and shown(phone, "#sidebar [data-phone-tabs]"))
        assert shown(phone, "#sidebar nav[aria-label=Sessions]"), "the Chats tab shows no sessions"
        assert not shown(phone, "#sidebar [data-view=agents]"), "the Chats tab shows the views"
        phone.shot("phone-sidebar")
        phone.click("#sidebar [data-phone-tab=more]")
        phone.wait("the More tab", lambda: shown(phone, "#sidebar [data-view=agents]") and not shown(phone, "#sidebar nav[aria-label=Sessions]"))
        phone.shot("phone-sidebar-more")
        phone.click("#sidebar [data-phone-tab=chats]")
        phone.wait("the Chats tab", lambda: shown(phone, "#sidebar nav[aria-label=Sessions]"))
        phone.script("history.back()")
        phone.wait("Back closing the sidebar", lambda: count(phone, SESSIONS_PAGE) == 0)

        # A view with a list shows the list; an item opens on the whole
        # screen, and the sidebar button (or Back) returns to the list;
        # Back from the list returns to the conversation.
        agent = '#agents-sidebar [data-config-path="agents/helper.md"]'
        view(phone, "agents")
        phone.wait("the agents", lambda: shown(phone, agent) and count(phone, SESSIONS_PAGE) == 0)
        assert count(phone, "#config-text") == 0, "opening Agents opened an agent"
        phone.click(agent + " button")
        phone.wait("the agent", lambda: shown(phone, "#agent-name") and not shown(phone, agent))
        phone.shot("phone-agent-open")
        phone.click("#page [data-sidebar-toggle]")
        phone.wait("back up to the agents", lambda: shown(phone, agent) and count(phone, "#config-text") == 0)
        phone.click(agent + " button")
        phone.wait("the agent again", lambda: shown(phone, "#agent-name"))
        phone.script("history.back()")
        phone.wait("Back closing the agent", lambda: count(phone, "#config-text") == 0 and shown(phone, agent))
        phone.script("history.back()")
        phone.wait("Back leaving Agents", lambda: page_view(phone) == "chat")
        print("phone: the sidebar as the page, a view's list, its items, and Back through them")

        # Settings: the section list, then a section; Back leaves it.
        view(phone, "settings")
        phone.wait("the settings view", lambda: shown(phone, "[data-section=providers]") and count(phone, "[data-section-body]") == 0)
        phone.click("#page [data-section=configuration]")
        phone.wait("the section", lambda: shown(phone, "[data-section-body=configuration]"))
        phone.script("history.back()")
        phone.wait("Back leaving the section", lambda: shown(phone, "[data-section=providers]"))
        view(phone, "chat")

        # A subagent's title bar: ‹ goes back to its parent.
        phone.click("main [data-sidebar-toggle]")
        phone.click("#sidebar [data-new-session]")
        phone.wait("the new session", lambda: page_view(phone) == "chat" and count(phone, SESSIONS_PAGE) == 0)
        # The cards, in the "Runs on" panel under the chips, stack in one
        # column above the composer, which stays at the foot.
        show_cards(phone)
        phone.wait("the cards", lambda: count(phone, "#new-session [data-card]") > 1 and count(phone, "#composer") == 1)
        phone.click(card("local/coding") + " [data-card-toggle]")
        phone.wait("the workspace field", lambda: count(phone, card("local/coding") + " [data-workspace-field]") == 1)
        lefts = phone.script(
            "return [...new Set([...document.querySelectorAll('#new-session [data-card]')]"
            ".map((c) => Math.round(c.getBoundingClientRect().left)))]"
        )
        assert len(lefts) == 1, "the cards are not one column: %s" % lefts
        foot = phone.script(
            "return innerHeight - document.querySelector('#composer-box').getBoundingClientRect().bottom"
        )
        assert 0 <= foot < 120, "the composer is %s px above the foot" % foot
        heights = phone.script(
            "return [...document.querySelectorAll('#new-session [data-workspace-field]')].map((f) => f.getBoundingClientRect().height)"
        )
        assert heights and min(heights) >= 44, heights
        phone.shot("phone-cards")
        print("phone: the cards stack in one column above the composer")
        select_local(phone)
        send(phone, "delegate the work")
        phone.wait("the delegation", lambda: "The tool ran." in phone.text("#transcript"), timeout=60)
        root_title = phone.text("#session-title")
        phone.click("#transcript [data-delegate] [data-action=open-session]")
        phone.wait("the child", lambda: "helper" in phone.text("#session-title"))
        assert shown(phone, "[data-crumb-back]") and not shown(phone, "main nav[aria-label=Path]")
        phone.shot("phone-subagent")
        phone.click("[data-crumb-back]")
        phone.wait("the parent", lambda: phone.text("#session-title") == root_title)
        print("phone: a subagent's ‹ goes back to its parent")

        # A long press on a session row offers to delete it, and never opens
        # it; a scroll cancels the press.
        phone.click("main [data-sidebar-toggle]")
        phone.click("#sidebar [data-new-session]")
        select_local(phone)
        send(phone, "hello there")
        phone.wait("the answer", lambda: answers(phone) >= 1)
        idle(phone)
        doomed = phone.script(
            "return document.querySelector('aside [data-session-row] [aria-current=true]').dataset.session"
        )
        phone.click("main [data-sidebar-toggle]")
        click_row(phone, "#sidebar nav[aria-label=Sessions] [data-session]:not([aria-current])")
        phone.wait("another session", lambda: count(phone, SESSIONS_PAGE) == 0 and phone.text("#transcript") != "")
        opened = phone.text("#session-title")
        phone.click("main [data-sidebar-toggle]")
        row = '#sidebar [data-session="%s"]' % doomed
        phone.wait("the sessions", lambda: count(phone, row) == 1)
        assert not shown(phone, '#sidebar [data-session-row="%s"] [data-row-actions] [data-row-menu]' % doomed), \
            "the hover ⋮ shows on a phone"
        long_press(phone, row, drag=40)
        time.sleep(0.3)
        assert count(phone, "#sidebar [data-delete-actions]") == 0, "a scroll still revealed the delete"
        long_press(phone, row)
        phone.wait("the delete action", lambda: count(phone, "#sidebar [data-delete-actions]") == 1)
        title = phone.script("return document.querySelector('#session-title').textContent")
        assert count(phone, SESSIONS_PAGE) == 1 and title == opened, "the long press opened the session"
        phone.shot("phone-delete-revealed")
        # The long press offers Rename too, which makes the title a field.
        phone.click("#sidebar [data-reveal-item=rename]")
        phone.wait("the row's field", lambda: count(phone, '#sidebar [data-rename-field="%s"]' % doomed) == 1)
        phone.shot("phone-rename-row")
        phone.type('#sidebar [data-rename-field="%s"]' % doomed, "Doomed" + ENTER)
        phone.wait("the renamed row", lambda: phone.text('#sidebar [data-session-row="%s"] [data-session-title]' % doomed) == "Doomed")
        long_press(phone, row)
        phone.wait("the delete action", lambda: count(phone, "#sidebar [data-delete-actions]") == 1)
        phone.click("#sidebar [data-reveal-item=delete]")
        phone.wait("the confirmation", lambda: count(phone, "#sidebar [data-delete-confirm-box]") == 1)
        phone.shot("phone-delete-confirm")
        phone.click('#sidebar [data-delete-confirm="%s"]' % doomed)
        phone.wait("the deleted row", lambda: count(phone, row) == 0, timeout=30)
        print("phone: a long press offers the delete without opening the session; a scroll cancels it")
        phone.script("document.querySelector('#sidebar [data-sidebar-toggle]').click()")

        # Back to Chat and the latest session, from the sessions. A tap on
        # the open session's own row switches its subagent tree instead,
        # and leaves the sessions open.
        phone.click("main [data-sidebar-toggle]")
        phone.wait("the sessions", lambda: count(phone, "#sidebar nav[aria-label=Sessions] [data-session]") > 0)
        latest = "#sidebar nav[aria-label=Sessions] [data-session]"
        if phone.script("return document.querySelector(arguments[0]).getAttribute('aria-current')", latest) == "true":
            phone.script("document.querySelector('#sidebar [data-sidebar-toggle]').click()")
        else:
            click_row(phone, latest)
        phone.wait("the transcript", lambda: page_view(phone) == "chat" and phone.text("#transcript") != "")
        phone.wait("the closed sessions", lambda: count(phone, SESSIONS_PAGE) == 0)
        # The composer's chips: one row.
        middles = phone.script(
            "return [...document.querySelectorAll('#status-bar > *')]"
            ".filter((e) => e.getClientRects().length)"
            ".map((e) => { const r = e.getBoundingClientRect(); return Math.round(r.top + r.height / 2); })"
        )
        assert max(middles) - min(middles) <= 1, "the chips wrap: %s" % middles
        # A picker rises from the bottom.
        phone.click("#model-chip")
        phone.wait("the model sheet", lambda: "Scripted Model" in phone.text("#sheet"))
        # The model's full key, as an agent document writes it, in its
        # row's tooltip (docs/site/specs/web-polish.md, P4).
        assert "custom.local/test" in phone.script(
            "return [...document.querySelectorAll('#sheet [data-model]')].map((e) => e.title)"
        )
        assert phone.script(
            "const sheet = document.querySelector('#sheet'); return sheet.scrollWidth <= sheet.clientWidth + 1"
        ), "the model sheet scrolls sideways"
        # It rises into place.
        rect = lambda: phone.script(
            "const r = document.querySelector('#sheet').getBoundingClientRect(); return [r.top, r.bottom, innerHeight]"
        )
        phone.wait("a bottom sheet", lambda: rect()[0] > 40 and abs(rect()[1] - rect()[2]) <= 2)
        phone.shot("phone-bottom-sheet")
        close_sheet(phone)
        # A phone's one chip opens one sheet for the agent, the model, and
        # the mode (docs/site/specs/web-polish.md, P7).
        assert not shown(phone, "#permission-mode") and not shown(phone, "#agent-chip")
        phone.click("#model-chip")
        phone.wait("the mode sheet", lambda: count(phone, "#sheet [data-mode]") == 5)
        phone.wait("the mode picker as a bottom sheet", lambda: abs(rect()[1] - rect()[2]) <= 2)
        phone.shot("phone-mode-picker")
        phone.click('#sheet [data-mode="ask"]')
        phone.wait("the ask mode", lambda: "ask" in phone.script("return document.querySelector('#permission-mode').getAttribute('aria-label')"))
        phone.click("#model-chip")
        # Once it has risen, so the click lands on the row, not where it was.
        phone.wait("the mode sheet again", lambda: count(phone, "#sheet [data-mode]") == 5)
        phone.wait("the mode sheet in place again", lambda: abs(rect()[1] - rect()[2]) <= 2)
        phone.click('#sheet [data-mode="auto-approve"]')
        phone.wait("the default mode", lambda: count(phone, "#sheet") == 0)
        # The ⋮ menu and its sheets rise from the bottom too.
        for name, field in (("compact", "#compact-focus"), ("goal", "#goal-input")):
            menu(phone, name)
            phone.wait("the %s sheet" % name, lambda: count(phone, field) == 1)
            phone.wait("the %s sheet as a bottom sheet" % name, lambda: abs(rect()[1] - rect()[2]) <= 2)
            phone.shot("phone-%s-sheet" % name)
            close_sheet(phone)
        menu(phone, "usage")
        cache_hit_rate(phone)
        phone.shot("phone-usage-sheet")
        close_sheet(phone)
        print("phone: the bottom bar is one row; pickers and the menu's sheets are bottom sheets")
        # The keyboard's room: the bar hides while the composer has focus.
        phone.script("document.querySelector('#composer').focus()")
        phone.wait("the hidden bar", lambda: not shown(phone, "#status-bar"))
        # The actions keep their corner without the bar beside them.
        gap = phone.script(
            "const b = document.querySelector('#composer-box').getBoundingClientRect();"
            "const a = document.querySelector('[data-composer-actions]').getBoundingClientRect();"
            "return Math.round(b.right - a.right)"
        )
        assert 0 <= gap <= 16, "the send button left the right corner: %s px from it" % gap
        phone.shot("phone-composer-focused")
        phone.script("document.querySelector('#composer').blur()")
        phone.wait("the bar again", lambda: shown(phone, "#status-bar"))
        print("phone: the bottom bar gives way to the composer's keyboard")
    finally:
        phone.close()


PHONES = [("phone-360", 360, 640), ("phone-390", 390, 844), ("phone-landscape", 844, 390)]

# Every interactive element the page shows (except text links inside
# rendered text) that the screen's edge cuts off or that is under the 44 px
# a finger needs.
SMALL_TARGETS = """
const small = [];
for (const element of document.querySelectorAll(
    'button, select, textarea, input:not([type=hidden]):not([type=file]), summary, a[href]')) {
  if (element.closest('.markdown') || element.offsetParent === null) continue;
  // Hidden but laid out, as a closed search box or filter is: no target.
  if (getComputedStyle(element).visibility === 'hidden') continue;
  const rect = element.getBoundingClientRect();
  if (rect.width === 0 || rect.height === 0) continue;
  // A control smaller than a finger may reach further with an invisible
  // ::before (.hit-area): measure what a finger hits.
  let hit = rect;
  if (element.classList.contains('hit-area')) {
    const before = getComputedStyle(element, '::before');
    const reach = (side) => Math.max(0, -parseFloat(before[side]) || 0);
    hit = {
      width: rect.width + reach('left') + reach('right'),
      height: rect.height + reach('top') + reach('bottom'),
    };
  }
  // Cut off by the edge of the screen, which `overflow: hidden` hides; one
  // in a strip that scrolls sideways (the session panel's tabs) scrolls
  // into reach.
  let scroller = element.parentElement;
  while (scroller && !(['auto', 'scroll'].includes(getComputedStyle(scroller).overflowX)
      && scroller.scrollWidth > scroller.clientWidth)) scroller = scroller.parentElement;
  if (!scroller && (rect.right > innerWidth + 1 || rect.left < -1)) {
    small.push('cut off: ' + element.tagName.toLowerCase() + ' "'
      + (element.innerText || element.getAttribute('aria-label') || '').slice(0, 30) + '"');
    continue;
  }
  const tooShort = hit.height < 44;
  const tooNarrow = element.tagName === 'BUTTON' && hit.width < 44;
  if (tooShort || tooNarrow) {
    small.push(element.tagName.toLowerCase() + (element.id ? '#' + element.id : '') + ' "'
      + (element.innerText || element.value || element.getAttribute('aria-label') || '').slice(0, 30)
      + '" ' + Math.round(hit.width) + 'x' + Math.round(hit.height));
  }
}
return [...new Set(small)];
"""

OVERFLOW = """
const page = document.documentElement.scrollWidth - document.documentElement.clientWidth;
let inner = 0;
for (const id of ['#sheet', '#page [data-page-body]', '#sidebar nav[aria-label=Sessions]']) {
  for (const e of document.querySelectorAll(id)) inner = Math.max(inner, e.scrollWidth - e.clientWidth);
}
return Math.max(page, inner);
"""

# What the audit opens at each size: the chat's sheets by their commands,
# the ⋮ menu and the sessions by a click, then every view, Settings section,
# and editor by a script click (a phone's sidebar hides beside a transcript).
SHEETS = [
    ("agent", ["#agent-chip"]),
    ("model", ["#model-chip"]),
    ("modes", ["#permission-mode"]),
] + [
    (name, ["main button[aria-label=Commands]", "#sheet [data-command=%s]" % name])
    for name in ("compact", "goal", "skills", "background", "schedules", "webhooks", "runtime", "permissions", "usage", "events", "preset")
]
SCRIPTED = [
    ("view-%s" % name, ["#sidebar [data-view=%s]" % name])
    for name in ("agents", "skills", "mcp", "settings", "machines", "memory", "cron", "webhooks")
] + [
    ("cron-form", ["#sidebar [data-view=cron]", "#cron-new"]),
    ("webhook-form", ["#sidebar [data-view=webhooks]", "#webhook-new"]),
] + [
    ("new-session-cards", ["[data-new-session]"]),
] + [
    ("settings-%s" % section, ["#sidebar [data-view=settings]", "[data-section=%s]" % section])
    for section in ("configuration", "providers", "plugins", "notifications", "display", "browser", "about")
] + [
    ("editor-config", [
        "#sidebar [data-view=settings]", "[data-section=configuration]",
        '[data-config-path="config.toml"] button',
    ]),
    ("editor-agent", ["#sidebar [data-view=agents]", '[data-config-path^="agents/"] button']),
    ("editor-memory", ["#sidebar [data-view=memory]", "#page .memory-row button"]),
    ("agents-open", ["#sidebar [data-view=agents]", '[data-config-path="agents/helper.md"] button']),
    ("agents-list", [
        "#sidebar [data-view=agents]", '[data-config-path="agents/helper.md"] button',
        "#page [data-sidebar-toggle]",
    ]),
    ("machines-add", ["#sidebar [data-view=machines]", "#machines-add"]),
    ("machines-move", [
        "#sidebar [data-view=machines]", '#page [data-row-menu^="runtime:"]',
        "[data-row-menu-list] [data-menu-item=move]",
    ]),
    ("memory-agent", ["#sidebar [data-view=memory]", '[data-memory="agent://helper"] button']),
]


# Whether the page has settled: no finite animation runs and nothing in the
# DOM changed for 300 ms (the first call starts watching).
SETTLED = """
if (window.__lastChange === undefined) {
    window.__lastChange = performance.now();
    new MutationObserver(() => { window.__lastChange = performance.now(); })
        .observe(document, {subtree: true, childList: true, attributes: true, characterData: true});
}
const moving = document.getAnimations().some((a) =>
    a.playState === 'running' && a.effect && a.effect.getComputedTiming().iterations !== Infinity);
return !moving && performance.now() - window.__lastChange >= 300;
"""


def settle(browser, timeout=5):
    """Waits at least 0.3 s, then until the page has settled (SETTLED), for
    at most `timeout` s."""
    time.sleep(0.3)
    deadline = time.time() + timeout
    while not browser.script(SETTLED) and time.time() < deadline:
        time.sleep(0.1)


def phone_audit():
    """Every view, sheet, editor, and the sessions at phone sizes: no
    sideways scroll and touch targets of at least 44 px. Returns what falls
    short."""
    problems = []
    phone = Browser()
    try:
        for name, width, height in PHONES:
            phone.go(LINK)
            phone.wait("the connection", lambda: phone.text("#connected") != "")
            phone.phone(width, height)
            # The most recent session, with tool calls, media, and producers,
            # from the sessions shown as the page.
            phone.click("main [data-sidebar-toggle]")
            phone.wait("the sessions", lambda: count(phone, "#sidebar nav[aria-label=Sessions] [data-session]") > 0)
            # The newest session with a conversation: earlier scenarios
            # leave empty ones too.
            rows = phone.script(
                "return [...document.querySelectorAll('#sidebar nav[aria-label=Sessions] [data-session]')]"
                ".map((r) => r.dataset.session)"
            )
            for session in rows[:8]:
                phone.script(
                    "const d = document.querySelector('#sidebar [data-sidebar-toggle]');"
                    "if (!d) document.querySelector('main [data-sidebar-toggle]').click();"
                )
                phone.script(
                    "document.querySelector('#sidebar [data-session=\"' + arguments[0] + '\"]').click()", session
                )
                deadline = time.time() + 3
                while time.time() < deadline and phone.text("#transcript").strip() == "":
                    time.sleep(0.2)
                if "\n" in phone.text("#transcript").strip():
                    break
            phone.script("const d = document.querySelector('#sidebar [data-sidebar-toggle]'); if (d) d.click()")
            phone.wait("the transcript", lambda: phone.text("#transcript") != "")
            settle(phone)
            views = [("transcript", None)] + SHEETS
            views += [("commands", "menu"), ("sessions", "sessions"), ("subagents", "subagents")] + SCRIPTED
            for view, command in views:
                close_sheet(phone)
                if command == "menu":
                    phone.click("button[aria-label=Commands]")
                elif command == "sessions":
                    phone.click("main [data-sidebar-toggle]")
                elif command == "subagents":
                    # The sessions with the open session's tree expanded.
                    phone.click("main [data-sidebar-toggle]")
                    settle(phone)
                    phone.script(
                        "const row = document.querySelector('#sidebar [data-session][aria-current=true]');"
                        "if (row && row.getAttribute('aria-expanded') !== 'true') row.click()"
                    )
                elif isinstance(command, list):
                    for selector in command:
                        settle(phone)
                        phone.script("document.querySelector(arguments[0]).click()", selector)
                elif command:
                    send(phone, command)
                settle(phone)
                overflow = phone.script(OVERFLOW)
                small = phone.script(SMALL_TARGETS)
                if view == "transcript" and not bubble_aligned(phone):
                    problems.append("%s: the user's bubble is not at the right: %s" % (name, phone.script(BUBBLE)))
                if overflow > 0:
                    problems.append("%s %s: scrolls sideways by %s px" % (name, view, overflow))
                for target in small:
                    problems.append("%s %s: small target %s" % (name, view, target))
                phone.shot("%s-%s" % (name, view))
            close_sheet(phone)
    finally:
        phone.close()
    return problems


# Counts the page's popstate listeners as they come and go from now on.
COUNT_POPSTATE = """
window.popstateListeners = 0;
const add = window.addEventListener.bind(window);
const remove = window.removeEventListener.bind(window);
window.addEventListener = (type, ...rest) => {
  if (type === 'popstate') window.popstateListeners += 1;
  return add(type, ...rest);
};
window.removeEventListener = (type, ...rest) => {
  if (type === 'popstate') window.popstateListeners -= 1;
  return remove(type, ...rest);
};
"""


def reconnects():
    """The page's browser listeners do not pile up across reconnections.
    After several reconnections the page has no more popstate listeners
    than before, and Back moves exactly one step: from an agent to the
    agents' list, not further."""
    phone = Browser()
    try:
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        phone.phone(390, 844)
        with open(os.path.join(HOME, "daemon.pid")) as file:
            daemon = int(file.read())
        visibility = (
            "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
            "document.dispatchEvent(new Event('visibilitychange'))"
        )
        phone.script(COUNT_POPSTATE)
        for round in range(1, 4):
            os.kill(daemon, signal.SIGSTOP)
            try:
                phone.script(visibility, "hidden")
                phone.script(visibility, "visible")
                phone.wait("the reconnect", lambda: "stopped answering" in phone.text("#reconnecting"), timeout=20)
                assert count(phone, "#reconnecting #retry-now") == 1, "the banner has no Retry now"
            finally:
                os.kill(daemon, signal.SIGCONT)
            # Retry now redials without waiting out the backoff.
            phone.script("const retry = document.querySelector('#retry-now'); if (retry) retry.click()")
            phone.wait("the reconnection", lambda: phone.text("#connected") != "", timeout=60)
            print("reconnection", round)
        listeners = phone.script("return window.popstateListeners")
        assert listeners == 0, "%s popstate listeners were added and not removed" % listeners
        agent = '#agents-sidebar [data-config-path="agents/helper.md"]'
        phone.click("main [data-sidebar-toggle]")
        more_tab(phone, "agents")
        phone.click("#sidebar [data-view=agents]")
        phone.wait("the agents", lambda: page_view(phone) == "agents" and shown(phone, agent))
        phone.click(agent + " button")
        phone.wait("the agent", lambda: shown(phone, "#agent-name") and not shown(phone, agent))
        phone.script("history.back()")
        phone.wait("Back to the agents", lambda: count(phone, "#config-text") == 0 and shown(phone, agent))
        time.sleep(1)
        assert page_view(phone) == "agents" and shown(phone, agent), "Back went past the agents' list"
        phone.check()
        print("after reconnections, Back moves one step and no listener is left behind")
    finally:
        phone.close()
    return []


def suspended_tab(browser):
    """A phone suspends a background tab; when it shows again the page
    checks its connection. A daemon that stopped answering (here, paused)
    is reconnected to once it answers again. The page stays mounted, and a
    sheet opened meanwhile stays open and reads its figures once the page
    has reconnected."""
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    visibility = (
        "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
        "document.dispatchEvent(new Event('visibilitychange'))"
    )
    browser.script(WATCH_COMPOSER)
    os.kill(daemon, signal.SIGSTOP)
    try:
        browser.script(visibility, "hidden")
        browser.script(visibility, "visible")
        browser.wait("the reconnect", lambda: "stopped answering" in browser.text("#reconnecting"), timeout=20)
        browser.shot("suspended-reconnecting")
        # The paused daemon holds the page reconnecting: /usage reads
        # nothing on the closed connection and says why.
        menu(browser, "usage")
        browser.wait("the usage sheet", lambda: "Reading usage" in browser.text("#sheet"))
        browser.script("window.__sheet = document.querySelector('#sheet')")
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the reconnection", lambda: browser.text("#connected") != "", timeout=60)
    browser.wait("the restored session", lambda: count(browser, "#reconnecting") == 0, timeout=30)
    cache_hit_rate(browser)
    # The sheet took the focus; the page kept it and the composer mounted.
    composer_kept_focus(browser, "while the tab reconnected", focused=False)
    assert browser.script("return document.querySelector('#sheet') === window.__sheet"), "the open sheet was mounted again"
    close_sheet(browser)
    print("a tab shown again after the daemon stopped answering reconnects, and reads the open sheet again")
    # The open session follows the new connection: a message sent now
    # shows, and so does the reply.
    before = answers(browser)
    send(browser, "after the reconnect")
    browser.wait("the message after the reconnect", lambda: "after the reconnect" in browser.text("#transcript"), timeout=30)
    browser.wait("the reply after the reconnect", lambda: answers(browser) > before, timeout=60)
    idle(browser, "the run after the reconnect")
    print("after the reconnect, the open session shows a new message and its reply")


def kept_page(browser):
    """Waits for the service worker to control the page and to have kept
    index.html, so a reload with the network gone opens from the cache."""
    browser.wait("the service worker", lambda: controlled(browser))
    browser.wait(
        "the kept page",
        lambda: browser.script_async(
            "const done = arguments[arguments.length - 1];"
            "caches.keys().then((names) => Promise.all(names.map((n) => caches.open(n).then((c) => c.keys()))))"
            ".then((lists) => done(lists.flat().some((r) => r.url === arguments[0])))",
            LINK.split("#")[0],
        ),
    )


def without_cache(browser, base):
    """Deletes what the page kept of its sessions in the browser, so the
    next launch has nothing to show before the daemon answers."""
    browser.cdp("Storage.clearDataForOrigin", {"origin": base.rstrip("/"), "storageTypes": "indexeddb"})


def offline_launch():
    """The app opens with its daemon not answering and nothing of its
    sessions kept: a reload opens the page from the service worker's files,
    which says it is waiting for the daemon instead of ending on an error,
    and it connects by itself once the daemon answers."""
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    browser = Browser()
    try:
        browser.go(LINK)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        kept_page(browser)
        base = LINK.split("#")[0]
        without_cache(browser, base)
        os.kill(daemon, signal.SIGSTOP)
        try:
            # Network first within a second, then the kept page; its files
            # are the worker's.
            browser.go(base)
            browser.wait("the waiting screen", lambda: browser.text("#waiting-for-daemon") != "", timeout=60)
            assert count(browser, "#change-daemon") == 1 and count(browser, "#retry-now") == 1
            assert base.replace("http", "ws", 1) + "ws" in browser.text("#waiting-for-daemon")
            assert count(browser, "#composer") == 0
            for scheme in ("dark", "light"):
                browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
                time.sleep(0.5)
                browser.shot("offline-launch-waiting-" + scheme)
            # Still waiting, not ended on an error.
            time.sleep(1)
            assert count(browser, "#waiting-for-daemon") == 1
        finally:
            os.kill(daemon, signal.SIGCONT)
        # Retry now redials at once; otherwise the backoff does.
        browser.script("const retry = document.querySelector('#retry-now'); if (retry) retry.click()")
        browser.wait("the connection once the daemon answers", lambda: browser.text("#connected") != "", timeout=90)
        assert count(browser, "#waiting-for-daemon") == 0
        print("with the daemon not answering the page opens from its files, waits, and connects once it answers")
        # Change leaves the wait for the form.
        without_cache(browser, base)
        os.kill(daemon, signal.SIGSTOP)
        try:
            browser.go(base)
            browser.wait("the waiting screen again", lambda: browser.text("#waiting-for-daemon") != "", timeout=60)
            browser.click("#change-daemon")
            browser.wait("the connect form", lambda: count(browser, "#waiting-for-daemon") == 0 and count(browser, "input[type=url]") == 1)
        finally:
            os.kill(daemon, signal.SIGCONT)
        print("Change leaves the wait for the connect form")
    finally:
        browser.close()


# What the page keeps in its IndexedDB: the daemon records and the session
# copies and index entries, parsed, and the names of the stores.
IDB_DUMP = """
const done = arguments[arguments.length - 1];
const opened = indexedDB.open('cookie-cache');
opened.onerror = () => done(null);
opened.onsuccess = () => {
  const db = opened.result;
  const names = [...db.objectStoreNames];
  const all = (name) => new Promise((resolve) => {
    if (!names.includes(name)) return resolve([]);
    const store = db.transaction(name).objectStore(name);
    const values = store.getAll(), keys = store.getAllKeys();
    let pending = 2;
    const finish = () => { if (--pending === 0) resolve(keys.result.map((k, i) => [k, values.result[i]])); };
    values.onsuccess = finish;
    keys.onsuccess = finish;
  });
  Promise.all([all('daemons'), all('sessions'), all('index'), all('inbox')]).then(([daemons, sessions, index, inbox]) => {
    db.close();
    done({
      stores: names,
      daemons: daemons.map(([key, v]) => ({key, store_id: v.store_id, last_open: v.last_open, list: v.list && JSON.parse(v.list), url: v.url, base: v.base})),
      sessions: sessions.map(([key, v]) => ({key, json: v.copy, copy: JSON.parse(v.copy)})),
      index: index.map(([key, v]) => v),
      inbox: inbox.length,
    });
  });
};
"""

# Records what the page's sockets send and receive of `event.subscribe`.
WIRE = """
(() => {
  const Native = window.WebSocket;
  window.__wire = {subscribes: [], replies: []};
  window.WebSocket = new Proxy(Native, {construct(target, args) {
    const socket = new target(...args);
    const send = socket.send.bind(socket);
    socket.send = (data) => {
      try { const m = JSON.parse(data); if (m.method === 'event.subscribe') window.__wire.subscribes.push(m.params); } catch (e) {}
      return send(data);
    };
    socket.addEventListener('message', (event) => {
      try {
        const m = JSON.parse(event.data);
        if (m.result && Array.isArray(m.result.events)) window.__wire.replies.push({events: m.result.events.length, window: !!m.result.window});
      } catch (e) {}
    });
    return socket;
  }});
})();
"""

# Stores `arguments[0]` as the id the daemon record was kept under, as if
# another daemon had written the copies.
IDB_OTHER_DAEMON = """
const done = arguments[arguments.length - 1];
const opened = indexedDB.open('cookie-cache');
opened.onsuccess = () => {
  const db = opened.result;
  const tx = db.transaction('daemons', 'readwrite');
  const store = tx.objectStore('daemons');
  store.getAllKeys().onsuccess = (e) => {
    for (const key of e.target.result) {
      store.get(key).onsuccess = (g) => { const v = g.target.result; v.store_id = arguments[0]; store.put(v, key); };
    }
  };
  tx.oncomplete = () => { db.close(); done(true); };
};
"""


def idb(browser):
    return browser.script_async(IDB_DUMP)


def offline_cache():
    """The page keeps the session list and recent sessions in the browser. A
    reload with the daemon not answering shows the list and the last open
    session under the reconnecting pill; once the daemon answers, the
    session reads only the events after its copy. Forget deletes it all, and
    a daemon with another id than the copy's drops the copy."""
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    base = LINK.split("#")[0]
    visibility = (
        "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
        "document.dispatchEvent(new Event('visibilitychange'))"
    )
    browser = Browser()
    other = None
    try:
        browser.go(LINK)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        new_session(browser)
        send(browser, "cached one")
        idle(browser, text="cached one")
        send(browser, "cached two")
        idle(browser, text="cached two")
        session = open_session_id(browser)
        # Hiding the page writes what is waiting at once.
        browser.script(visibility, "hidden")

        def kept():
            dump = idb(browser)
            if not dump or not dump["sessions"] or not dump["daemons"]:
                return None
            copy = dump["sessions"][0]
            return dump if copy["json"].count('"type":"run_finished"') >= 2 else None

        for _ in range(60):
            if kept() is not None:
                break
            time.sleep(0.5)
        else:
            dump = idb(browser)
            print("the browser's cache:", json.dumps(dump)[:3000] if dump else dump, file=sys.stderr)
            raise AssertionError("no copy was kept")
        browser.script(visibility, "visible")
        dump = kept()
        record = dump["daemons"][0]
        assert sorted(dump["stores"]) == ["daemons", "inbox", "index", "sessions"], dump["stores"]
        assert dump["inbox"] == 0
        assert record["last_open"] == session and record["store_id"], record
        assert any(row["session_id"] == session for row in record["list"]["sessions"]), "the list lacks the session"
        assert [entry["session"] for entry in dump["index"]] == [session], dump["index"]
        cached_events = len(dump["sessions"][0]["copy"]["events"])
        cached_seq = dump["sessions"][0]["copy"]["last_seq"]
        store_id = record["store_id"]
        print("a session's copy and the list were kept in the browser, unencrypted, under the daemon's id")

        # Another page adds to the session while this one is away.
        browser.go("about:blank")
        other = Browser()
        other.go(LINK)
        other.wait("the other page's connection", lambda: other.text("#connected") != "")
        other.wait("the session's row on the other page", lambda: count(other, 'aside [data-session="%s"]' % session) == 1)
        click_row(other, 'aside [data-session="%s"]' % session)
        other.wait("the session on the other page", lambda: open_session_id(other) == session)
        send(other, "while away")
        idle(other, text="while away")
        other.close()
        other = None

        # The daemon does not answer: the page opens with the list and the
        # last session from the browser, under the reconnecting pill.
        browser.cdp("Page.addScriptToEvaluateOnNewDocument", {"source": WIRE})
        os.kill(daemon, signal.SIGSTOP)
        try:
            browser.go(base)
            browser.wait("the pill", lambda: count(browser, "#reconnecting") == 1, timeout=60)
            browser.wait("the kept session", lambda: "cached two" in browser.text("#transcript"), timeout=30)
            assert "while away" not in browser.text("#transcript")
            assert count(browser, "#waiting-for-daemon") == 0 and count(browser, "#connected") == 0
            assert count(browser, "aside [data-session-row]") >= 1
            assert count(browser, 'aside [data-session="%s"]' % session) == 1
            assert open_session_id(browser) == session
            assert count(browser, "#transcript [data-skeleton]") == 0
            for scheme in ("dark", "light"):
                browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
                time.sleep(0.5)
                browser.shot("offline-cache-" + scheme)
            browser.check()
        finally:
            os.kill(daemon, signal.SIGCONT)
        print("with the daemon not answering the page shows the kept list and session under the reconnecting pill")

        browser.script("const retry = document.querySelector('#retry-now'); if (retry) retry.click()")
        browser.wait("the connection", lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0, timeout=90)
        browser.wait("what came while away", lambda: "while away" in browser.text("#transcript"), timeout=30)
        wire = browser.script("return window.__wire")
        mine = [params for params in wire["subscribes"] if params.get("session") == session or params.get("session_id") == session]
        assert mine, wire
        assert mine[0].get("cursor") == cached_seq and mine[0].get("max_bytes"), mine[0]
        received = [reply["events"] for reply in wire["replies"] if not reply["window"] and reply["events"]]
        assert received and max(received) < cached_events, (received, cached_events)
        assert not any(reply["window"] for reply in wire["replies"][:1]), wire["replies"]
        print("back online, the session read only the %d event(s) after its copy, not its %d" % (max(received), cached_events))

        # Forget deletes the copies with the token.
        open_section(browser, "settings", "browser")
        browser.click("#page [data-forget]")
        browser.click("#page [data-forget-confirm]")
        browser.wait("the empty database", lambda: (lambda dump: dump is not None and not dump["daemons"] and not dump["sessions"] and not dump["index"])(idb(browser)))
        print("Forget deleted everything kept of the daemon")

        # Another daemon at the address: its id differs from the copy's.
        browser.go("about:blank")
        browser.go(LINK)
        browser.wait("the connection again", lambda: browser.text("#connected") != "")
        # The list arrives after the connection does.
        browser.wait("the session's row", lambda: count(browser, 'aside [data-session="%s"]' % session) > 0)
        click_row(browser, 'aside [data-session="%s"]' % session)
        browser.wait("the copy again", lambda: (lambda dump: dump is not None and len(dump["sessions"]) == 1)(idb(browser)))
        browser.script(visibility, "hidden")
        browser.script_async(IDB_OTHER_DAEMON, "another-daemon")
        browser.script(visibility, "visible")
        browser.script("sessionStorage.setItem('loads', '0')")
        browser.cdp(
            "Page.addScriptToEvaluateOnNewDocument",
            {"source": "sessionStorage.setItem('loads', String(Number(sessionStorage.getItem('loads') || 0) + 1))"},
        )
        browser.go(base)
        # The copy is dropped before anything of it stays: the page reloads
        # onto a connection with nothing kept, and the daemon's id is kept.
        browser.wait(
            "the copy dropped",
            lambda: (lambda dump: dump is not None and not dump["sessions"] and dump["daemons"] and dump["daemons"][0]["store_id"] == store_id)(idb(browser)),
            timeout=60,
        )
        browser.wait("the connection after the drop", lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0, timeout=60)
        time.sleep(2)
        loads = browser.script("return sessionStorage.getItem('loads')")
        assert loads == "2", "the page loaded %s times: once for the launch and once after the drop" % loads
        print("a copy written by another daemon is dropped and the page reloads without it")
        browser.check()
    finally:
        if other is not None:
            other.close()
        browser.close()



class DevTools:
    """A minimal client of one DevTools target's WebSocket, for the commands
    that need the events chromedriver's own pipe does not give (the
    service worker's registration id): masked text frames, no
    fragmentation."""

    def __init__(self, address, path):
        host, port = address.rsplit(":", 1)
        self.socket = socket.create_connection((host, int(port)), timeout=30)
        key = base64.b64encode(os.urandom(16)).decode()
        self.socket.sendall(
            (
                "GET %s HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                "Sec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n" % (path, address, key)
            ).encode()
        )
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = self.socket.recv(1)
            if not chunk:
                raise RuntimeError("DevTools refused the WebSocket")
            head += chunk
        if b" 101 " not in head.split(b"\r\n")[0]:
            raise RuntimeError("DevTools refused the WebSocket: %r" % head)
        self.next_id = 0
        self.events = []

    def read(self, count):
        data = b""
        while len(data) < count:
            chunk = self.socket.recv(count - len(data))
            if not chunk:
                raise RuntimeError("DevTools closed")
            data += chunk
        return data

    def message(self):
        first, second = self.read(2)
        length = second & 0x7F
        if length == 126:
            length = struct.unpack(">H", self.read(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self.read(8))[0]
        payload = self.read(length)
        return json.loads(payload) if first & 0x0F == 1 else None

    def send(self, method, **params):
        self.next_id += 1
        body = json.dumps({"id": self.next_id, "method": method, "params": params}).encode()
        header = bytes([0x81])
        if len(body) < 126:
            header += bytes([0x80 | len(body)])
        elif len(body) < 65536:
            header += bytes([0x80 | 126]) + struct.pack(">H", len(body))
        else:
            header += bytes([0x80 | 127]) + struct.pack(">Q", len(body))
        mask = os.urandom(4)
        self.socket.sendall(header + mask + bytes(byte ^ mask[i % 4] for i, byte in enumerate(body)))
        while True:
            message = self.message()
            if message is None:
                continue
            if message.get("id") == self.next_id:
                if "error" in message:
                    raise RuntimeError("%s: %s" % (method, message["error"]))
                return message.get("result", {})
            self.events.append(message)

    def wait_event(self, method, timeout=15):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for event in self.events:
                if event.get("method") == method:
                    return event["params"]
            self.socket.settimeout(max(0.1, deadline - time.time()))
            try:
                message = self.message()
            except socket.timeout:
                break
            if message is not None:
                self.events.append(message)
        raise AssertionError("no %s event" % method)

    def close(self):
        self.socket.close()


def push_ticket(token, session, expires):
    """The ticket the daemon puts in a push for `session` (the push events
    route's `ticket`): an HMAC of the token, cut to 128 bits."""
    mac = hmac.new(
        token.encode(), b"cookie-push-events/1\0" + session.encode() + b"\0" + expires.encode(), hashlib.sha256
    ).digest()[:16]
    return base64.urlsafe_b64encode(mac).rstrip(b"=").decode()


def deliver_push(browser, origin, payload):
    """Delivers a push message with `payload` to the service worker of
    `origin`, as the browser's push service would, while no page of it is
    open."""
    targets = json.load(urllib.request.urlopen("http://%s/json/list" % browser.debugger))
    page = next(target for target in targets if target["type"] == "page")
    tools = DevTools(browser.debugger, urllib.parse.urlparse(page["webSocketDebuggerUrl"]).path)
    try:
        tools.send("ServiceWorker.enable")
        registration = None
        deadline = time.time() + 15
        while registration is None and time.time() < deadline:
            event = tools.wait_event("ServiceWorker.workerRegistrationUpdated", timeout=5)
            tools.events.remove(
                next(e for e in tools.events if e.get("method") == "ServiceWorker.workerRegistrationUpdated")
            )
            registration = next(
                (r["registrationId"] for r in event["registrations"] if r["scopeURL"] == origin + "/" and not r.get("isDeleted")),
                None,
            )
        assert registration, "no service worker registration for " + origin
        tools.send("ServiceWorker.deliverPushMessage", origin=origin, registrationId=registration, data=json.dumps(payload))
    finally:
        tools.close()


def push_fetch():
    """A push with a ticket, delivered while no page is open, leaves the
    session's news in the browser's inbox; opening the session with the daemon
    not answering shows the announced turn, and the inbox is then empty
    again."""
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    base = LINK.split("#")[0]
    origin = base.rstrip("/")
    token = urllib.parse.parse_qs(LINK.split("#", 1)[1])["token"][0]
    daemon_url = "ws" + base[len("http"):] + "ws"
    visibility = (
        "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
        "document.dispatchEvent(new Event('visibilitychange'))"
    )
    browser = Browser()
    other = None
    try:
        browser.go(LINK)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        kept_page(browser)
        new_session(browser)
        send(browser, "before the push")
        idle(browser, text="before the push")
        session = open_session_id(browser)
        # The daemon pushes here (the page keeps it in localStorage when it
        # subscribes); the next load tells the service worker.
        browser.script("localStorage.setItem('cookie.push_daemon_url', arguments[0])", daemon_url)
        browser.script(visibility, "hidden")

        def dumped():
            dump = idb(browser)
            return dump if dump and dump["index"] and dump["daemons"] else None

        browser.wait("the copy and its cursor", lambda: (lambda dump: dump and dump["index"][0].get("last_event_at"))(dumped()), timeout=30)
        browser.script(visibility, "visible")
        browser.go(base)
        browser.wait("the connection again", lambda: browser.text("#connected") != "")
        mirror = lambda: next((d for d in (dumped() or {"daemons": []})["daemons"] if d["key"] == "push_daemon"), None)
        browser.wait("the push daemon mirrored for the worker", lambda: mirror() is not None, timeout=30)
        record = next(d for d in dumped()["daemons"] if d["key"] == "push_daemon")
        assert record["url"] == daemon_url and record["base"] == base, record
        before = dumped()["index"][0]["last_seq"]
        print("the page told its service worker which daemon pushes and where each session's cursor is")

        # The page goes away; another one adds a turn to the session.
        browser.go("about:blank")
        other = Browser()
        other.go(LINK)
        other.wait("the other page's connection", lambda: other.text("#connected") != "")
        other.wait("the session's row on the other page", lambda: count(other, 'aside [data-session="%s"]' % session) == 1)
        click_row(other, 'aside [data-session="%s"]' % session)
        other.wait("the session on the other page", lambda: open_session_id(other) == session)
        send(other, "the announced turn")
        idle(other, text="the announced turn")
        other.close()
        other = None

        # The push arrives with a ticket for the session.
        expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 600))
        payload = {
            "v": 1,
            "kind": "settled",
            "session": session,
            "root": session,
            "tag": "session:" + session,
            "title": "A finished turn",
            "body": "Finished.",
            "outcome": "completed",
            "fetch": {"ticket": push_ticket(token, session, expires), "expires": expires},
            "at": expires,
        }
        deliver_push(browser, origin, payload)
        inbox = lambda: (lambda dump: dump["inbox"] if dump else 0)(idb_any(browser, base))
        for _ in range(60):
            if inbox() == 1:
                break
            time.sleep(0.5)
        else:
            raise AssertionError("the service worker left nothing in the inbox")
        print("a push with a ticket, with no page open, left the daemon's answer in the inbox")

        # The daemon does not answer: the session opens with the turn.
        os.kill(daemon, signal.SIGSTOP)
        try:
            browser.go(base + "#session=" + session)
            browser.wait("the pill", lambda: count(browser, "#reconnecting") == 1, timeout=60)
            browser.wait("the announced turn", lambda: "the announced turn" in browser.text("#transcript"), timeout=30)
            assert open_session_id(browser) == session
            browser.check()
        finally:
            os.kill(daemon, signal.SIGCONT)
        dump = idb(browser)
        assert dump["inbox"] == 0, "the inbox was not emptied"
        assert dump["index"][0]["last_seq"] > before, (dump["index"], before)
        print("opening the session with the daemon not answering showed the announced turn, and emptied the inbox")
        browser.wait("the connection", lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0, timeout=90)
        browser.check()
    finally:
        if other is not None:
            other.close()
        browser.close()


def idb_any(browser, base):
    """What the database holds, read from a document of `base`'s origin that
    is not the app (its service worker's own file), so that reading it opens
    no session and merges nothing out of the inbox."""
    if browser.script("return location.href") != base + "sw.js":
        browser.go(base + "sw.js")
    return idb(browser)


# Makes this page believe it is another build than its daemon's, and counts
# the documents it loads in this tab.
STALE_BUILD = """
sessionStorage.setItem('loads', String(Number(sessionStorage.getItem('loads') || 0) + 1));
new MutationObserver((records, observer) => {
  const meta = document.querySelector('meta[name="cookie-web-build"]');
  if (meta) { meta.setAttribute('content', '0000000000000000'); observer.disconnect(); }
}).observe(document, {childList: true, subtree: true});
"""


def stale_build():
    """A page of another build than the daemon that serves it (an old one
    kept by its worker) reloads once and connects, and does not reload
    again when it is still another build, since its daemon's bundle may
    never match."""
    browser = Browser()
    try:
        browser.cdp("Page.addScriptToEvaluateOnNewDocument", {"source": STALE_BUILD})
        browser.go(LINK)
        browser.wait("the connection", lambda: browser.text("#connected") != "", timeout=60)
        # It reloads after asking its worker to update, which takes up to two
        # seconds; give it time to reload twice if it were going to.
        browser.wait("the reload", lambda: browser.script("return sessionStorage.getItem('loads')") == "2", timeout=30)
        browser.wait("the connection after the reload", lambda: browser.text("#connected") != "", timeout=60)
        time.sleep(6)
        loads = browser.script("return sessionStorage.getItem('loads')")
        assert loads == "2", "the page loaded %s times for one pair of builds" % loads
        remembered = browser.script("return sessionStorage.getItem('cookie.build_reload')")
        assert remembered and remembered.startswith("0000000000000000>"), remembered
        assert browser.text("#connected") != ""
        print("a page of another build than its daemon reloads once, and not in a loop")
    finally:
        browser.close()


# What the service worker posts when a notification is clicked and a
# window of the page is open (crates/web/assets/sw.js).
NOTIFICATION_CLICK = (
    "navigator.serviceWorker.dispatchEvent(new MessageEvent('message',"
    " {data: {type: 'open-session', session: arguments[0]}}))"
)

# Hides the page, then shows it again as if `arguments[0]` ms had passed.
HIDDEN_FOR = """
const set = (state) => {
  Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => state});
  document.dispatchEvent(new Event('visibilitychange'));
};
set('hidden');
const now = Date.now;
Date.now = () => now() + arguments[0];
try { set('visible'); } finally { Date.now = now; }
"""


def notification_open(browser):
    """A clicked notification opens its session. On a live connection the
    session opens and nothing reopens it later. On a phone's page shown
    again after a long time in the background, whose socket died there, the
    page redials at once rather than first waiting for the dead socket to
    answer, shows the session right away, and opens it on the new
    connection."""
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    sessions = []
    for text in ("notified one", "notified two"):
        new_session(browser)
        send(browser, text)
        idle(browser, text=text)
        sessions.append(open_session_id(browser))
    first, second = sessions
    current = lambda session: lambda: open_session_id(browser) == session
    connected = lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0

    click_row(browser, 'aside [data-session="%s"]' % first)
    browser.wait("the first session", current(first))
    browser.script(NOTIFICATION_CLICK, second)
    browser.wait("the notified session", current(second), timeout=5)
    # The page asks the daemon whether its connection lives; once it has
    # answered, the notification is done with.
    time.sleep(1)
    click_row(browser, 'aside [data-session="%s"]' % first)
    browser.wait("the first session again", current(first))
    os.kill(daemon, signal.SIGSTOP)
    try:
        browser.script(HIDDEN_FOR, 1000)
        browser.wait("the reconnect", lambda: "stopped answering" in browser.text("#reconnecting"), timeout=20)
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the reconnection", connected, timeout=60)
    time.sleep(1)
    assert open_session_id(browser) == first, "the reconnect opened the notified session again"
    print("a notification on a live connection opened its session, and a later reconnect left it")

    os.kill(daemon, signal.SIGSTOP)
    try:
        browser.script(HIDDEN_FOR, 60_000)
        # At once, not after the check of the connection times out.
        browser.wait("the redial", lambda: "background" in browser.text("#reconnecting"), timeout=3)
        browser.script(NOTIFICATION_CLICK, second)
        browser.wait("the notified session while reconnecting", current(second), timeout=3)
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the reconnection", connected, timeout=60)
    browser.wait("the notified session's transcript", lambda: "notified two" in browser.text("#transcript"), timeout=30)
    assert open_session_id(browser) == second, "the notified session did not stay open"
    print("a page back from the background redialed at once, showed the notified session, and opened it")


# Clicks each of `arguments[0]` (selectors) in turn, the first at the
# start of an animation frame and each next one a task later, so all land
# before the next frame: what the earlier clicks drew and scheduled for
# that frame is torn down by the later ones before it comes.
CLICKS_IN_ONE_FRAME = """
const [selectors, done] = arguments;
requestAnimationFrame(() => {
  const next = (i) => {
    if (i === selectors.length) return setTimeout(done, 300);
    document.querySelector(selectors[i]).click();
    setTimeout(() => next(i + 1), 0);
  };
  next(0);
});
"""


def torn_down(browser):
    """What a part of the page left for later after it was taken away:
    a timer or an animation frame that reads its state. The page must not
    panic when such a callback finds the state disposed: the composer's
    blur, the phone's status line, a session row's badges fitted on the
    next frame, and the transcript following its end."""
    browser.resize(1280, 900)
    # A status message keeps the phone's status line up for a few
    # seconds; leaving for a new session takes the line away meanwhile.
    # So does the composer's blur, which waits a moment to bring back the
    # bottom bar.
    if count(browser, "#composer") == 0:
        click_row(browser, "aside [data-session-row] [data-session]")
        browser.wait("a session's composer", lambda: count(browser, "#composer") == 1)
    assert browser.text("#status") != "nothing is running", "the status would not change"
    browser.type("#composer", ESCAPE)
    browser.wait("the status", lambda: browser.text("#status") == "nothing is running")
    assert browser.script("return document.activeElement.id") == "composer"
    browser.click("aside [data-new-session]")
    browser.wait("the new session's composer", lambda: count(browser, "#new-session") == 1 and count(browser, "#composer") == 1)
    time.sleep(1)
    browser.check()
    print("the composer's blur outlives the composer quietly")
    time.sleep(8)
    browser.check()
    print("the status line's timer outlives the status line quietly")
    # A section opened and folded again within one frame: its rows fit
    # their badges on the frame after they were drawn, when they are gone.
    open_section = "aside [data-project-section][data-open=true]:has([data-session-row])"
    browser.wait("an open section with sessions", lambda: count(browser, open_section) >= 1)
    key = browser.script("return document.querySelector(arguments[0]).dataset.projectSection", open_section)
    toggle = 'aside [data-project-section="%s"] [data-section-toggle]' % key
    for _ in range(3):
        browser.script_async(CLICKS_IN_ONE_FRAME, [toggle, toggle, toggle, toggle])
    browser.check()
    print("rows drawn and folded away within a frame fit nothing")
    # A session opened and left for a new one within one frame: the
    # transcript scrolls to its end on the frame after it changed.
    for _ in range(3):
        browser.script_async(
            CLICKS_IN_ONE_FRAME, ["aside [data-session-row] [data-session]", "aside [data-new-session]"]
        )
    browser.check()
    print("a transcript drawn and taken away within a frame scrolls nothing")


def long_lived(browser):
    """A page left open while things change under it: a reply streams
    while the user goes through every view (the Machines view polls its
    runtimes each second), opens and closes a sheet, and switches
    sessions back and forth. Nothing on it may panic meanwhile."""
    browser.resize(1280, 900)
    close_sheet(browser)
    new_session(browser)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    streaming = open_session_id(browser)
    for name in ("agents", "machines", "memory", "settings"):
        view(browser, name)
        time.sleep(3 if name == "machines" else 0.5)
    close_sheet(browser)
    browser.click("main button[aria-label=Commands]")
    browser.wait("the commands", lambda: count(browser, "#sheet") == 1)
    close_sheet(browser)
    other = 'aside [data-session-row]:not([data-session-row="%s"]) [data-session]' % streaming
    mine = 'aside [data-session-row="%s"] [data-session]' % streaming
    for _ in range(3):
        click_row(browser, other)
        time.sleep(0.3)
        click_row(browser, mine)
        time.sleep(0.3)
    browser.wait("the streaming session", lambda: open_session_id(browser) == streaming)
    browser.check()
    browser.type("#composer", ESCAPE + ESCAPE)
    idle(browser, "the cancelled run")
    print("a reply streamed through every view, a sheet, and switched sessions")


def home_screen():
    """The page names a web app manifest that meets Chromium's install
    criteria, whose icons and screenshots the daemon serves."""
    base = LINK.split("#")[0]
    with urllib.request.urlopen(base + "manifest.webmanifest") as response:
        assert response.headers["Content-Type"] == "application/manifest+json"
        manifest = json.load(response)
    assert manifest["name"] and manifest["short_name"], manifest
    # Relative, so the page installs from any path.
    for field in ("id", "start_url", "scope"):
        assert manifest[field] == "./", (field, manifest[field])
    assert manifest["display"] == "standalone"
    assert not manifest.get("prefer_related_applications")
    icons = set()
    for icon in manifest["icons"]:
        with urllib.request.urlopen(base + icon["src"]) as response:
            assert response.headers["Content-Type"] == icon["type"], icon
            assert response.read(), icon
        icons.add((icon["sizes"], icon["purpose"]))
    for size in ("192x192", "512x512"):
        for purpose in ("any", "maskable"):
            assert (size, purpose) in icons, (size, purpose)
    form_factors = set()
    for shot in manifest["screenshots"]:
        with urllib.request.urlopen(base + shot["src"]) as response:
            assert response.headers["Content-Type"] == shot["type"], shot
            assert response.read(), shot
        form_factors.add(shot["form_factor"])
    assert form_factors == {"narrow", "wide"}, form_factors
    print("the manifest, its %d icons, and its %d screenshots are served"
          % (len(manifest["icons"]), len(manifest["screenshots"])))


# The page's service worker registration: its scope, its script, and that
# script's state.
REGISTRATION = """
return navigator.serviceWorker.getRegistration().then((r) =>
    r && r.active ? [r.scope, r.active.scriptURL, r.active.state] : null);
"""


def controlled(browser):
    return browser.script("return navigator.serviceWorker.controller !== null")


def service_worker(browser):
    """The service worker registers on the 127.0.0.1 page (a secure
    context), takes control of it, and keeps the build's files in a cache
    named by the build; the daemon sends it to be revalidated, under a
    policy that allows it. Reopening the page
    without the token, as the home screen does, connects with the stored
    one over the WebSocket the worker leaves alone."""
    base = LINK.split("#")[0]
    browser.wait("the service worker", lambda: controlled(browser))
    scope, script, state = browser.script(REGISTRATION)
    assert scope == base and script == base + "sw.js", (scope, script)
    assert state == "activated", state
    with urllib.request.urlopen(base + "sw.js") as response:
        headers = response.headers
        body = response.read().decode()
    assert headers["Content-Type"] == "text/javascript; charset=utf-8", headers["Content-Type"]
    assert headers["Cache-Control"] == "no-cache", headers["Cache-Control"]
    assert headers["Service-Worker-Allowed"] is None
    assert "worker-src 'self';" in headers["Content-Security-Policy"]
    build = re.search(r"^// build: ([0-9a-f]{16})$", body, re.M)
    assert build, "sw.js carries no build stamp"
    build = build.group(1)
    # Install kept index.html and the build's hashed files in the build's
    # cache, and nothing of another build.
    assert browser.script("return caches.keys()") == ["cookie-app-" + build]
    kept = browser.script_async(
        "const done = arguments[arguments.length - 1];"
        "caches.open(arguments[0]).then((c) => c.keys()).then((keys) => done(keys.map((r) => r.url)))",
        "cookie-app-" + build,
    )
    assert base in kept, kept
    assert any(re.search(r"-[0-9a-f]{8,16}[._]", url) and url.endswith(".wasm") for url in kept), kept
    browser.go(base)
    browser.wait("the connection from the start URL", lambda: browser.text("#connected") != "")
    assert controlled(browser), "the reloaded page is not the service worker's"
    assert browser.script("return caches.keys()") == ["cookie-app-" + build]
    print("the service worker controls the page, keeps the build's files, and the page connects under it")


def daemon_change():
    """With the other daemon's page under the worker's control, the daemon
    stops and a reload opens the page from the worker's files; then a
    different build on the same port shows on the next reload, as the
    worker asks the network first."""
    browser = Browser()
    try:
        changed_daemon(browser)
    finally:
        browser.close()


def changed_daemon(browser):
    base = OTHER_PAGE
    browser.go(OTHER_LINK)
    browser.wait("the other page's service worker", lambda: controlled(browser))
    with open(os.path.join(os.path.dirname(HOME), "other", "daemon.pid")) as file:
        daemon = int(file.read())
    os.kill(daemon, signal.SIGTERM)
    deadline = time.time() + 20
    while time.time() < deadline:
        with socket.socket() as probe:
            if probe.connect_ex(("127.0.0.1", int(OTHER_PORT))) != 0:
                break
        time.sleep(0.1)
    browser.go(base)
    loaded = browser.script("return document.querySelector('link[rel=manifest]') !== null")
    assert loaded, "the page did not open from the worker's files with its daemon gone"
    build = tempfile.mkdtemp()
    with open(os.path.join(build, "index.html"), "w") as file:
        file.write("<!doctype html><title>cookie</title><p id=build>a new build</p>")
    with open("crates/web_assets/bundle/sw.js") as source, open(os.path.join(build, "sw.js"), "w") as copy:
        copy.write(source.read())
    handler = functools.partial(QuietFiles, directory=build)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", int(OTHER_PORT)), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        browser.go(base)
        browser.wait("the new build", lambda: browser.text("#build") == "a new build")
    finally:
        server.shutdown()
        server.server_close()
    print("a reload with the daemon gone opens the kept page, and one after it changed shows the new build at once")


def daemon_starting(browser):
    """A daemon that restarts and takes a while to start: the page shows
    what it is doing while it starts, keeps the workspace on screen, and
    goes on once it is ready, with nothing to reload."""
    browser.wait("the page connected", lambda: browser.text("#connected") != "")
    hold = os.path.join(HOME, "hold-start")
    open(hold, "w").close()
    ready_before = ready_lines()
    restart = subprocess.Popen([COOKIE, "daemon", "restart", "--now"], env=dict(os.environ, HOME=HOME),
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        browser.wait(
            "the starting daemon",
            lambda: "Cookie is starting: Holding the start for a test" in browser.text("#reconnecting"),
            timeout=DAEMON_RESTART_TIMEOUT,
        )
        assert ready_lines() > ready_before, "the page saw the daemon start before it listened"
        assert count(browser, "#composer") == 1, "the workspace left the screen while the daemon starts"
        browser.shot("daemon-starting")
        print("while the daemon starts the page says what it is doing")
    finally:
        os.remove(hold)
    browser.wait(
        "the started daemon",
        lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0,
        timeout=RECONNECT_TIMEOUT,
    )
    assert restart.wait(timeout=60) == 0, "cookie daemon restart failed"
    print("once the daemon is ready the page goes on")


def restart_daemon(browser):
    """A change that needs a restart shows the banner; its button, the
    connection panel's, and Settings → Configuration's open the
    confirmation, which offers a
    restart when idle or now; when idle restarts the daemon, the page
    reconnects, reads the section opened meanwhile again, and the banner
    is gone."""
    config = os.path.join(HOME, ".cookie-agent", "config.toml")
    with open(config, "a") as file:
        file.write('\n[runtimes.later]\ncommand = ["false"]\n')
    open_section(browser, "settings", "configuration")
    browser.click("#config-reload")
    # A reload reads the catalog and every agent again: on a CI runner whose
    # cores the other groups share it can outlast the usual wait.
    browser.wait("the restart banner", lambda: "runtimes" in browser.text("#restart-needed"), timeout=120)
    # Only `runtimes`: the token the daemon wrote to `[server]` at its first
    # start is the one it serves with.
    needed = browser.text("#restart-needed")
    assert needed == "Restart needed to apply: runtimes", needed
    browser.shot("restart-banner")
    browser.click("#restart-banner-button")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    assert browser.text("#restart-idle") == "Restart when idle", browser.text("#restart-idle")
    assert browser.text("#restart-now").startswith("Restart now"), browser.text("#restart-now")
    browser.click("#restart-cancel")
    browser.wait("the confirmation closed", lambda: not shown(browser, "#restart-dialog"))
    print("the banner names what waits for a restart and its button asks first")

    # A phone: the confirmation is a sheet with thumb-sized buttons.
    browser.resize(390, 844)
    browser.click("#restart-banner-button")
    browser.wait("the phone confirmation", lambda: shown(browser, "#restart-dialog"))
    heights = browser.script(
        "return ['#restart-idle', '#restart-now', '#restart-cancel']"
        ".map((s) => document.querySelector(s).getBoundingClientRect().height)"
    )
    assert all(height >= 44 for height in heights), heights
    fits = browser.script(
        "const r = document.querySelector('#restart-dialog').getBoundingClientRect();"
        "return r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight + 1"
    )
    assert fits, "the confirmation does not fit a phone"
    browser.shot("restart-confirm-phone")
    browser.click("#restart-cancel")
    browser.resize(1280, 900)
    print("on a phone the confirmation fits and its buttons are 44 px tall")

    # The connection panel (the sidebar's green dot) offers the same restart:
    # the panel closes and the confirmation opens. Settings has the sidebar's
    # place on a desktop (docs/site/specs/web-polish.md, P6): back to it.
    if shown(browser, "#page [data-settings-back]"):
        browser.click("#page [data-settings-back]")
    browser.wait("the sidebar", lambda: shown(browser, "#connection"))
    browser.click("#connection")
    browser.wait("the connection panel", lambda: shown(browser, "#connection-details"))
    assert browser.text("#connection-restart") == "Restart daemon", browser.text("#connection-restart")
    browser.click("#connection-restart")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    assert count(browser, "#connection-details") == 0, "the connection panel stayed open"
    browser.click("#restart-cancel")
    browser.wait("the confirmation closed", lambda: not shown(browser, "#restart-dialog"))
    print("the connection panel's Restart daemon opens the confirmation")

    # Settings → Configuration: Restart daemon beside Reload from disk,
    # highlighted while a change waits for it; when idle.
    open_section(browser, "settings", "configuration")
    assert count(browser, "#restart-daemon[data-restart-needed]") == 1, "the restart button is not highlighted"
    beside = browser.script(
        "const r = document.querySelector('#config-reload'), b = document.querySelector('#restart-daemon');"
        "return r.parentElement === b.parentElement && r.nextElementSibling === b"
    )
    assert beside, "Restart daemon is not next to Reload from disk"
    browser.click("#restart-daemon")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    with open(os.path.join(HOME, "daemon.pid")) as file:
        pid = int(file.read())
    ready_before = restart_marks()
    browser.click("#restart-idle")
    browser.wait(
        "the daemon restarting",
        lambda: count(browser, "#reconnecting") == 1 or count(browser, "#restart-banner[data-restarting]") == 1,
    )
    # The banner says so until the connection closes; the page then waits
    # at least half a second before it redials.
    browser.wait("the connection closed", lambda: count(browser, "#reconnecting") == 1, timeout=60)
    # Configuration opened while the page reconnects reads on the closed
    # connection; the reconnect reads it again.
    open_section(browser, "settings", "configuration")
    wait_reconnected(browser, ready_before, "the reconnected page")
    browser.wait("the banner gone", lambda: count(browser, "#restart-banner") == 0)
    browser.wait(
        "the plain restart button",
        lambda: count(browser, "#restart-daemon") == 1 and count(browser, "#restart-daemon[data-restart-needed]") == 0,
    )
    os.kill(pid, 0)
    readies = ready_lines()
    assert readies == 2, "the daemon did not restart in place: %d ready lines" % readies
    print("Settings restarts the daemon when idle; the page reconnects to the same process")


class QuietFiles(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


# A Chromium install prompt, as `beforeinstallprompt` hands it: `prompt()`
# counts its calls, and the user's choice is `arguments[0]`. Returns whether
# the page kept it from the browser's mini-infobar.
FAKE_PROMPT = """
const event = new Event('beforeinstallprompt', {cancelable: true});
event.prompt = () => { window.promptCalls = (window.promptCalls || 0) + 1; return Promise.resolve(); };
event.userChoice = Promise.resolve({outcome: arguments[0], platform: 'web'});
dispatchEvent(event);
return event.defaultPrevented;
"""

IPHONE = (
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 "
    "(KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1"
)


def offer(browser):
    return browser.script("const e = document.querySelector('#install'); return e ? e.dataset.installOffer : ''")


def browser_section(browser):
    """Opens Settings › This browser by script clicks (a phone's sidebar hides
    beside a transcript)."""
    for selector in ("#sidebar [data-view=settings]", "[data-section=browser]"):
        browser.script("document.querySelector(arguments[0]).click()", selector)
        time.sleep(0.4)
    browser.wait("the install section", lambda: offer(browser) != "")


def fits(browser, what):
    """Asserts the page does not scroll sideways and its targets take a
    finger."""
    overflow = browser.script(OVERFLOW)
    small = browser.script(SMALL_TARGETS)
    assert overflow <= 0 and not small, "%s: overflow %s, small %s" % (what, overflow, small)


def install_prompt():
    """Chromium's prompt, handed to the page by a script (Browser keeps
    Chrome's own from the page): Settings offers Install app, which opens
    it once; a dismissed prompt leaves the browser's menu, and an install
    hides the action."""
    browser = Browser()
    try:
        browser.resize(1280, 900)
        browser.go(LINK)
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        browser_section(browser)
        # No prompt yet: the browser's menu.
        assert offer(browser) == "browser-menu", offer(browser)
        assert browser.script(FAKE_PROMPT, "dismissed"), "the mini-infobar was not prevented"
        browser.wait("the install action", lambda: offer(browser) == "prompt")
        assert browser.text("#install [data-install-action]") == "Install app"
        browser.shot("install-settings-prompt")
        browser.click("#install [data-install-action]")
        browser.wait("the used prompt", lambda: offer(browser) == "browser-menu")
        assert browser.script("return window.promptCalls") == 1
        browser.script(FAKE_PROMPT, "accepted")
        browser.wait("the second prompt", lambda: offer(browser) == "prompt")
        browser.script("dispatchEvent(new Event('appinstalled'))")
        browser.wait("the installed page", lambda: offer(browser) == "installed")
        assert count(browser, "[data-install-action]") == 0
        browser.shot("install-settings-installed")
        print("Chromium's prompt: Install app opens it once, and an install hides it")
    finally:
        browser.close()


def install_on_phones():
    """The install offer on a phone, in both themes: Chromium's prompt (from
    a script) and iOS's steps (Chrome posing as Safari on an iPhone), in
    the banner, Settings › This browser, and the connect screen."""
    for platform, agent in (("android", None), ("ios", IPHONE)):
        phone = Browser(user_agent=agent)
        try:
            for theme in ("light", "dark"):
                phone.go(LINK)
                phone.wait("the connection", lambda: phone.text("#connected") != "")
                phone.script("localStorage.setItem('cookie.theme', arguments[0])", theme)
                phone.go(LINK.split("#")[0])
                phone.wait("the connection", lambda: phone.text("#connected") != "")
                phone.phone(390, 844)
                if agent is None:
                    phone.script(FAKE_PROMPT, "dismissed")
                phone.wait("the install banner", lambda: count(phone, "#install-banner") == 1)
                if agent:
                    assert "Add to Home Screen" in phone.text("#install-banner [data-install-steps]")
                else:
                    assert phone.text("#install-banner [data-install-action]") == "Install app"
                fits(phone, "%s banner" % platform)
                phone.shot("phone-install-banner-%s-%s" % (platform, theme))
                browser_section(phone)
                assert offer(phone) == ("ios" if agent else "prompt"), offer(phone)
                fits(phone, "%s settings" % platform)
                phone.shot("phone-install-settings-%s-%s" % (platform, theme))
                # The connect screen, on another port (another origin, its
                # own theme choice), of a page pointed at no daemon.
                phone.go(OTHER_PAGE)
                phone.script(REMEMBER_DAEMON, UNREACHABLE, "token")
                phone.script("localStorage.setItem('cookie.theme', arguments[0])", theme)
                phone.go(OTHER_PAGE)
                phone.wait("the connect screen", lambda: "Check the daemon URL" in phone.text())
                phone.phone(390, 844)
                if agent is None:
                    phone.script(FAKE_PROMPT, "dismissed")
                phone.wait("the connect screen's action", lambda: count(phone, "main [data-install-action]") == 1)
                if agent:
                    phone.click("main [data-install-action]")
                    phone.wait("iOS's steps", lambda: "Add to Home Screen" in phone.text("main [data-install-steps]"))
                    # The page redials meanwhile; the steps stay open.
                    countdown = phone.wait("the next redial's countdown", lambda: re.search(r"in (\d+) s", phone.text("#waiting-status")))
                    time.sleep(int(countdown.group(1)) + 1.5)
                    assert "Add to Home Screen" in phone.text("main [data-install-steps]"), "a redial closed iOS's steps"
                fits(phone, "%s connect screen" % platform)
                phone.script("document.querySelector('main [data-install-action]').scrollIntoView({block: 'center'})")
                phone.shot("phone-install-connect-%s-%s" % (platform, theme))
            # The banner goes for good once dismissed.
            phone.go(LINK)
            phone.wait("the connection", lambda: phone.text("#connected") != "")
            # A phone opens on its sessions; the banner is under them.
            phone.wait("the sessions", lambda: count(phone, SESSIONS_PAGE) == 1)
            phone.script("document.querySelector('#sidebar [data-sidebar-toggle]').click()")
            phone.wait("the sessions closed", lambda: count(phone, SESSIONS_PAGE) == 0)
            if agent is None:
                phone.script(FAKE_PROMPT, "dismissed")
            phone.wait("the install banner", lambda: count(phone, "#install-banner") == 1)
            phone.click("#install-banner [data-install-dismiss]")
            phone.wait("the dismissed banner", lambda: count(phone, "#install-banner") == 0)
            phone.go(LINK.split("#")[0])
            phone.wait("the connection", lambda: phone.text("#connected") != "")
            if agent is None:
                phone.script(FAKE_PROMPT, "dismissed")
            time.sleep(0.5)
            assert count(phone, "#install-banner") == 0, "the dismissed banner came back"
            print("phone (%s): the banner, Settings, and the connect screen offer the install" % platform)
        finally:
            phone.close()


def session_dir(session_id):
    for directory, children, _ in os.walk(HOME):
        if session_id in children:
            return os.path.join(directory, session_id)
    raise RuntimeError("no directory for session %s under %s" % (session_id, HOME))


# Holds back the page's session.resume requests for session arguments[0]
# until WebSocket.prototype.send is restored.
HOLD_RESUME = """
const session = arguments[0];
window.__send = window.__send || WebSocket.prototype.send;
const send = window.__send;
WebSocket.prototype.send = function (data) {
    if (typeof data === 'string' && data.includes('session.resume') && data.includes(session)) {
        return;
    }
    send.call(this, data);
};
"""


def foreign_session(browser):
    """The composer says only what is true about who owns a session. While
    its resume is unanswered it takes input and says nothing; a session
    another process holds opens as a read-only snapshot, offering a fork;
    one whose resume failed says so, with a Retry that resumes it. The
    holder here takes the tree's owner lock as a second cookie process
    would."""
    lock_path = os.path.join(session_dir(HELD_SESSION), "owner.lock")
    row = 'aside [data-session="%s"]' % HELD_SESSION
    browser.wait("the held session in the list", lambda: count(browser, row) == 1)

    # Unanswered: no notice, and the composer takes input.
    browser.script(HOLD_RESUME, HELD_SESSION)
    try:
        click_row(browser, row)
        browser.wait(
            "the snapshot's transcript",
            lambda: "hello from another process" in browser.text("#transcript"),
        )
        time.sleep(0.5)
        assert count(browser, "[data-read-only-reason]") == 0, "a notice while the resume is unanswered"
        assert shown(browser, "#composer"), "the composer hidden while the resume is unanswered"
        assert not browser.script("return document.querySelector('#composer').disabled")
        print("a session whose resume is unanswered takes input and says nothing")
        review_shots(browser, "resume-pending", "#composer-box")
    finally:
        browser.script("WebSocket.prototype.send = window.__send")

    # Another process holds it: the read-only notice.
    with open(lock_path, "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        click_row(browser, row)
        browser.wait("the read-only snapshot", lambda: "read-only snapshot" in browser.text("main"))
        browser.wait("the notice", lambda: count(browser, "[data-fork-to-continue]") == 1)
        assert browser.script("return document.querySelector('#composer').disabled")
        print("a session another process holds opens as a read-only snapshot")
        browser.shot("read-only")
        review_shots(browser, "read-only", "#composer-box")

    # Resuming fails: the composer says why and offers Retry, which
    # resumes it once the cause is gone.
    mode = os.stat(lock_path).st_mode
    os.chmod(lock_path, 0)
    try:
        click_row(browser, row)
        browser.wait("the failure", lambda: count(browser, "[data-resume-failed]") == 1)
        assert count(browser, "[data-retry-resume]") == 1
        assert count(browser, "[data-fork-to-continue]") == 0
        print("a session whose resume failed says so, with Retry")
        review_shots(browser, "resume-failed", "#composer-box")
    finally:
        os.chmod(lock_path, mode)
    browser.click("[data-retry-resume]")
    browser.wait("the resumed session", lambda: count(browser, "[data-read-only-reason]") == 0)
    browser.wait(
        "the composer back",
        lambda: shown(browser, "#composer")
        and not browser.script("return document.querySelector('#composer').disabled"),
    )
    print("Retry resumes it")


def section(project):
    """The sidebar section of `project` (an ID, or `none`)."""
    key = "none" if project == "none" else "project:" + project
    return 'aside [data-project-section="%s"]' % key


def header(project):
    return 'aside [data-project-header="%s"]' % project


def header_action(browser, project, item):
    """Hovers `project`'s header and picks `item` from its ⋯ menu."""
    hover(browser, header(project))
    browser.wait("the header's ⋯", lambda: count(browser, header(project) + " [data-row-menu]") == 1)
    browser.click(header(project) + " [data-row-menu]")
    browser.wait("the header's menu", lambda: count(browser, "[data-row-menu-list] [data-menu-item=%s]" % item) == 1)
    browser.click("[data-row-menu-list] [data-menu-item=%s]" % item)


def move_by_menu(browser, session, project):
    """Moves `session` into `project` (`none` for No project) with its
    row's ⋮ menu."""
    row = 'aside [data-session-row="%s"]' % session
    hover(browser, row)
    browser.wait("the ⋮", lambda: shown(browser, row + " [data-row-menu]"))
    browser.click(row + " [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, "aside [data-row-menu-list]") == 1)
    browser.click("aside [data-row-menu-list] [data-menu-item=move]")
    browser.wait("the picker", lambda: count(browser, "#sheet [data-move-to]") >= 2)
    browser.click('#sheet [data-move-to="%s"]' % project)
    section = "none" if project == "none" else "project:" + project
    browser.wait("the moved session", lambda: section_of(browser, session) == section)


def section_of(browser, session):
    """The section key a session's row is listed under."""
    return browser.script(
        "const r = document.querySelector('aside [data-session-row=\"' + arguments[0] + '\"]');"
        "const s = r && r.closest('[data-project-section]'); return s ? s.dataset.projectSection : null",
        session,
    )


def project_on_disk(project):
    """A project's `project.toml` and `AGENTS.md` (or None)."""
    folder = os.path.join(HOME, ".cookie-agent", "projects", project)
    with open(os.path.join(folder, "project.toml")) as file:
        toml = file.read()
    agents = os.path.join(folder, "AGENTS.md")
    if not os.path.exists(agents):
        return toml, None
    with open(agents) as file:
        return toml, file.read()


def sheet_card(key):
    return '#sheet [data-card="%s"]' % key


def click_centred(browser, selector):
    """Scrolls `selector` to the middle of its scroller first, clear of a
    sheet's pinned foot, then clicks it."""
    browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", selector)
    browser.click(selector)


# A row's title width and its shown badges, which a hover must not move.
ROW_LAYOUT = """
const row = document.querySelector(arguments[0]);
const title = row.querySelector('[data-session-title]').getBoundingClientRect();
return [Math.round(title.width), [...row.querySelectorAll('[data-session-badges] [data-badge]')]
    .filter((b) => !b.hidden).map((b) => [b.textContent.trim(), Math.round(b.getBoundingClientRect().left)])];
"""


def projects(browser):
    """Projects in the sidebar: sections instead of the workspace filter,
    a project made in the editor with an emoji, default attachments, a
    default agent, and an AGENTS.md; a new session in it from its header's
    +, prefilled; sessions moved with the row's ⋮ menu's Move to project…,
    which Escape and a click outside close; folding remembered; the editor's unsaved-edit
    guard, its rename, and its conflict; and the delete, refused while a
    session runs, then confirmed with what goes."""
    close_sheet(browser)
    assert count(browser, "#place-filter") == 0, "the workspace filter stayed"
    browser.wait("the sections", lambda: count(browser, section("none")) == 1)
    # The adopted project from the memory scenario's folder is a section;
    # "No project" is last and has no pencil or trash.
    keys = browser.script(
        "return [...document.querySelectorAll('aside#sidebar [data-project-section]')].map((s) => s.dataset.projectSection)"
    )
    assert keys[-1] == "none", keys
    assert count(browser, header("none") + " [data-row-menu]") == 0
    print("the sidebar lists project sections, No project last:", keys)

    # A new project from the sidebar's button.
    browser.click("#new-project")
    browser.wait("the editor", lambda: count(browser, "#project-editor") == 1)
    assert browser.text("#sheet h2") == "New project"
    set_text(browser, "#project-name", "e2e-web")
    click_centred(browser, "#project-emoji")
    browser.wait("the emoji picker", lambda: count(browser, "#emoji-picker") == 1)
    browser.shot("project-emoji-picker")
    set_text(browser, "#emoji-search", "cookie")
    browser.wait("the search", lambda: count(browser, '#emoji-picker [data-emoji]') >= 1)
    assert count(browser, '#emoji-picker [data-emoji="🍪"]') == 1
    # The pointed emoji is named below the grid, not in a native tooltip
    # on each.
    assert count(browser, "#emoji-picker [data-emoji][title]") == 0
    hover_at(browser, '#emoji-picker [data-emoji="🍪"]')
    browser.wait("the name", lambda: "cookie" in browser.text("[data-emoji-pointed]"))
    # Typed text is checked as the daemon checks it.
    set_text(browser, "#emoji-typed", "ab")
    browser.wait("the refusal", lambda: "Not one emoji" in browser.text("[data-emoji-error]"))
    assert browser.script("return document.querySelector('#emoji-use').disabled")
    set_text(browser, "#emoji-typed", "🍪🍪")
    browser.wait("the refusal", lambda: "more than one" in browser.text("[data-emoji-error]"))
    browser.click('#emoji-picker [data-emoji="🍪"]')
    browser.wait("the chosen emoji", lambda: browser.text("[data-chosen-emoji]") == "🍪")
    # Default attachments: global and local at the daemon's workspace.
    browser.wait("the editor's cards", lambda: count(browser, sheet_card("local/coding")) == 1)
    click_centred(browser, sheet_card("local/coding") + " [data-card-toggle]")
    browser.wait("its field", lambda: count(browser, sheet_card("local/coding") + " [data-workspace-field]") == 1)
    assert "Enter a workspace" in browser.text("[data-editor-blocker]") or browser.script(
        "return document.querySelector('#project-save').disabled"
    )
    set_text(browser, sheet_card("local/coding") + ' [data-workspace-field="0"]', "~/workspace")
    click_centred(browser, "#project-agent")
    browser.wait("the agents", lambda: count(browser, "[data-agent-choices]") == 1)
    click_centred(browser, '[data-agent-choice="builder · review"]')
    browser.wait("the default agent", lambda: browser.text("[data-project-agent]") == "builder · review")
    set_text(browser, "#project-agents-md", "Answer in one line.\n")
    browser.shot("project-editor-new")
    browser.click("#project-save")
    browser.wait("the saved project", lambda: count(browser, "#sheet") == 0)
    project = browser.script(
        "const h = [...document.querySelectorAll('aside#sidebar [data-project-header]')]"
        ".find((h) => h.innerText.includes('e2e-web')); return h ? h.dataset.projectHeader : null"
    )
    assert project, "no e2e-web header"
    assert browser.text(header(project) + " [data-project-emoji]") == "🍪"
    toml, agents = project_on_disk(project)
    assert 'emoji = "🍪"' in toml and 'agent = "builder"' in toml and 'preset = "review"' in toml, toml
    assert "~/workspace" in toml or "workspace" in toml, toml
    assert agents == "Answer in one line.\n", agents
    # Its header names where it runs in its tooltip only: the badges are
    # the rows'.
    assert count(browser, header(project) + " [data-badge]") == 0
    tooltip = browser.script(
        "return document.querySelector(arguments[0] + ' [data-section-toggle]').title", header(project)
    )
    assert "~/workspace" in tooltip, tooltip
    print("made project e2e-web with an emoji, defaults, and AGENTS.md; its header's tooltip:", repr(tooltip))

    # A new session in it from its +: the cards and the agent prefilled.
    browser.click(header(project) + " [data-header-new]")
    # The cards have the project's defaults prefilled.
    show_cards(browser)
    browser.wait("the prefilled places", lambda: browser.text("#draft-places [data-draft-places]") == "~/workspace")
    browser.wait("the new session", lambda: count(browser, "#new-session-project") == 1)
    assert browser.script("return document.querySelector('#new-session-project').value") == project
    browser.wait("the prefilled card", lambda: field_values(browser, "local/coding") == ["~/workspace"])
    assert "global/global" in selected_cards(browser)
    browser.shot("project-new-session")
    browser.wait("the default agent", lambda: "builder" in browser.text("#agent-chip"))
    send(browser, "hello from the project")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    made = open_session_id(browser)
    browser.wait("its row in the section", lambda: section_of(browser, made) == "project:" + project)
    print("a new session from the header's + starts in the project with its runtimes and agent")

    # Moving: the row's ⋮ menu moves two rows from No project into it.
    loose = browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [data-session-row]')].map((r) => r.dataset.sessionRow)",
        section("none"),
    )
    assert len(loose) >= 2, loose
    first, second = loose[0], loose[1]
    for moved in (first, second):
        move_by_menu(browser, moved, project)
    print("the ⋮ menu's Move to project… moved two sessions into the project")
    # The row's ⋮ menu's Move to project… sends one back out.
    row = 'aside [data-session-row="%s"]' % second
    hover(browser, "#transcript")
    before = browser.script(ROW_LAYOUT, row)
    hover(browser, row)
    browser.wait("the ⋮", lambda: shown(browser, row + " [data-row-menu]"))
    # The title ends before the buttons, which no longer cover it; the
    # badges keep their layout (docs/site/specs/web-polish.md, B7).
    time.sleep(0.3)
    after = browser.script(ROW_LAYOUT, row)
    assert after[1] == before[1], (before, after)
    assert after[0] <= before[0], (before, after)
    order = browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [data-row-actions] button')].map((b) => b.getAttribute('aria-label'))",
        row,
    )
    # One button: the ⋮, whose menu holds Rename and Delete too.
    assert order == ["More actions"], order
    browser.shot("project-row-buttons")
    opened = open_session_id(browser)
    menu = "aside [data-row-menu-list]"
    # A click opens the menu under the ⋮, right edges level, without
    # opening the session; Escape closes it and gives the ⋮ the focus.
    browser.click(row + " [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, menu) == 1)
    items = browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [role=menuitem]')].map((b) => b.innerText.trim())", menu
    )
    # Renaming it, pinning it, moving it, marking it read or unread
    # (whichever it is not), sharing it, archiving it, and deleting it last.
    assert items[:3] == ["Rename", "Pin", "Move to project…"], items
    assert items[4:] == ["Share conversation…", "Copy session ID", "Archive", "Delete…"], items
    assert items[3] in ("Mark read", "Mark unread"), items
    # Measured once it has opened: it grows in from 98 %.
    browser.wait(
        "the menu's opening",
        lambda: browser.script(
            "return !document.querySelector(arguments[0]).getAnimations().some((a) => a.playState === 'running')", menu
        ),
    )
    trigger, box = browser.script(
        "const r = (s) => document.querySelector(s).getBoundingClientRect();"
        "const t = r(arguments[0]), m = r(arguments[1]);"
        "return [[Math.round(t.bottom), Math.round(t.right)], [Math.round(m.top), Math.round(m.right), Math.round(m.left)]]",
        row + " [data-row-menu]", menu,
    )
    # By the ⋮ (under it, or over it near the window's foot), reaching at
    # least to its right edge, and on the screen.
    assert box[1] >= trigger[1] - 1 and box[2] >= 0, (trigger, box)
    assert browser.script("return document.activeElement.dataset.menuItem") == "rename"
    assert browser.script("return document.querySelector(arguments[0]).getAttribute('aria-expanded')", row + " [data-row-menu]") == "true"
    browser.shot("project-row-menu")
    browser.type(menu + " [data-menu-item=move]", ESCAPE)
    browser.wait("the closed menu", lambda: count(browser, menu) == 0)
    assert browser.script("return document.activeElement.dataset.rowMenu") == second, "the ⋮ lost the focus"
    assert open_session_id(browser) == opened, "the ⋮ opened the session"
    # Enter on the focused ⋮ opens it again; a click outside closes it.
    browser.type(row + " [data-row-menu]", ENTER)
    browser.wait("the row's menu by keyboard", lambda: count(browser, menu) == 1)
    browser.click("aside [data-row-menu-backdrop]")
    browser.wait("the menu closed by a click outside", lambda: count(browser, menu) == 0)
    assert open_session_id(browser) == opened, "the click outside opened the session"
    hover(browser, row)
    browser.wait("the ⋮", lambda: shown(browser, row + " [data-row-menu]"))
    browser.click(row + " [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, menu) == 1)
    browser.click(menu + " [data-menu-item=move]")
    browser.wait("the picker", lambda: count(browser, "#sheet [data-move-to]") >= 2)
    assert count(browser, menu) == 0, "the menu stayed open"
    browser.shot("project-move-picker")
    browser.click('#sheet [data-move-to="none"]')
    browser.wait("the moved session", lambda: section_of(browser, second) == "none")
    print("the ⋮ menu's Move to project… moved a session out of its project; Escape and a click outside close it")

    # The header's ⋯ shows on hover, left of its + (UX review W-V6), and
    # its menu has the rest, Delete last.
    hover(browser, "#transcript")
    assert count(browser, header(project) + " [data-row-menu]") == 0
    hover(browser, header(project))
    browser.wait("the header's ⋯", lambda: count(browser, header(project) + " [data-row-menu]") == 1)
    assert browser.script(
        "return [...document.querySelectorAll(arguments[0] + ' [data-header-actions] button')].map((b) => b.hasAttribute('data-row-menu'))",
        header(project),
    ) == [True, False]
    browser.click(header(project) + " [data-row-menu]")
    browser.wait("the header's menu", lambda: count(browser, "[data-row-menu-list] [data-menu-item]") == 4)
    items = browser.script(
        "return [...document.querySelectorAll('[data-row-menu-list] [data-menu-item]')].map((b) => b.dataset.menuItem)")
    assert items == ["rename", "emoji", "new-session", "delete"], items
    browser.shot("project-header-hover")
    browser.click("aside [data-row-menu-backdrop]")
    browser.wait("the menu closed", lambda: count(browser, "[data-row-menu-list]") == 0)

    # Folding is remembered across a reload, and the open session keeps
    # its row in the folded section.
    click_row(browser, header(project) + " [data-section-toggle]")
    browser.wait("the folded section", lambda: browser.script(
        "return document.querySelector(arguments[0]).dataset.open", section(project)) == "false")
    assert open_session_id(browser) == made
    assert section_of(browser, made) == "project:" + project, "the open session's row left the folded section"
    browser.shot("project-folded")
    browser.go(LINK.split("#")[0])
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.wait("the sections", lambda: count(browser, section(project)) == 1)
    assert browser.script("return document.querySelector(arguments[0]).dataset.open", section(project)) == "false"
    click_row(browser, header(project) + " [data-section-toggle]")
    browser.wait("the open section", lambda: browser.script(
        "return document.querySelector(arguments[0]).dataset.open", section(project)) == "true")
    print("a folded section stays folded after a reload")

    # The editor: closing with unsaved edits asks first; a rename saves.
    hover(browser, header(project))
    header_action(browser, project, "rename")
    browser.wait("the editor", lambda: browser.script(
        "const e = document.querySelector('#project-agents-md'); return !!e && !e.disabled && e.value.includes('one line')"))
    assert browser.text("#sheet h2") == "Project"
    set_text(browser, "#project-name", "e2e-renamed")
    browser.click("#sheet h2 ~ button")
    browser.wait("the question", lambda: count(browser, "[data-discard-box]") == 1)
    browser.shot("project-discard")
    browser.click("#sheet [data-discard-box] button:not([data-discard])")
    browser.wait("the editor kept", lambda: count(browser, "[data-discard-box]") == 0)
    assert browser.script("return document.querySelector('#project-name').value") == "e2e-renamed"
    browser.click("#project-save")
    browser.wait("the renamed header", lambda: "e2e-renamed" in browser.text(header(project)))
    print("the editor asks before dropping edits, and renamed the project")

    # A change made elsewhere meanwhile: the save is refused and reloads.
    hover(browser, header(project))
    header_action(browser, project, "rename")
    browser.wait("the editor", lambda: browser.script(
        "const e = document.querySelector('#project-agents-md'); return !!e && !e.disabled"))
    with open(os.path.join(HOME, ".cookie-agent", "projects", project, "AGENTS.md"), "w") as file:
        file.write("Changed on disk.\n")
    set_text(browser, "#project-agents-md", "Mine.\n")
    browser.click("#project-save")
    browser.wait("the conflict", lambda: count(browser, "[data-editor-reload]") == 1)
    assert "changed since" in browser.text("[data-editor-error]"), browser.text("[data-editor-error]")
    browser.shot("project-conflict")
    browser.click("[data-editor-reload]")
    browser.wait("the reloaded editor", lambda: browser.script(
        "return document.querySelector('#project-agents-md').value") == "Changed on disk.\n")
    browser.click("#sheet h2 ~ button")
    browser.wait("the closed editor", lambda: count(browser, "#sheet") == 0)
    print("a project changed meanwhile refuses the save and reloads")

    # Delete: refused while a session of the project runs, naming it.
    click_row(browser, 'aside [data-session-row="%s"] [data-session]' % made)
    browser.wait("the session", lambda: open_session_id(browser) == made)
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    hover(browser, header(project))
    header_action(browser, project, "delete")
    browser.wait("the confirmation", lambda: count(browser, "aside [data-project-confirm-box]") == 1)
    question = browser.text("aside [data-project-confirm-box] p")
    assert "e2e-renamed" in question and "2 sessions" in question and "memor" in question, question
    browser.shot("project-delete-confirm")
    browser.click("aside [data-project-delete-confirm]")
    browser.wait("the refusal", lambda: "running" in browser.text("aside [data-project-error]"))
    print("a project with a running session is not deleted:", browser.text("aside [data-project-error]"))
    browser.type("#composer", ESCAPE + ESCAPE)
    idle(browser, "the cancelled run")
    hover(browser, header(project))
    header_action(browser, project, "delete")
    browser.wait("the confirmation", lambda: count(browser, "aside [data-project-confirm-box]") == 1)
    browser.click("aside [data-project-delete-confirm]")
    browser.wait("the deleted project", lambda: count(browser, section(project)) == 0)
    assert not os.path.exists(os.path.join(HOME, ".cookie-agent", "projects", project))
    assert count(browser, 'aside [data-session-row="%s"]' % made) == 0
    print("deleted the project with its sessions:", browser.text("#status"))


def phone_section_of(phone, session):
    """The section key a session's row is listed under in the sessions."""
    return phone.script(
        "const r = document.querySelector('#sidebar [data-session-row=\"' + arguments[0] + '\"]');"
        "return r && r.closest('[data-project-section]').dataset.projectSection",
        session,
    )


def projects_phone():
    """Projects on a phone: a long press on a header shows its buttons, a
    long press on a row offers its ⋮, Rename, and Delete while the finger
    still holds it, and the ⋮'s sheet moves the row into a project and back
    out."""
    phone = Browser()
    try:
        phone.phone(375, 800)
        phone.go(LINK)
        phone.wait("the connection", lambda: phone.text("#connected") != "")
        # A phone opens on its sessions, over a new session.
        phone.wait("the sessions", lambda: count(phone, "#sidebar [data-project-section]") >= 2)
        project = phone.script(
            "const h = document.querySelector('#sidebar [data-project-header]:not([data-project-header=none])');"
            "return h ? h.dataset.projectHeader : null"
        )
        assert project, "no project section"
        target = '#sidebar [data-project-header="%s"]' % project
        long_press(phone, target + " [data-section-toggle]")
        phone.wait("the header's ⋯", lambda: count(phone, target + " [data-row-menu]") == 1)
        phone.shot("phone-project-header")
        row = phone.script(
            "const r = document.querySelector('#sidebar [data-project-section=none] [data-session-row]');"
            "return r ? r.dataset.sessionRow : null"
        )
        # The row's actions show while the finger still holds it: a press
        # the page gets, not yet let go.
        held = '#sidebar [data-session-row="%s"] [data-session]' % row
        finger = (
            "const b = document.querySelector(arguments[0]), r = b.getBoundingClientRect();"
            "b.dispatchEvent(new PointerEvent(arguments[1], {pointerType: 'touch', pointerId: 9, isPrimary: true,"
            " clientX: r.left + 30, clientY: r.top + r.height / 2, bubbles: true}))"
        )
        phone.script(finger, held, "pointerdown")
        actions = "#sidebar [data-delete-actions]"
        phone.wait("the row's actions while held", lambda: count(phone, actions + " [data-reveal-item=move]") == 1, timeout=5)
        phone.script(finger, held, "pointerup")
        phone.wait("the row's actions", lambda: count(phone, actions + " [data-reveal-item=move]") == 1)
        # Every action laid out flat, no ⋮: Rename first, Delete and Cancel last.
        labels = phone.script(
            "return [...document.querySelectorAll(arguments[0] + ' button')].map((b) => b.innerText.trim())", actions
        )
        assert labels[0] == "Rename" and labels[-2:] == ["Delete…", "Cancel"], labels
        assert "Move to project…" in labels and count(phone, actions + " [data-row-menu]") == 0, labels
        fits(phone, "the row's actions")
        phone.shot("phone-row-actions")
        # Its Move to project… moves the row into the project, and back out.
        for target, section in ((project, "project:" + project), ("none", "none")):
            if target == "none":
                long_press(phone, '#sidebar [data-session-row="%s"] [data-session]' % row)
                phone.wait("the row's actions", lambda: count(phone, actions + " [data-reveal-item=move]") == 1)
            phone.click(actions + " [data-reveal-item=move]")
            phone.wait("the picker", lambda: count(phone, "#sheet [data-move-to]") >= 2)
            phone.click('#sheet [data-move-to="%s"]' % target)
            phone.wait("the closed picker", lambda: count(phone, "#sheet") == 0)
            phone.click("main [data-sidebar-toggle]")
            phone.wait("the moved row", lambda: phone_section_of(phone, row) == section)
        print("phone: long presses show the header's buttons and every action of the row, flat, the row's while held; its Move to project… moved it in and out")
    finally:
        phone.close()


# The mock OAuth server the daemon's `oauth-*` MCP servers sign in to
# (mock-oauth.py).
OAUTH_SERVER = os.environ.get("OAUTH_SERVER", "")


def mcp_state(browser, server):
    return browser.text('#page [data-server="%s"] .mcp-state' % server)


def window_handles(browser):
    return call("GET", browser.path("/window/handles"))


def signed_in(browser, server):
    """Waits for the page to say it signed in to `server`, and for the
    server to connect."""
    browser.wait(
        "the sign-in to %s" % server,
        lambda: "Signed in to %s" % server in browser.text("#mcp-sign-in-outcome"),
        timeout=40,
    )
    browser.wait("%s connected" % server, lambda: mcp_state(browser, server) == "connected", timeout=40)


def authorization_redirect(authorization_url):
    """Where the mock authorization server sends the browser: the page with
    a code and the state."""

    class Stop(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *_):
            return None

    try:
        urllib.request.build_opener(Stop).open(authorization_url, timeout=10)
    except urllib.error.HTTPError as error:
        if error.code == 302:
            return error.headers["location"]
        raise
    raise AssertionError("the authorization server did not redirect")


# Makes `window.open` hand the page a stand-in tab, so the authorization URL
# goes nowhere and the scenario reads it, as when the sign-in ends in a
# browser that cannot hand it back.
FAKE_TAB = "window.open = () => (window.fakeTab = {location: {}, close() {}})"


def address_is_clean(browser):
    href = browser.script("return location.href")
    assert "code=" not in href and "state=" not in href and "oauth=" not in href, href


def sign_in_shots(browser):
    """With SCREENSHOT_DIR set, the MCP servers with a sign-in waiting, on a
    desktop and a phone, light and dark."""
    if not SCREENSHOTS:
        return
    for scheme in ("light", "dark"):
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
        browser.resize(1280, 900)
        settle(browser)
        browser.shot("mcp-sign-in-desktop-" + scheme)
        browser.phone(390, 844)
        settle(browser)
        browser.shot("mcp-sign-in-phone-" + scheme)
    browser.cdp("Emulation.setEmulatedMedia", {"features": []})
    browser.resize(1280, 900)


def mcp_sign_in(browser):
    """Signing in to MCP servers that want OAuth, once connected from their
    rows, with the page as the redirect: through a new tab that hands the callback back over the
    BroadcastChannel and closes, in the same tab when the browser blocks
    the new one, and by pasting the address the browser landed on, with a
    cancel. A callback is cleaned out of the address bar at once, and one
    whose state is stale or unknown is refused."""
    page = LINK.split("#")[0]
    redirect = page + "?oauth=callback"
    browser.resize(1280, 900)
    open_section(browser, "mcp")
    # No session wants them yet, so they have not started (MCP servers on
    # demand); connecting one from its row is how it comes to ask for the
    # sign-in.
    for server in ("oauth-tab", "oauth-same", "oauth-paste"):
        browser.wait("%s not started" % server, lambda: mcp_state(browser, server) == "disconnected")
    browser.shot("mcp-not-started")
    for server in ("oauth-tab", "oauth-same", "oauth-paste"):
        browser.click('#page [data-server="%s"] [data-mcp-reconnect]' % server)
        browser.wait("%s to need a sign-in" % server, lambda: mcp_state(browser, server) == "needs_auth", timeout=40)
        # Wanting a sign-in is the answer, not a failed change.
        browser.wait("%s to say so" % server, lambda: "`%s` needs a sign-in" % server in browser.text("#status"))
    browser.wait("the sign-in buttons", lambda: count(browser, "#page [data-mcp-sign-in]") == 3)
    assert count(browser, "#page [data-https-warning]") == 0, "a loopback page warned about http"
    browser.shot("mcp-sign-in")

    # A new tab: it comes back to the page, which hands the callback to
    # this tab and closes.
    before = window_handles(browser)
    browser.click('#page [data-server="oauth-tab"] [data-mcp-sign-in]')
    signed_in(browser, "oauth-tab")
    browser.wait("the callback tab to close", lambda: window_handles(browser) == before)
    registrations = json.load(urllib.request.urlopen(OAUTH_SERVER + "/registrations", timeout=10))
    assert registrations[-1]["redirect_uris"] == [redirect], registrations[-1]
    assert registrations[-1]["application_type"] == "native", registrations[-1]
    assert count(browser, "#mcp-sign-ins") == 0, "the finished sign-in still waits"
    browser.shot("mcp-signed-in")
    print("signed in through a new tab, which handed the callback back and closed")

    # The same tab, when the browser blocks the new one.
    browser.script("window.open = () => null")
    browser.click('#page [data-server="oauth-same"] [data-mcp-sign-in]')
    browser.wait("the page to come back", lambda: browser.script("return document.readyState") == "complete"
                 and count(browser, '#page[data-view="mcp"]') == 1, timeout=40)
    address_is_clean(browser)
    signed_in(browser, "oauth-same")
    address_is_clean(browser)
    print("signed in in the same tab; the callback left the address bar at once")

    # The paste fallback: a mistaken address leaves the sign-in waiting, a
    # tampered state ends it, a cancel clears it, and the right address
    # finishes it.
    browser.script(FAKE_TAB)
    paste = '#page [data-sign-in="oauth-paste"]'
    browser.click('#page [data-server="oauth-paste"] [data-mcp-sign-in]')
    browser.wait("the waiting sign-in", lambda: count(browser, paste) == 1)
    browser.shot("mcp-sign-in-paste")
    browser.click(paste + " [data-sign-in-cancel]")
    browser.wait("the cancelled sign-in", lambda: count(browser, paste) == 0)
    browser.wait("the cancel", lambda: "cancelled" in browser.text('#page [data-server="oauth-paste"]'))
    print("cancelled a sign-in")

    browser.click('#page [data-server="oauth-paste"] [data-mcp-sign-in]')
    browser.wait("the waiting sign-in", lambda: count(browser, paste) == 1)
    sign_in_shots(browser)
    callback = authorization_redirect(browser.script("return window.fakeTab.location.href"))
    assert callback.startswith(redirect + "&code="), callback
    set_text(browser, paste + " [data-sign-in-paste]", callback.replace(page, page + "elsewhere/"))
    browser.click(paste + " [data-sign-in-finish]")
    browser.wait("the mistake", lambda: "not the OAuth callback" in browser.text("#mcp-sign-in-outcome"))
    assert count(browser, paste) == 1, "a mistaken address ended the sign-in"
    tampered = re.sub(r"state=[^&]+", "state=tampered", callback)
    set_text(browser, paste + " [data-sign-in-paste]", tampered)
    browser.click(paste + " [data-sign-in-finish]")
    browser.wait("the refused state", lambda: browser.script(
        "const e = document.querySelector('#mcp-sign-in-outcome'); return e && e.dataset.outcome") == "failed"
        and "not the OAuth callback" not in browser.text("#mcp-sign-in-outcome"))
    browser.wait("the ended sign-in", lambda: count(browser, paste) == 0)
    print("a mismatched state is refused and ends the sign-in")

    browser.click('#page [data-server="oauth-paste"] [data-mcp-sign-in]')
    browser.wait("the waiting sign-in", lambda: count(browser, paste) == 1)
    callback = authorization_redirect(browser.script("return window.fakeTab.location.href"))
    set_text(browser, paste + " [data-sign-in-paste]", callback)
    browser.click(paste + " [data-sign-in-finish]")
    signed_in(browser, "oauth-paste")
    browser.wait("the finished sign-in", lambda: count(browser, paste) == 0)
    print("signed in by pasting the address the browser landed on")

    # A callback whose sign-in waited too long, or that this browser did not
    # start, is refused and leaves the address bar too.
    browser.script(
        "localStorage.setItem('cookie.oauth_pending', JSON.stringify("
        "{stale: {server: 'oauth-tab', expires_at: Date.now() - 1000}}))"
    )
    browser.go(redirect + "&code=old&state=stale")
    browser.wait("the expired sign-in", lambda: browser.script(
        "const e = document.querySelector('#oauth-landing'); return e && e.dataset.landing") == "expired")
    address_is_clean(browser)
    assert "stale" not in (browser.script("return localStorage.getItem('cookie.oauth_pending')") or "")
    browser.shot("oauth-landing-expired")
    browser.go(redirect + "&code=unknown-code&state=unknown")
    browser.wait("the unknown sign-in", lambda: browser.script(
        "const e = document.querySelector('#oauth-landing'); return e && e.dataset.landing") == "unknown")
    address_is_clean(browser)
    shown = browser.script("return document.querySelector('#oauth-landing-address').value")
    assert "code=unknown-code" in shown and "state=unknown" in shown, shown
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    browser.shot("oauth-landing-unknown")
    browser.click("#oauth-landing-close")
    browser.wait("the dismissed banner", lambda: count(browser, "#oauth-landing") == 0)
    for server in ("oauth-tab", "oauth-same", "oauth-paste"):
        open_section(browser, "mcp")
        browser.wait("%s still connected" % server, lambda: mcp_state(browser, server) == "connected")
    print("stale and unknown callbacks are refused and leave the address bar")
    http_warning()


def http_warning():
    """A page on plain http at an address that is not loopback warns that
    most authorization servers refuse its redirect, and still offers
    sign-in. Chrome resolves the name to this machine's loopback, where the
    daemon listens; a server added from the page (runtime only) needs the
    sign-in, as the others are signed in by now."""
    host = "cookie-agent.test"
    browser = Browser(switches=["--host-resolver-rules=MAP %s 127.0.0.1" % host])
    try:
        browser.resize(1280, 900)
        browser.go(LINK.replace("127.0.0.1", host))
        browser.wait("the connection", lambda: browser.text("#connected") != "")
        open_section(browser, "mcp")
        browser.wait("the MCP panel", lambda: count(browser, "#mcp-new") == 1)
        browser.click("#mcp-new")
        browser.type("#mcp-name", "oauth-http")
        browser.script(
            "const select = document.querySelector('#mcp-transport');"
            "select.value = 'http'; select.dispatchEvent(new Event('change'))"
        )
        browser.type("#mcp-endpoint", OAUTH_SERVER + "/mcp")
        browser.click("#mcp-save")
        row = '#page [data-server="oauth-http"]'
        browser.wait("the new server to need a sign-in", lambda: mcp_state(browser, "oauth-http") == "needs_auth", timeout=40)
        browser.wait("the warning", lambda: count(browser, row + " [data-https-warning]") == 1)
        assert count(browser, row + " [data-mcp-sign-in]") == 1, "the warning took the sign-in away"
        assert "remote-access" in browser.script(
            "return document.querySelector(arguments[0]).getAttribute('href')", row + " [data-https-warning] a")
        browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'start'})", row)
        browser.shot("mcp-sign-in-http-warning")
        browser.phone(390, 844)
        browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'start'})", row)
        browser.shot("mcp-sign-in-http-warning-phone")
        browser.click(row + " [data-row-menu]")
        browser.click('[data-row-menu-list] [data-menu-item="remove"]')
        browser.wait("the removed server", lambda: count(browser, row) == 0)
        print("a plain http page away from loopback warns, and still offers sign-in")
    finally:
        browser.close()


def connect(browser):
    """Opens the page from the link `cookie web` prints, as a desktop."""
    browser.resize(1280, 900)
    browser.go(LINK)
    browser.wait("the connection", lambda: browser.text("#connected") != "")
    assert browser.script("return location.hash") == "", "the token stayed in the address bar"


def catalog_refresh():
    """Both refresh entry points share one request, and the live menu keeps
    its own focus, query and keyboard highlight across catalog notifications."""
    fixture_path = os.path.join(os.path.dirname(__file__), "catalog-refresh.js")
    with open(fixture_path, encoding="utf-8") as file:
        fixture = file.read()

    def install_fixture(browser, peer_version=None):
        browser.cdp("Page.addScriptToEvaluateOnNewDocument", {
            "source": f"window.catalogPeerVersion = {json.dumps(peer_version)};\n" + fixture
        })

    settings = "#page [data-refresh-models]"
    shortcut = "#sheet [data-refresh-models]"
    search = "#sheet [data-model-search]"
    models = "#sheet [data-model-list] [data-model]"
    status = "[role=status][data-refresh-status]"
    existing = models + '[data-model="custom.local/test"]'
    earlier = models + '[data-model="custom.local/earlier"]'
    arrow_down = "\ue015"

    def focused(browser, selector):
        return browser.script("return document.activeElement.matches(arguments[0])", selector)

    def requests(browser):
        return browser.script("return catalogFixture.requests.length")

    def shot(browser, name):
        if not SCREENSHOTS:
            return
        for scheme in ("dark", "light"):
            browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
            settle(browser)
            browser.shot(f"{name}-{scheme}")

    browser = Browser()
    try:
        install_fixture(browser)
        connect(browser)
        browser.wait("the initial model catalog", lambda: browser.script("return catalogFixture.ready()"))
        open_section(browser, "settings", "providers")
        set_text(browser, "#provider-search", "openai")
        provider = '#page [data-provider="openai"]'
        browser.wait("the provider list", lambda: count(browser, provider) == 1)
        browser.click(settings)
        browser.wait("the pending refresh", lambda: count(browser, "#page " + status + '[data-refresh-status=pending]') == 1)
        assert count(browser, provider) == 1 and focused(browser, settings)
        browser.script("document.querySelector(arguments[0]).click()", settings)
        assert requests(browser) == 1
        shot(browser, "catalog-refresh-settings-pending")

        close_sheet(browser)
        new_session(browser)
        browser.click("#model-chip")
        browser.wait("the model menu", lambda: count(browser, existing) == 1 and focused(browser, search))
        assert count(browser, shortcut + '[aria-disabled=true]') == 1
        browser.script("document.querySelector(arguments[0]).click()", shortcut)
        assert requests(browser) == 1, "switching surfaces did not start another refresh"
        set_text(browser, search, "scripted")
        browser.type(search, arrow_down)
        highlighted = existing + "[data-active=true]"
        browser.wait("the highlighted model", lambda: count(browser, highlighted) == 1)
        browser.script("catalogFixture.reply(0, {result: {models_dev: 'unavailable', chatgpt: 'changed'}})")
        partial = "#sheet " + status + "[data-refresh-status=unavailable]"
        browser.wait("the partial result", lambda: count(browser, partial) == 1 and bool(browser.text(partial)))
        assert count(browser, highlighted) == 1 and focused(browser, search)
        shot(browser, "catalog-refresh-menu-partial")

        browser.click(shortcut)
        browser.wait("a retry from the menu", lambda: requests(browser) == 2)
        assert focused(browser, shortcut) and count(browser, existing) == 1
        browser.script("catalogFixture.reply(1, {error: {code: -32603, message: 'fixture error'}})")
        browser.wait("the failure", lambda: count(browser, "#sheet " + status + "[data-refresh-status=failed]") == 1)
        assert focused(browser, shortcut) and count(browser, highlighted) == 1

        # Another client inserts a matching model before the active one.
        browser.script("document.querySelector(arguments[0]).focus()", search)
        browser.script("catalogFixture.publish(['earlier', 'test'])")
        browser.wait("the new model", lambda: count(browser, earlier) == 1)
        assert browser.script("return document.activeElement.value") == "scripted" and focused(browser, search)
        assert count(browser, highlighted) == 1
        assert requests(browser) == 2

        # If the highlighted model is removed, Enter cannot pick its old
        # neighbour. If a focused row leaves, focus returns to search.
        browser.script("document.querySelector(arguments[0]).focus()", existing)
        browser.script("catalogFixture.publish(['earlier'])")
        browser.wait("the removed model", lambda: count(browser, existing) == 0 and focused(browser, search))
        browser.type(search, ENTER)
        assert count(browser, shortcut) == 1, "Enter picked a different row after the highlighted one was removed"
        browser.script("catalogFixture.publish([])")
        browser.wait("an empty catalog", lambda: count(browser, "#sheet [data-model-none]") == 1)
        assert count(browser, models) == 0 and count(browser, shortcut) == 1 and focused(browser, search)
        browser.script("catalogFixture.publish(['test'])")
        browser.wait("the model returned", lambda: count(browser, existing) == 1)
        assert count(browser, "#sheet [data-active=true]") == 0 and focused(browser, search)
        browser.type(search, arrow_down + ENTER)
        browser.wait("explicitly choosing the returned model", lambda: count(browser, "#sheet") == 0)
        browser.phone(390, 844)
        settle(browser)
        browser.click("#model-chip")
        browser.wait("the phone's refresh shortcut", lambda: count(browser, shortcut + "[aria-label]") == 1)
        assert not focused(browser, search), "the model menu opened the phone's keyboard"
        shot(browser, "catalog-refresh-phone")
        browser.check()
    finally:
        browser.close()

    browser = Browser()
    try:
        # A pre-4 daemon isn't a same-major daemon missing one feature: it
        # cannot connect at all, and the client never asks for its catalog.
        install_fixture(browser, peer_version="3.6.0")
        browser.resize(1280, 900)
        browser.go(LINK)
        browser.wait("the incompatible daemon to be refused", lambda: count(browser, 'form [role="alert"]') == 1)
        assert count(browser, "#connected") == 0 and count(browser, "#composer") == 0
        assert not browser.script("return catalogFixture.ready()") and requests(browser) == 0
        browser.check()
    finally:
        browser.close()


def basics(browser):
    """The fresh page, the manifest and the service worker, then a first
    session: streamed markdown, a tool call that asks for approval, and a
    slow run steered, queued behind, and cancelled."""
    print("connected:", browser.text("#connected"))
    browser.shot("fresh-connect")
    print("the fresh page's composer keeps its text clear of its buttons")
    assert browser.script(
        "return document.querySelector('link[rel=manifest]').getAttribute('href')"
    ) == "manifest.webmanifest"
    home_screen()
    service_worker(browser)

    # A new session from the first message; streamed markdown.
    send(browser, "show me markdown")
    browser.wait("the markdown", lambda: "A heading" in browser.text("#transcript"))
    browser.wait(
        "the highlighted code",
        lambda: browser.script(
            "return document.querySelector('#transcript code.language-rust[data-highlighted]') !== null"
        ),
    )
    assert browser.script("return document.querySelector('#transcript h1') !== null")
    assert browser.script("return document.querySelector('#transcript strong') !== null")
    # Math, from LaTeX's delimiters and `$$`, is typeset with the bundled
    # KaTeX, which the page's Content-Security-Policy lets it load.
    browser.wait(
        "the typeset math",
        lambda: browser.script(
            "return document.querySelector('#transcript .math-inline[data-typeset] .katex') !== null"
            " && document.querySelector('#transcript .math-display[data-typeset] .katex-display') !== null"
        ),
    )
    print("streamed markdown rendered, highlighted, and typeset")
    browser.shot("markdown")

    # A tool call that asks for approval.
    send(browser, "use the tool")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "")
    browser.click("#approvals-badge")
    browser.wait("the approval sheet", lambda: "bash" in browser.text("#sheet").lower() or "printf" in browser.text("#sheet"))
    browser.shot("approval")
    browser.click("#sheet [data-decision=approve_once]")
    idle(browser, "the tool's answer", text="The tool ran.")
    if "hello from the tool" not in browser.text("#transcript"):
        browser.click("#transcript [data-action=toggle-tool]")
    browser.wait("the tool output", lambda: "hello from the tool" in browser.text("#transcript"))
    print("approved the tool; its terminal output shows")

    # Steer, queue, and cancel a slow run.
    browser.script(
        "const sheet = document.querySelector('#sheet'); if (sheet) sheet.querySelector('button').click()"
    )
    send(browser, "go slow")
    browser.wait("the slow run", lambda: "word3" in browser.text("#transcript"))
    send(browser, "steer this way")
    browser.wait(
        "the steered message",
        lambda: "steer this way" in browser.text("#queue") or "steer this way" in browser.text("#transcript"),
    )
    print("steered the running run")
    send(browser, "queued one", ALT + ENTER + NULL)
    browser.wait("the queued message", lambda: "queued one" in browser.text("#queue"))
    browser.shot("queue")
    print("queued behind the run")
    browser.type("#composer", ESCAPE + ESCAPE)
    browser.wait(
        "the cancelled run",
        lambda: count(browser, "#working") == 0
        and browser.script("return document.querySelector('#composer').value").find("queued one") >= 0,
        timeout=40,
    )
    idle(browser, "the cancelled run's end")
    print("cancelled the run; the queued message came back to the composer")
    browser.shot("cancelled")
    clear_composer(browser)


def narrow(browser):
    """A phone-sized window: no sideways scroll, the sessions as the page."""
    browser.resize(375, 800)
    time.sleep(0.5)
    overflow = browser.script(
        "return document.documentElement.scrollWidth - document.documentElement.clientWidth"
    )
    assert overflow <= 0, "the page scrolls sideways by %s px" % overflow
    browser.click("main [data-sidebar-toggle]")
    browser.wait("the sessions", lambda: count(browser, SESSIONS_PAGE) == 1 and browser.text("#sidebar") != "")
    browser.shot("narrow-sessions")
    browser.script("document.querySelector('#sidebar [data-sidebar-toggle]').click()")
    browser.wait("the closed sessions", lambda: count(browser, SESSIONS_PAGE) == 0)
    browser.shot("narrow")
    print("the narrow layout fits and shows the sessions as the page")


def foreign_origin(browser):
    """The other daemon's page, of a foreign origin, connects to this
    daemon: the token is the guard. A connection that fails before its
    handshake says what to check."""
    browser.resize(1280, 900)
    page, fragment = LINK.split("#")
    token = urllib.parse.parse_qs(fragment)["token"][0]
    browser.go(OTHER_PAGE)
    browser.script(REMEMBER_DAEMON, "ws" + page[len("http"):] + "ws", token)
    browser.go(OTHER_PAGE)
    browser.wait("the connection from a foreign origin", lambda: browser.text("#connected") != "")
    print("a page of a foreign origin connects with the token")
    browser.script(REMEMBER_DAEMON, UNREACHABLE, token)
    browser.go(OTHER_PAGE)
    browser.wait("the refusal hint", lambda: "Check the daemon URL" in browser.text())
    print("a connection refused before its handshake points at the URL and the daemon")
    browser.shot("refused")
    # Back to this daemon's page for whatever runs next.
    connect(browser)


def onboarding(browser):
    """A daemon that is not set up offers the first-run sheet on connecting:
    how agents run, then the models path's steps (a provider, the common
    ones first, and one Models step; there is no starter kit) and the
    optional Tools; "Not now" closes it for good in this browser, and
    Settings reopens it. A daemon that is set up offers nothing; its
    sheet's Models step builds the default model's fallback list, and the
    helper models fold under Customize. The ACP path links an agent instead of the models, and checks it
    (docs/site/specs/acp-onboarding.md section 9)."""
    browser.resize(1280, 900)
    view(browser, "settings")
    browser.wait("the set-up daemon's onboarding answer", lambda: count(browser, "#settings-onboard") == 1)
    assert count(browser, "#onboarding") == 0, "a set-up daemon offered the first-run sheet"
    browser.go(OTHER_LINK)
    browser.wait("the other daemon", lambda: browser.text("#connected") != "")
    browser.wait("the first-run sheet", lambda: count(browser, "#onboarding") == 1)
    steps = browser.script(
        "return [...document.querySelectorAll('#onboarding [data-step]')].map(s => s.dataset.step)"
    )
    assert steps == ["start", "provider", "default-model", "tools", "address"], steps
    assert browser.script(
        "return document.querySelector('#onboarding [data-step=start]').getAttribute('aria-current')"
    ) == "step", "the sheet opens on how agents run"
    assert browser.script(
        "return document.querySelector('#onboarding [data-path=models]').getAttribute('aria-pressed')"
    ) == "true", "the models path is the one chosen"
    browser.shot("onboarding-start-desktop")
    browser.click("#onboarding-next")
    browser.wait("the provider step", lambda: count(browser, "#onboarding-connected") == 1)
    browser.shot("onboarding-provider-desktop")
    # The common providers first; every other behind All providers.
    browser.click("#onboarding [data-all-providers]")
    browser.wait("every provider", lambda: count(browser, "#onboarding #provider-search") == 1)
    assert count(browser, "#onboarding [data-provider]") > 0, "the provider step lists the connect forms"
    browser.click("#onboarding-next")
    browser.wait("the models step", lambda: count(browser, "#onboarding [data-model-search]") == 1)
    assert "No model is available yet" in browser.text("#onboarding [data-onboarding-body]")
    # Next waits for a default model; the steps passed show they were
    # skipped.
    assert browser.script("return document.querySelector('#onboarding-next').disabled"), "Next without a default model"
    assert browser.script(
        "return document.querySelector('#onboarding [data-step=provider]').dataset.skipped"
    ) == "true", "the provider step passed without a provider is not marked skipped"
    browser.click("#onboarding-back")
    browser.wait("the provider step again", lambda: count(browser, "#onboarding-connected") == 1)
    browser.phone(390, 844)
    settle(browser)
    fits(browser, "the first-run sheet")
    browser.shot("onboarding-provider-phone")
    browser.resize(1280, 900)
    print("a daemon without a provider offers the first-run sheet's steps")

    # Not now: closed, and closed again after a reload.
    browser.click("#onboarding-not-now")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    browser.go(OTHER_PAGE)
    browser.wait("the other daemon again", lambda: browser.text("#connected") != "")
    view(browser, "settings")
    browser.wait("Settings' Set up Cookie", lambda: count(browser, "#settings-onboard") == 1)
    assert count(browser, "#onboarding") == 0, "Not now did not stay"
    print("Not now keeps the sheet closed in this browser")

    # Settings reopens it.
    browser.click("#settings-onboard")
    browser.wait("the reopened sheet", lambda: count(browser, "#onboarding") == 1)
    browser.click("#onboarding-not-now")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    print("Settings' Set up Cookie reopens the sheet")
    connect(browser)

    # The Models step builds the default model's fallback list, each model
    # in its place by its display name; the helper models fold under
    # Customize.
    view(browser, "settings")
    browser.wait("Settings' Set up Cookie", lambda: count(browser, "#settings-onboard") == 1)
    browser.click("#settings-onboard")
    browser.wait("the sheet on the set-up daemon", lambda: count(browser, "#onboarding") == 1)
    browser.click("#onboarding [data-step=default-model]")
    browser.wait("the models step", lambda: count(browser, "#onboarding [data-model]") > 0)
    assert "custom.local/test" in browser.text("#onboarding [data-current-model]")
    chosen = '#onboarding [data-chosen-model="custom.local/test"]'
    browser.click('#onboarding [data-model="custom.local/test"]')
    browser.wait("the list", lambda: count(browser, chosen) == 1)
    assert browser.script("return document.querySelector(arguments[0]).dataset.position", chosen) == "1"
    assert "Scripted Model" in browser.text(chosen), browser.text(chosen)
    folded = "return document.querySelector('#onboarding [data-helper-models]').open"
    assert not browser.script(folded), "the helper models are not folded"
    browser.click("#onboarding [data-helper-models] summary")
    browser.wait("the helper models", lambda: browser.script(folded) and shown(browser, "#onboarding [data-helper-model=small_model] select"))
    browser.shot("onboarding-fallback-list-desktop")
    browser.click(chosen + " [data-remove-model]")
    browser.wait("the model taken out", lambda: count(browser, chosen) == 0)
    assert browser.script(
        "return document.querySelector('#onboarding [data-model=\"custom.local/test\"]').getAttribute('aria-pressed')"
    ) == "false", "the removed model is still marked added"
    browser.click("#onboarding-not-now")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    print("the Models step builds a fallback list; the helper models fold under Customize")

    # The ACP path: an agent instead of the models, declared at once, so it
    # can be checked; the models' steps make way for its own.
    view(browser, "settings")
    browser.wait("Settings' Set up Cookie", lambda: count(browser, "#settings-onboard") == 1)
    browser.click("#settings-onboard")
    browser.wait("the sheet again", lambda: count(browser, "#onboarding") == 1)
    browser.click("#onboarding [data-step=start]")
    browser.wait("how agents run", lambda: count(browser, "#onboarding [data-path=acp]") == 1)
    browser.click("#onboarding [data-path=acp]")
    browser.click("#onboarding [data-path=models]")
    steps = browser.script(
        "return [...document.querySelectorAll('#onboarding [data-step]')].map(s => s.dataset.step)"
    )
    assert steps == ["start", "acp-agent", "tools", "address"], steps
    browser.click("#onboarding-next")
    browser.wait("the ACP agent step", lambda: count(browser, "#onboarding-acp-add") == 1)
    # Another agent's fields, whatever presets the daemon found.
    browser.click("#onboarding [data-acp-preset=other]")
    assert browser.script(
        "return document.querySelector('#onboarding [data-acp-preset=other]').getAttribute('aria-pressed')"
    ) == "true"
    browser.type("#onboarding [data-acp-field=id]", "gemini")
    browser.type("#onboarding [data-acp-field=command]", "gemini --experimental-acp")
    browser.click("#onboarding-acp-add")
    browser.wait("the linked agent", lambda: count(browser, "#onboarding [data-acp-agent=gemini]") == 1)
    # The agent can list from the daemon's status before the reply that
    # says it was added.
    browser.wait("the added note", lambda: "Added `gemini`" in browser.text("#onboarding-acp-note"))
    assert browser.script(
        "return document.querySelector('#onboarding [data-acp-field=id]').value"
    ) == "gemini", "the fields keep what was typed as the status changes"
    assert count(browser, "#onboarding") == 1, "linking an agent kept the sheet open"
    browser.shot("onboarding-acp-agent-desktop")
    browser.click("#onboarding-next")
    browser.wait("the Tools step", lambda: count(browser, "#onboarding-default-agent") == 1)
    browser.shot("onboarding-tools-desktop")
    browser.click("#onboarding-not-now")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    print("the ACP path links an agent and keeps the sheet open")

    # The Agents view lists the linked agent.
    view(browser, "agents")
    browser.wait("the agents panel", lambda: count(browser, "#agent-panel [data-agent-document=gemini]") == 1)
    browser.shot("agents-panel-desktop")
    print("the agents panel lists the linked ACP agent")


# How far the current step's tab is inside either side of the row of steps,
# and how far that row and the page are scrolled.
STEP_ROW = """
const tab = document.querySelector('#onboarding [data-step][aria-current=step]');
const row = tab.parentElement, a = tab.getBoundingClientRect(), b = row.getBoundingClientRect();
return {step: tab.dataset.step, left: Math.round(a.left - b.left), right: Math.round(b.right - a.right),
        scrolled: Math.round(row.scrollLeft), page: document.scrollingElement.scrollLeft};
"""


def step_shown(browser, step=None):
    """Waits until the tab of the current step (`step`, when given) is whole
    in the row of steps, and that the page did not scroll for it."""
    settle(browser)
    row = browser.script(STEP_ROW)
    print("a phone's row of steps:", row, flush=True)
    assert step is None or row["step"] == step, row
    assert row["left"] >= 0 and row["right"] >= 0, "the current step's tab is out of sight: %s" % row
    assert row["page"] == 0, "the page scrolled sideways: %s" % row


def address_shots(browser, name, selector):
    """Screenshots of the address form as it is, at each size and theme."""
    scroll = (
        "const body = document.querySelector(arguments[0] + ' [data-address-form]').parentElement;"
        "let box = body; while (box && getComputedStyle(box).overflowY !== 'auto') box = box.parentElement;"
        "if (box) box.scrollTop = arguments[1] ? box.scrollHeight : 0"
    )
    for size in ["desktop", "phone"]:
        if size == "phone":
            browser.phone(390, 844)
        else:
            browser.resize(1280, 900)
        for theme in ["light", "dark"]:
            browser.script("document.documentElement.classList.toggle('dark', arguments[0])", theme == "dark")
            settle(browser)
            browser.script(scroll, selector, False)
            browser.shot("%s-%s-%s" % (name, size, theme))
        if size == "phone":
            # The form's own targets: what the dialog is over is not its concern.
            small = [target for target in browser.script(SMALL_TARGETS) if "#session-share" not in target]
            assert browser.script(OVERFLOW) <= 0 and not small, "%s: %s" % (name, small)
            browser.script("document.documentElement.classList.remove('dark')")
            settle(browser)
            browser.script(scroll, selector, True)
            browser.shot("%s-phone-end" % name)
    browser.script("document.documentElement.classList.remove('dark')")
    browser.resize(1280, 900)
    settle(browser)


def address(browser):
    """Where the daemon can be reached (docs/site/specs/onboarding-address.md):
    onboarding's last step starts at what the configuration says, checks an
    address, stays on a refused one, and saves; the warning beside a link
    that opens only here leads to the same form, and goes once links have a
    public address."""
    config = os.path.join(HOME, ".cookie-agent", "config.toml")

    def configured():
        with open(config, encoding="utf-8") as file:
            return file.read()

    def answer():
        return browser.script(
            "return document.querySelector('[data-address-answer][aria-checked=true]').dataset.addressAnswer"
        )

    def check(field, what, text, good):
        browser.click("[data-address-check=%s]" % field)
        result = "[data-address-result=%s] [data-good=%s]" % (field, good)
        browser.wait(what, lambda: count(browser, result) == 1 and text in browser.text(result))

    def open_step():
        view(browser, "settings")
        browser.wait("Settings' Set up Cookie", lambda: count(browser, "#settings-onboard") == 1)
        browser.click("#settings-onboard")
        browser.wait("the sheet", lambda: count(browser, "#onboarding") == 1)
        browser.click("#onboarding [data-step=address]")
        browser.wait("the address step", lambda: count(browser, "#onboarding [data-address-form]") == 1)

    listen = re.search(r'^listen = "(.*)"$', configured(), re.MULTILINE).group(1)
    page = LINK.split("#")[0].rstrip("/")
    open_step()
    assert answer() == "other-people", "the answer is not the configuration's: %s" % answer()
    assert "http://%s" % listen in browser.text("[data-address-tunnel]"), browser.text("[data-address-tunnel]")
    # The page is on this computer's own address, which fills in nothing.
    assert browser.script("return document.querySelector('#address-page').value") == ""
    assert browser.script("return document.querySelector('[data-address-check=address-page]').disabled")
    browser.type("#address-page", "http://127.0.0.1:9")
    check("address-page", "an address nothing answers at", "Nothing answered there", "false")
    set_text(browser, "#address-page", page)
    assert count(browser, "[data-address-result=address-page] [data-good]") == 0, "the old answer stayed"
    check("address-page", "the page's address", "This URL reaches this Cookie.", "true")
    browser.type("#address-public", "http://" + listen)
    check("address-public", "the links' address", "Share links work at this URL.", "true")
    address_shots(browser, "step-other-people", "#onboarding")
    browser.click("#address-funnel")
    browser.wait("the funnel's line", lambda: "tailscale funnel" in browser.text("[data-address-tunnel]"))
    browser.click("#address-same")
    browser.wait("no address of their own", lambda: count(browser, "#address-public") == 0)
    address_shots(browser, "step-same-address", "#onboarding")
    browser.click("[data-address-answer=my-devices]")
    browser.wait("one address", lambda: count(browser, "#address-page") == 1 and count(browser, "#address-same") == 0)
    set_text(browser, "#address-page", "")
    browser.wait("how to get one", lambda: "tailscale serve" in browser.text("[data-address-form]"))
    address_shots(browser, "step-my-devices", "#onboarding")
    print("the address step starts at the configuration's answer and checks addresses")

    # A phone's row of steps shows the current one: where the sheet opens,
    # at each step on the way, and once a wide window is narrow.
    browser.click("#onboarding-not-now")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    browser.phone(390, 844)
    browser.wait("Settings' Set up Cookie on a phone", lambda: count(browser, "#settings-onboard") == 1)
    browser.script("document.querySelector('#settings-onboard').click()")
    browser.wait("the sheet on a phone", lambda: count(browser, "#onboarding") == 1)
    step_shown(browser)
    browser.script("document.querySelector('#onboarding [data-step=start]').click()")
    for step in ["start", "provider", "default-model", "tools", "address"]:
        step_shown(browser, step)
        if step != "address":
            browser.click("#onboarding-next")
    browser.resize(1280, 900)
    settle(browser)
    browser.phone(390, 844)
    step_shown(browser, "address")
    browser.resize(1280, 900)
    settle(browser)
    browser.click("[data-address-answer=my-devices]")
    browser.wait("the page's field", lambda: count(browser, "#address-page") == 1)

    # A refused address runs nothing and stays on the step.
    before = configured()
    set_text(browser, "#address-page", "nowhere")
    browser.click("#onboarding-finish")
    browser.wait("the refusal", lambda: "page_url" in browser.text("#onboarding-error"))
    assert count(browser, "#onboarding [data-address-form]") == 1, "the refusal left the step"
    assert configured() == before, "a refused address was saved"
    browser.click("[data-address-answer=this-computer]")
    browser.wait("no address", lambda: count(browser, "#address-page") == 0)
    address_shots(browser, "step-this-computer", "#onboarding")
    browser.click("#onboarding-finish")
    browser.wait("the removed port", lambda: "listen" not in configured(), timeout=60)
    browser.wait("the summary", lambda: count(browser, "#onboarding-summary") == 1, timeout=60)
    assert "Removed [public] listen" in browser.text("#onboarding-summary"), browser.text("#onboarding-summary")
    browser.shot("step-summary")
    browser.click("#onboarding-done")
    browser.wait("the closed sheet", lambda: count(browser, "#onboarding") == 0)
    print("Finish saves the address, and a refused one stays on the step")

    # A link that opens only here: its warning leads to the same form.
    view(browser, "chat")
    new_session(browser)
    send(browser, "something to share")
    browser.wait("the reply", lambda: answers(browser) == 1)
    idle(browser)
    menu(browser, "share")
    browser.wait("the share panel", lambda: count(browser, "#session-share-form") == 1)
    if count(browser, "[data-set-up-address]") == 0:
        browser.type("#session-share-label", "Alice")
        browser.click("#session-share-create")
    browser.wait("the warning", lambda: count(browser, "#session-share-private [data-set-up-address]") == 1)
    settle(browser)
    browser.shot("share-warning")
    browser.click("[data-set-up-address]")
    browser.wait("the address dialog", lambda: count(browser, "#address-dialog [data-address-form]") == 1)
    assert answer() == "other-people", "the dialog starts at %s" % answer()
    address_shots(browser, "dialog", "#address-dialog")
    browser.type("#address-public", "https://share.example.com")
    browser.click("#address-save")
    browser.wait("the closed dialog", lambda: count(browser, "#address-dialog") == 0)
    browser.wait("the warning gone", lambda: count(browser, "#session-share-private") == 0)
    assert count(browser, "#session-share-dialog") == 1, "saving closed the share panel"
    assert 'url = "https://share.example.com"' in configured(), configured()
    browser.shot("share-after")
    browser.click('#session-share-dialog [aria-label="Close"]')
    print("the share panel's warning sets a public address up, and goes")


def panic_hook():
    """A panic reaches the console with its message and where it happened,
    which the build's `panic = "abort"` alone loses, and the suite's error
    check sees it. Its own browser: the panic leaves the page's WebAssembly
    in no state to go on."""
    browser = Browser()
    try:
        connect(browser)
        thrown = browser.script(
            "try { window.wasmBindings.cookiePanicProbe(); return 'returned'; }"
            " catch (error) { return String(error); }"
        )
        assert "RuntimeError" in thrown, thrown
        errors = browser.errors()
        assert any(
            "panicked at" in error and "panics.rs" in error and "the panic probe fired" in error
            for error in errors
        ), errors
        print("a panic logs its message and location:", errors[0][:160])
    finally:
        browser.close()


def audit():
    problems = phone_audit()
    for problem in problems:
        print("phone:", problem)
    assert not problems or os.environ.get("PHONE_AUDIT_REPORT_ONLY"), "the phone layout falls short"
    print("every view fits the phone sizes with touch-sized targets")


# Every scenario, in the order a group runs them: (name, function, group,
# needs). The scenarios of a group run in one process against one set of
# daemons (scripts/test-web-page.sh), in this order, and those that take
# `browser` share one desktop browser; groups share nothing, so they run
# side by side. `needs` names the scenarios of its group whose state a
# scenario builds on, which run first when it is picked alone. The phone
# audit stays last in its group, after every scenario that fills the
# daemon it looks through.
def acp_reconnect(browser):
    """An ACP agent's open session follows a new connection: after the page
    reconnects, a message sent to it shows, and so does the agent's reply."""
    new_session(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    browser.wait("the runtime agents", lambda: count(browser, fixture) == 1, timeout=40)
    browser.click(fixture)
    browser.wait("the picked agent", lambda: "fixture" in browser.text("#agent-chip"))
    send(browser, "say before")
    browser.wait("the agent's reply", lambda: "before" in browser.text("#transcript"), timeout=60)
    idle(browser, "the agent's turn")
    with open(os.path.join(HOME, "daemon.pid")) as file:
        daemon = int(file.read())
    visibility = (
        "Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => arguments[0]});"
        "document.dispatchEvent(new Event('visibilitychange'))"
    )
    browser.script(WATCH_COMPOSER)
    os.kill(daemon, signal.SIGSTOP)
    try:
        browser.script(visibility, "hidden")
        browser.script(visibility, "visible")
        browser.wait("the reconnect", lambda: "stopped answering" in browser.text("#reconnecting"), timeout=20)
        # A message sent with no connection is not lost: it waits as a
        # pending bubble that says it goes out once the page reconnects.
        send(browser, "say meanwhile")
        browser.wait(
            "the message kept while reconnecting",
            lambda: composer_text(browser) == ""
            and any(state == "offline" and "say meanwhile" in text for state, text in browser.outgoing()),
        )
        browser.shot("send-offline")
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the reconnection", lambda: browser.text("#connected") != "" and count(browser, "#reconnecting") == 0, timeout=60)
    # The page stayed mounted: the composer the message was typed into
    # keeps the focus, and the status line no longer says the page is
    # not connected.
    composer_kept_focus(browser, "while the page reconnected")
    status = browser.script("return document.querySelector('#status').textContent").strip()
    assert status == "", "the status line kept what it said before the reconnect: %r" % status
    # It goes out by itself, once, with the key it was given.
    browser.wait("the kept message after the reconnect", lambda: "say meanwhile" in browser.text("#transcript"), timeout=30)
    browser.wait("its bubble replaced by its record", lambda: browser.outgoing() == [])
    # The session took input before the connection dropped, and keeps
    # taking it while the page asks the daemon again who owns it.
    composer_stayed_enabled(browser, "while the page reconnected")
    browser.wait("the agent's reply to it", lambda: "meanwhile" in browser.text("#transcript").replace("say meanwhile", ""), timeout=60)
    idle(browser, "the agent's turn on the kept message")
    assert browser.text("#transcript").count("say meanwhile") == 1, "the kept message ran twice"
    # A daemon that stops answering a connection that is still up: the
    # message shows at once, says it waits, and its record replaces it
    # once the daemon answers again.
    os.kill(daemon, signal.SIGSTOP)
    try:
        send(browser, "say stalled")
        browser.wait("the pending message", lambda: any("say stalled" in text for _, text in browser.outgoing()), timeout=5)
        browser.wait("the pending message waiting", lambda: any("Waiting" in text for _, text in browser.outgoing()), timeout=10)
        browser.shot("send-waiting")
        dark = "document.documentElement.classList.toggle('dark', arguments[0])"
        browser.script(dark, True)
        browser.shot("send-waiting-dark")
        browser.script(dark, False)
    finally:
        os.kill(daemon, signal.SIGCONT)
    browser.wait("the stalled message recorded", lambda: "say stalled" in browser.text("#transcript"), timeout=30)
    browser.wait("its bubble gone", lambda: browser.outgoing() == [])
    idle(browser, "the agent's turn on the stalled message")
    assert browser.text("#transcript").count("say stalled") == 1, "the stalled message ran twice"
    send(browser, "say afterwards")
    browser.wait("the message after the reconnect", lambda: "say afterwards" in browser.text("#transcript"), timeout=30)
    browser.wait("the agent's reply after the reconnect", lambda: "afterwards" in browser.text("#transcript").replace("say afterwards", ""), timeout=60)
    idle(browser, "the agent's turn after the reconnect")
    print("a message sent while reconnecting stays in the composer and goes once the page is back")
    print("after the reconnect, an ACP agent's open session shows a new message and the agent's reply")


def acp_restart(browser):
    """An ACP agent's open session follows a restarted daemon: after the
    page reconnects to the new process, a message sent to it shows, and so
    does the agent's reply."""
    new_session(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    browser.wait("the runtime agents", lambda: count(browser, fixture) == 1, timeout=40)
    browser.click(fixture)
    browser.wait("the picked agent", lambda: "fixture" in browser.text("#agent-chip"))
    send(browser, "say before")
    browser.wait("the agent's reply", lambda: "before" in browser.text("#transcript"), timeout=60)
    idle(browser, "the agent's turn")
    browser.click("#connection")
    browser.wait("the connection panel", lambda: shown(browser, "#connection-details"))
    browser.click("#connection-restart")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    ready_before = restart_marks()
    browser.click("#restart-idle")
    browser.wait("the connection closed", lambda: count(browser, "#reconnecting") == 1, timeout=60)
    wait_reconnected(browser, ready_before)
    send_after_reconnect(browser, "say afterwards")
    browser.wait("the agent's reply after the restart", lambda: "afterwards" in browser.text("#transcript").replace("say afterwards", ""), timeout=60)
    idle(browser, "the agent's turn after the restart")
    print("after a daemon restart, an ACP agent's open session shows a new message and the agent's reply")


def session_restart(browser):
    """An open session follows a restarted daemon: after the page reconnects
    to the new process, a message sent to it shows, and so does the
    reply."""
    new_session(browser)
    send(browser, "before the restart")
    browser.wait("the reply", lambda: answers(browser) >= 1, timeout=60)
    idle(browser, "the first turn")
    before = answers(browser)
    browser.click("#connection")
    browser.wait("the connection panel", lambda: shown(browser, "#connection-details"))
    browser.click("#connection-restart")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    ready_before = restart_marks()
    browser.click("#restart-idle")
    browser.wait("the connection closed", lambda: count(browser, "#reconnecting") == 1, timeout=60)
    browser.script("document.querySelector('#composer').focus()")
    browser.script(WATCH_COMPOSER)
    wait_reconnected(browser, ready_before)
    composer_kept_focus(browser, "while the page reconnected to the restarted daemon")
    send_after_reconnect(browser, "after the restart")
    composer_stayed_enabled(browser, "while the page reconnected to the restarted daemon")
    browser.wait("the reply after the restart", lambda: answers(browser) > before, timeout=60)
    idle(browser, "the turn after the restart")
    print("after a daemon restart, the open session shows a new message and its reply")


QUEUE = "#queue [data-queue-kind]"


def queue_kinds(browser):
    """The queue box's rows' kinds, in order."""
    return browser.script(
        "return [...document.querySelectorAll('#queue [data-queue-kind]')].map(r => r.dataset.queueKind)"
    )


def themed_shots(browser, name):
    """`name`-light and `name`-dark, by the theme button, which applies at
    once (SCREENSHOT_DIR only)."""
    if not SCREENSHOTS:
        return
    for theme in ("light", "dark"):
        for _ in range(3):
            shown = browser.script(
                "const b = document.querySelector('button[aria-label=Theme]');"
                "return b ? (b.getAttribute('data-theme') || b.innerText.trim()) : ''"
            )
            if shown.endswith(theme):
                break
            browser.script("document.querySelector('button[aria-label=Theme]').click()")
        time.sleep(0.4)
        browser.shot("%s-%s" % (name, theme))
    browser.script("document.querySelector('button[aria-label=Theme]').click()")


def review_shots(browser, name, selector=None):
    """`name`-desktop-light, -desktop-dark, -phone-light and -phone-dark,
    `selector` scrolled into view when given (SCREENSHOT_DIR only). It
    leaves the page light, at the desktop size."""
    if not SCREENSHOTS:
        return
    for scheme in ("light", "dark"):
        browser.cdp("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
        for device in ("desktop", "phone"):
            if device == "desktop":
                browser.resize(1280, 900)
            else:
                browser.phone(390, 844)
            if selector and count(browser, selector):
                browser.script("document.querySelector(arguments[0]).scrollIntoView({block: 'center'})", selector)
            settle(browser)
            browser.shot("%s-%s-%s" % (name, device, scheme))
    browser.cdp("Emulation.setEmulatedMedia", {"features": []})
    browser.resize(1280, 900)


def goal_requirements(browser):
    """The composer bar and Goal tab follow the same durable goal, and
    distinguish waiting on a producer from needing the user to resume."""
    objective = "Reach 90% mean success across five seeds without increasing latency"
    blocker = "Reconnect labserver, then resume to test the updated policy."
    evidence = "Five runs averaged 93.2%; latency remained at 12 ms. See results.csv."
    bar = "#goal-bar"
    detail = "[data-goal-detail]"
    elapsed = "%s [data-goal-elapsed]" % bar
    new_session(browser)
    send(browser, "Five-seed evaluation")
    idle(browser)
    menu(browser, "goal")
    browser.wait("the new goal field", lambda: count(browser, "#goal-input") == 1)
    browser.type("#goal-input", objective)
    browser.click("#goal-set")
    browser.wait("the live goal's progress", lambda: count(browser, bar + "[data-goal-status=active] [data-goal-met='1'][data-goal-total='3']") == 1)
    browser.wait("the evaluation reply", lambda: "The mean was 88%" in browser.text("#transcript"))
    themed_shots(browser, "goal-desktop-active-bar")
    browser.click("#goal-open")
    browser.wait("the Goal tab", lambda: count(browser, "[data-session-tab=goal][aria-selected=true]") == 1)
    assert browser.text("#goal-objective") == objective
    assert browser.script("return [...document.querySelectorAll('[data-goal-requirement]')].map(e => e.dataset.goalRequirement)") == [
        "completed", "in_progress", "pending",
    ]
    assert count(browser, detail + " [data-goal-met='1'][data-goal-total='3']") == 1
    themed_shots(browser, "goal-desktop-active-details")
    close_sheet(browser)

    approval = "#approval-dock [data-decision=approve_once]"
    waiting = bar + "[data-goal-status=waiting]"
    browser.wait("the evaluation queued or started", lambda: count(browser, approval) > 0 or count(browser, waiting) == 1)
    if count(browser, approval) > 0:
        browser.click(approval)
    browser.wait("the goal waiting on the live evaluation", lambda: count(browser, waiting) == 1)
    assert count(browser, bar + " [data-goal-action=pause]") == 1
    before = browser.text(elapsed)
    browser.wait("time to advance while waiting", lambda: browser.text(elapsed) != before, timeout=5)
    themed_shots(browser, "goal-desktop-waiting-bar")
    browser.click("#goal-open")
    browser.wait("the derived wait in details", lambda: count(browser, detail + "[data-goal-status=waiting] [data-goal-reason]") == 1)
    themed_shots(browser, "goal-desktop-waiting-details")
    close_sheet(browser)

    browser.wait("the goal blocked by a missing runtime", lambda: count(browser, bar + "[data-goal-status=blocked]") == 1)
    assert browser.text(bar + " [data-goal-subject]") == blocker
    themed_shots(browser, "goal-desktop-blocked-bar")
    browser.phone(360, 780)
    try:
        # The goal remains usable at phone widths, with the same controls
        # and progress, and opens the session panel from the live strip.
        assert count(browser, bar + " [data-goal-met='1'][data-goal-total='3']") == 1
        assert count(browser, bar + " [data-goal-action=resume]") == 1
        assert count(browser, bar + " [data-goal-action=cancel]") == 1
        themed_shots(browser, "goal-phone-blocked-bar")
        browser.click("#goal-open")
        browser.wait("the phone details", lambda: count(browser, detail + "[data-goal-status=blocked]") == 1)
        assert browser.text("#goal-objective") == objective
        assert blocker in browser.text(detail + " [data-goal-reason]")
        themed_shots(browser, "goal-phone-blocked-details")
        close_sheet(browser)
        browser.click(bar + " [data-goal-action=resume]")
        browser.wait("all requirements met while still active", lambda: count(browser, bar + "[data-goal-status=active] [data-goal-met='3'][data-goal-total='3']") == 1)
    finally:
        browser.resize(1280, 900)

    browser.wait("completion retires the bar", lambda: count(browser, bar) == 0)
    menu(browser, "goal")
    browser.wait("the retired goal is still available", lambda: count(browser, detail + "[data-goal-status=completed]") == 1)
    assert browser.text("#goal-objective") == objective
    assert evidence in browser.text(detail + " [data-goal-reason]")
    assert count(browser, detail + " [data-goal-met='3'][data-goal-total='3']") == 1
    assert count(browser, detail + " [data-goal-action]") == 0
    retired_elapsed = browser.text(detail + " [data-goal-elapsed]")
    themed_shots(browser, "goal-desktop-completed-details")
    assert browser.text(detail + " [data-goal-elapsed]") == retired_elapsed
    close_sheet(browser)


def queue_box(browser):
    """The queue box (docs/site/specs/restart-recovery.md section 5): while
    a run goes, it lists the user's steered and queued messages beside a
    subagent's report and a background call's result, three rows and a
    `+N more` that shows the rest; the user's rows take back, the others
    open whole. A stop with reports waiting holds the session, and they stay
    listed. A daemon restart holds the session its run was cut off in: its
    banner and its row's mark say so, and the restart notice is the only
    row that can be dismissed."""
    new_session(browser)
    send(browser, "queue box")
    browser.wait("the approval", lambda: count(browser, "#approval-dock [data-decision=approve_once]") > 0, timeout=40)
    browser.click("#approval-dock [data-decision=approve_once]")
    browser.wait("the composer back", lambda: count(browser, "#composer") == 1)
    # The background call's result and the background helper's report
    # wait for the run's next step, which the crawling helper holds off.
    browser.wait(
        "the report and the result",
        lambda: {"SubagentReport", "BackgroundResult"} <= set(queue_kinds(browser)),
        timeout=60,
    )
    send(browser, "steer this way")
    send(browser, "queued one", ALT + ENTER + NULL)
    browser.wait("four waiting rows", lambda: count(browser, "#queue [data-queue-more]") == 1, timeout=30)
    more = int(browser.script("return document.querySelector('#queue [data-queue-more]').dataset.queueMore"))
    assert more + len(queue_kinds(browser)) == 4, (more, queue_kinds(browser))
    themed_shots(browser, "queue-running")
    browser.click("#queue [data-queue-more]")
    browser.wait("every row", lambda: len(queue_kinds(browser)) == 4)
    kinds = queue_kinds(browser)
    assert kinds.count("User") == 2, kinds
    # The user's rows take back; the others open; none is dismissed.
    for row in browser.script(
        "return [...document.querySelectorAll('#queue [data-queue-kind]')].map(r => ["
        "r.dataset.queueKind, !!r.querySelector('[data-recall]'), !!r.querySelector('[data-queue-open]'),"
        "!!r.querySelector('[data-queue-dismiss]')])"
    ):
        kind, recall, opens, dismiss = row
        assert recall == (kind == "User") and opens == (kind != "User") and not dismiss, row
    # The queued message, not the steered one, can go now.
    assert count(browser, "#queue [data-send-now]") == 1, browser.text("#queue")
    themed_shots(browser, "queue-expanded")
    review_shots(browser, "queue-send-now", "#queue")
    print("a running session's queue box lists steered and queued messages, a report and a result")

    browser.click('#queue [data-queue-kind="SubagentReport"] [data-queue-open]')
    browser.wait("the report, whole", lambda: count(browser, "#sheet [data-queue-body]") == 1, timeout=20)
    themed_shots(browser, "queue-open-report")
    close_sheet(browser)
    print("a report opens whole")

    # A stop with reports waiting holds the session; they stay listed.
    browser.click("#stop")
    browser.wait("the hold", lambda: count(browser, "#held") == 1, timeout=60)
    browser.wait("what waits", lambda: "User" not in queue_kinds(browser) and len(queue_kinds(browser)) >= 1, timeout=30)
    assert count(browser, "#queue [data-queue-dismiss]") == 0, "a report offers to be dismissed"
    browser.wait("resume", lambda: buttons(browser)[-1][0] == "resume")
    clear_composer(browser)
    themed_shots(browser, "queue-held-stopped")
    stopped_row = "aside [data-session-row]:has([aria-current=true])"
    stopped = browser.script("return document.querySelector(arguments[0]).dataset.sessionRow", stopped_row)
    print("a stopped session holds what waits, listed")

    # A plain session beside them, then one a daemon restart cuts off.
    new_session(browser)
    send(browser, "plain one")
    browser.wait("the reply", lambda: answers(browser) >= 1, timeout=60)
    idle(browser, "the plain session's turn")
    new_session(browser)
    send(browser, "go very slow")
    browser.wait("the slow run", lambda: "word2" in browser.text("#transcript"), timeout=60)
    browser.click("#connection")
    browser.wait("the connection panel", lambda: shown(browser, "#connection-details"))
    browser.click("#connection-restart")
    browser.wait("the confirmation", lambda: shown(browser, "#restart-dialog"))
    ready_before = restart_marks()
    browser.click("#restart-now")
    browser.wait("the connection closed", lambda: count(browser, "#reconnecting") == 1, timeout=60)
    wait_reconnected(browser, ready_before)
    browser.wait("the restart's hold", lambda: count(browser, "#held") == 1, timeout=60)
    browser.wait("the notice", lambda: "RestartNotice" in queue_kinds(browser), timeout=30)
    assert count(browser, "#queue [data-queue-dismiss]") == 1, "the notice is not dismissable"
    interrupted = "aside [data-session-row]:has([aria-current=true]) [data-session-activity=restarted]"
    browser.wait("the row's interrupted mark", lambda: count(browser, interrupted) == 1, timeout=30)
    held = '[data-session-row="%s"] [data-session-activity=held]' % stopped
    assert count(browser, held) == 1, "the stopped session lost its pause"
    themed_shots(browser, "queue-restart-held")
    print("a restart holds the cut-off session: its banner, its mark, and the notice")

    browser.click('#queue [data-queue-kind="RestartNotice"] [data-queue-open]')
    browser.wait("the notice, whole", lambda: count(browser, "#sheet [data-queue-body]") == 1, timeout=20)
    themed_shots(browser, "queue-open-notice")
    close_sheet(browser)
    browser.click("#queue [data-queue-dismiss]")
    browser.wait("the notice dismissed", lambda: "RestartNotice" not in queue_kinds(browser), timeout=30)
    browser.click("#resume")
    browser.wait("the resumed session", lambda: count(browser, "#held") == 0, timeout=60)
    idle(browser, "the resumed run", timeout=120)
    print("the notice alone is dismissed, and Resume clears the hold")


def acp_agents(browser):
    """An ACP agent the daemon's `local` runtime hosts (test-web-page.sh
    declares the scripted fixture, and a disabled one, for this group):
    the agent picker lists the fixture with its runtime and leaves the
    disabled one out; the agent's turn shows its plan as a checklist and its
    tool call with the agent as its source, and the status bar its context;
    the commands it runs show their output, and an image in its reply shows
    as media; its commands are offered in the composer; the model chip
    shows its model and effort options and its sheet picks them, each with
    its ID muted beside its name (within a phone's width), with the
    other options a tap away, a boolean one as a switch; and a new
    session's draft picks the model and effort the agent last offered,
    which its first turn starts with."""
    new_session(browser)
    # Start native so the later ACP command and mode updates are tested on
    # an existing session, not only on an ACP session's first message.
    send(browser, "native turn before picking an agent")
    browser.wait("the native reply", lambda: answers(browser) == 1, timeout=60)
    idle(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    off = '#sheet [data-agent="off"]'
    browser.wait("the runtime agents", lambda: count(browser, fixture) == 1, timeout=40)
    assert "on local" in browser.text(fixture + " [data-agent-runtime]"), browser.text(fixture)
    # An agent the user turned off is not offered at all
    # (docs/site/specs/acp-onboarding.md, D6).
    assert count(browser, off) == 0, "a turned-off agent was offered"
    settle(browser)
    browser.shot("acp-agent-picker")
    browser.click(fixture)
    browser.wait("the picked agent", lambda: "fixture" in browser.text("#agent-chip"))
    # The chip names the agent; where it runs is in its tooltip, as the
    # agent runs in one place only (docs/site/specs/web-polish.md, P3).
    assert browser.text("#agent-chip").strip() == "fixture", browser.text("#agent-chip")
    assert "fixture on local" in browser.script("return document.querySelector('#agent-chip').title")
    # This session has not yet heard what the selected ACP agent offers.
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    browser.wait("the commands panel", lambda: count(browser, "#command-filter") == 1)
    assert count(browser, "#sheet [data-agent-command]") == 0, "the ACP agent has not reported commands yet"
    close_sheet(browser)
    send(browser, "work")
    browser.wait("the agent's turn", lambda: "Done." in browser.text("#transcript"), timeout=60)
    statuses = browser.script(
        "return [...document.querySelectorAll('#transcript .agent-plan [data-plan-status]')]"
        ".map(e => e.dataset.planStatus)"
    )
    assert statuses == ["completed", "in_progress"], statuses
    # The agent's call reads as cookie's own: its block's header names the
    # agent, the call does not.
    browser.wait("the agent's tool call", lambda: count(browser, "#transcript [data-tool]") > 0)
    assert "fixture on local" not in browser.script("return document.querySelector('#transcript').textContent")
    # The agent's context use, as its usage_update reported it.
    browser.wait("the agent's context", lambda: "of 200,000" in browser.script(
        "const c = document.querySelector('#context'); return c ? c.title : ''"))
    print("the agent's turn shows its plan and names it on its tool call, and its context shows")

    send(browser, "terminal")
    browser.wait("the commands' output", lambda: "ran" in browser.text("#transcript"), timeout=60)
    # Only the two calls this turn ran: expanding the earlier edit too can
    # push the end out of view, where the transcript does not render it.
    browser.script(
        "[...document.querySelectorAll('#transcript [data-tool][data-expanded=false] [data-action=toggle-tool]')]"
        ".slice(-2).forEach(toggle => toggle.click());"
        "const latest = document.querySelector('[data-jump-latest]'); if (latest) latest.click();"
    )
    browser.wait(
        "the output in the calls' terminals",
        lambda: "FAILED 1 test" in browser.text("#transcript") and "notes.txt" in browser.text("#transcript"),
    )
    print("the agent's commands show their output")

    send(browser, "picture")
    browser.wait("the agent's picture", lambda: "A picture." in browser.text("#transcript"), timeout=60)
    browser.wait(
        "the picture as media of the reply",
        lambda: count(browser, '#transcript [data-artifact-sha][data-asset-type="image/png"]') >= 1,
    )
    print("an image in the agent's reply shows as media")

    # The agent's commands are in the session commands, badged as the
    # agent's; its compact stands in for cookie's. The composer offers none.
    browser.type("#composer", "/re")
    settle(browser)
    assert count(browser, "[data-agent-command]") == 0
    clear_composer(browser)
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    review = '#sheet #agent-commands [data-agent-command="review"]'
    browser.wait("the agent's commands", lambda: count(browser, review) == 1)
    assert count(browser, '#sheet #agent-commands [data-agent-command="compact"]') == 1
    assert count(browser, "#sheet [data-command=compact]") == 0, "cookie's compact gives way"
    assert count(browser, "#sheet [data-command=goal]") == 1, "the agent offers no goal"
    assert browser.text(review + " .agent-badge").lower() == "agent"
    browser.type("#command-filter", "rev")
    browser.wait("the filtered commands", lambda: count(browser, "#sheet [data-agent-command]") == 1)
    assert count(browser, "#sheet [data-command]") == 0, "no cookie command says rev"
    settle(browser)
    browser.shot("acp-agent-commands")
    browser.click(review)
    browser.wait("the command's input", lambda: count(browser, "#agent-command-input") == 1)
    assert browser.text("#agent-command-name") == "/review"
    browser.type("#agent-command-input", "the parser")
    browser.click("#agent-command-send")
    browser.wait("the command sent", lambda: "/review the parser" in browser.text("#transcript"), timeout=60)
    print("the session commands list the agent's commands, which ask for their input")

    # The model chip shows the agent's model and effort options as the
    # model and variant, and its sheet picks them.
    browser.wait("the agent's model", lambda: "Small · Low" in browser.text("#model-chip"), timeout=40)
    browser.click("#model-chip")
    large = '#sheet [data-acp-model="large"]'
    browser.wait("the agent's models", lambda: count(browser, large) == 1)
    assert count(browser, "#sheet [data-refresh-models]") == 0
    # The effort is the effort pill (docs/site/specs/web-polish.md, section 6).
    assert count(browser, '#sheet [data-effort-pill] [data-effort-level="high"]') == 1
    # In each name's tooltip, the ID an agent document's `models` writes.
    assert browser.script("return document.querySelector(arguments[0]).title", large) == "large"
    settle(browser)
    browser.shot("acp-agent-models")
    browser.click(large)
    browser.wait("the changed model", lambda: "Large · Low" in browser.text("#model-chip"), timeout=40)
    browser.click("#model-chip")
    browser.wait("the agent's models", lambda: count(browser, "#agent-options-more") == 1)
    browser.click("#agent-options-more")
    plan_mode = '#sheet [data-agent-option="mode"] [data-option-value="plan"]'
    browser.wait("the agent's other options", lambda: count(browser, plan_mode) == 1)
    settle(browser)
    browser.shot("acp-agent-options")
    browser.click(plan_mode)
    browser.wait(
        "the changed mode",
        lambda: browser.script(
            "return document.querySelector(arguments[0]).getAttribute('aria-pressed')", plan_mode
        ) == "true",
        timeout=40,
    )
    fast = '#sheet [data-agent-option="fast"] [role="switch"]'
    browser.wait("the boolean option", lambda: count(browser, fast) == 1)
    assert browser.script("return document.querySelector(arguments[0]).getAttribute('aria-checked')", fast) == "false"
    browser.click(fast)
    browser.wait(
        "the toggled option",
        lambda: browser.script("return document.querySelector(arguments[0])?.getAttribute('aria-checked')", fast) == "true",
        timeout=40,
    )
    close_sheet(browser)
    print("the model chip shows and picks the agent's model and effort, and opens its other options, a boolean one a switch")

    # The agent's mode is the session's permission mode: the mode chip shows
    # it, and its sheet lists the agent's modes and picks one.
    browser.wait("the agent's mode", lambda: "Plan" in browser.text("#permission-mode"), timeout=40)
    browser.click("#permission-mode")
    default_mode = '#sheet [data-agent-mode="default"]'
    browser.wait("the agent's modes", lambda: count(browser, default_mode) == 1)
    assert count(browser, "#sheet [data-mode]") == 0, "cookie's own modes are offered"
    settle(browser)
    browser.shot("acp-agent-modes")
    browser.click(default_mode)
    browser.wait("the agent's default mode", lambda: "Default" in browser.text("#permission-mode"), timeout=40)
    print("the mode chip shows and picks the agent's own mode")

    # What cookie's rules leave open goes to the user with the agent's own
    # options, and the one chosen is what the agent gets.
    send(browser, "permission execute make deploy")
    browser.wait("the approval", lambda: browser.text("#approvals-badge") != "", timeout=40)
    browser.click("#approvals-badge")
    allow = '#sheet [data-agent-answer="yes"]'
    browser.wait("the agent's options", lambda: count(browser, allow) == 1)
    assert count(browser, '#sheet [data-agent-answer="no-always"]') == 1
    assert count(browser, "#sheet [data-decision=approve_tree]") == 0, "an ACP approval offers a tree grant"
    settle(browser)
    browser.shot("acp-approval")
    browser.click(allow)
    browser.wait("the agent's answer", lambda: "permission: yes" in browser.text("#transcript"), timeout=60)
    close_sheet(browser)
    print("an ACP agent's approval offers its own options, and the agent gets the one chosen")

    # Changing the composer to a native agent changes its modes and commands
    # before another turn, even though the session still has the ACP agent's.
    idle(browser)
    mode_label = "return document.querySelector('#permission-mode').getAttribute('aria-label')"
    acp_mode_label = browser.script(mode_label)
    browser.click("#agent-chip")
    primary = '#sheet [data-agent="primary"]'
    browser.wait("the native agent", lambda: count(browser, primary) == 1)
    browser.click(primary)
    browser.wait("the native agent chip", lambda: "primary" in browser.text("#agent-chip"))
    browser.wait("the native permission chip", lambda: browser.script(mode_label) != acp_mode_label)
    browser.click("#permission-mode")
    selected_mode = '#sheet [data-mode][aria-pressed="true"]'
    browser.wait("the selected native mode", lambda: count(browser, selected_mode) == 1)
    assert count(browser, "#sheet [data-agent-mode]") == 0, "the ACP modes are still offered"
    native_mode = browser.script("return document.querySelector(arguments[0]).dataset.mode", selected_mode)
    assert browser.script("return document.querySelector('#permission-mode').dataset.mode") == native_mode, \
        "the chip disagrees with the selected native mode"
    close_sheet(browser)
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    browser.wait("the native Compact command", lambda: count(browser, "#sheet [data-command=compact]") == 1)
    assert count(browser, "#sheet [data-agent-command]") == 0, "the ACP commands are still offered"
    close_sheet(browser)
    browser.click("#agent-chip")
    browser.wait("the ACP agent again", lambda: count(browser, fixture) == 1)
    browser.click(fixture)
    browser.wait("the restored ACP mode chip", lambda: browser.script(mode_label) == acp_mode_label)
    browser.click("#permission-mode")
    browser.wait("the restored ACP mode", lambda: count(browser, default_mode + '[aria-pressed="true"]') == 1)
    assert count(browser, "#sheet [data-mode]") == 0, "the native modes are still offered"
    close_sheet(browser)
    browser.script("document.querySelector('main button[aria-label=Commands]').click()")
    browser.wait("the restored ACP commands", lambda: count(browser, review) == 1)
    assert count(browser, '#sheet [data-agent-command="compact"]') == 1
    assert count(browser, "#sheet [data-command=compact]") == 0, "the ACP command no longer replaces Compact"
    close_sheet(browser)
    print("the permission picker and commands follow the selected agent before another turn")

    # A new session's draft offers the options the agent last started a
    # session with, and its choices start the new session.
    new_session(browser)
    browser.click("#agent-chip")
    browser.wait("the runtime agents", lambda: count(browser, fixture) == 1, timeout=40)
    browser.click(fixture)
    browser.wait("the draft's agent model", lambda: "Small · Low" in browser.text("#model-chip"), timeout=40)
    browser.click("#model-chip")
    browser.wait("the draft's models", lambda: count(browser, large) == 1)
    browser.click(large)
    browser.wait("the draft's model", lambda: "Large · Low" in browser.text("#model-chip"))
    browser.click("#model-chip")
    high = '#sheet [data-effort-pill] [data-effort-level="high"]'
    browser.wait("the draft's efforts", lambda: count(browser, high) == 1)
    browser.click(high)
    browser.wait("the draft's effort", lambda: "Large · High" in browser.text("#model-chip"))
    # A level stays chosen without closing the menu; Escape closes it.
    assert count(browser, "#sheet") == 1, "choosing a level closed the menu"
    browser.type("#model-chip", ESCAPE)
    browser.wait("the closed menu", lambda: count(browser, "#sheet") == 0)
    send(browser, "say drafted")
    browser.wait("the drafted session's turn", lambda: "drafted" in browser.text("#transcript"), timeout=60)
    browser.wait(
        "the agent's own options",
        lambda: "Large · High" in browser.text("#model-chip"),
        timeout=40,
    )
    print("a draft picks the agent's model and effort before its session exists")

    # On a phone, the sheet's IDs fit: nothing scrolls sideways.
    browser.phone(390, 844)
    # The bottom bar gives way to the keyboard while the composer has focus.
    browser.script("document.activeElement.blur()")
    browser.wait("the phone's bottom bar", lambda: shown(browser, "#model-chip"))
    browser.click("#model-chip")
    browser.wait("the agent's models", lambda: count(browser, large) == 1)
    fits = browser.script(
        "const sheet = document.querySelector('#sheet'); const box = sheet.getBoundingClientRect();"
        "return [sheet.scrollWidth <= sheet.clientWidth + 1, document.documentElement.scrollWidth <= innerWidth + 1,"
        " [...sheet.querySelectorAll('[data-doc-id]')].every((e) => e.getBoundingClientRect().right <= box.right + 1)]"
    )
    assert fits == [True, True, True], fits
    browser.shot("phone-acp-agent-models")
    close_sheet(browser)
    # Back to the desktop the next scenario of the group expects.
    browser.cdp("Emulation.clearDeviceMetricsOverride", {})
    print("the model sheet shows each value's ID muted, within a phone's width")


def acp_subagent_reports(browser):
    """An ACP agent's subagent reports to it, during a turn and after it
    (the scripted agent's `subagent-report-now` and `subagent-report`):
    each shows as a report row from the subagent, with a button that opens
    the subagent's session."""
    new_session(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    browser.wait("the runtime agent", lambda: count(browser, fixture) == 1, timeout=40)
    browser.click(fixture)
    browser.wait("the picked agent", lambda: "fixture" in browser.text("#agent-chip"))
    rows = '#transcript [data-message-block="received"]'
    opens = rows + ' [data-action="open-session"]'
    send(browser, "subagent-report-now reviewer all tests pass")
    browser.wait("the report in the turn", lambda: count(browser, opens) == 1, timeout=60)
    assert "from subagent reviewer" in browser.text(rows), browser.text(rows)
    idle(browser)
    send(browser, "subagent-report checker 0.3 the lint is clean")
    browser.wait("the report to the idle session", lambda: count(browser, opens) == 2, timeout=60)
    assert "from subagent checker" in browser.text("#transcript"), browser.text("#transcript")
    sessions = browser.script(
        f"return [...document.querySelectorAll('{opens}')].map(e => e.dataset.session)"
    )
    assert len(set(sessions)) == 2 and all(sessions), sessions
    settle(browser)
    browser.shot("acp-subagent-reports")
    print("an ACP subagent's report shows as a row linked to the subagent, in a turn and after it")


def acp_questions(browser):
    """An ACP agent's questions (elicitation) as a card above the composer:
    the scripted agent asks a form, whose required choice is checked before
    anything is sent, and the answer reaches the agent; then a URL, whose
    host is picked out and whose link opens only on a click, declined."""
    new_session(browser)
    browser.click("#agent-chip")
    fixture = '#sheet [data-agent="fixture"]'
    browser.wait("the runtime agent", lambda: count(browser, fixture) == 1, timeout=40)
    browser.click(fixture)
    browser.wait("the picked agent", lambda: "fixture" in browser.text("#agent-chip"))
    send(browser, "elicit form")
    browser.wait("the question", lambda: count(browser, "#question") == 1, timeout=60)
    assert browser.text("#question [data-question-heading]") == "fixture asks", browser.text("#question")
    assert browser.text("#question [data-question-message]") == "How should I go?"
    browser.wait("the run waiting on the user", lambda: "waiting for your answer" in browser.text("#working"))
    fields = browser.script(
        "return [...document.querySelectorAll('#question [data-field]')].map(e => e.dataset.field)"
    )
    # The choice's free-text companion is its last option, "Other".
    assert fields == ["count", "ok", "question_0", "tags"], fields
    other = '#question [data-field="question_0"] [data-choice-other]'
    other_text = '#question [data-field="question_0"] [data-other-text]'
    assert count(browser, other_text) == 0
    browser.click(other)
    browser.wait("the box for another answer", lambda: count(browser, other_text) == 1)
    browser.type(other_text, "my own way")
    browser.click('#question [data-field="question_0"] [data-choice="safe"]')
    browser.wait("the box gone", lambda: count(browser, other_text) == 0)
    browser.click(other)
    browser.wait("the box again", lambda: count(browser, other_text) == 1)
    browser.shot("acp-question-other")
    browser.click('#question [data-answer="accept"]')
    browser.wait(
        "the missing choice",
        lambda: browser.text('#question [data-field="question_0"] [data-field-problem]') == "Plan is required",
    )
    browser.click('#question [data-field="question_0"] [data-choice="fast"]')
    browser.click('#question [data-field="tags"] [data-choice="y"]')
    settle(browser)
    browser.shot("acp-question-form")
    browser.click('#question [data-answer="accept"]')
    browser.wait(
        "the agent's answer",
        lambda: "elicitation: accept" in browser.text("#transcript")
        and '"question_0":"fast"' in browser.text("#transcript")
        and '"tags":["y"]' in browser.text("#transcript"),
        timeout=60,
    )
    # Another choice let go of "Other", and its text.
    assert "question_0_custom" not in browser.text("#transcript"), browser.text("#transcript")
    browser.wait("the answered card gone", lambda: count(browser, "#question") == 0)
    print("a form question is checked, answered, and reaches the agent")

    send(browser, "elicit url")
    browser.wait("the URL question", lambda: count(browser, "#question [data-question-url]") == 1, timeout=60)
    assert browser.text("#question [data-question-host]") == "example.com"
    link = browser.script(
        "const a = document.querySelector('#question [data-question-open]');"
        "return [a.getAttribute('href'), a.getAttribute('target'), a.getAttribute('rel')]"
    )
    assert link == ["https://example.com/connect?id=url-2", "_blank", "noopener noreferrer"], link
    settle(browser)
    browser.shot("acp-question-url")
    browser.click('#question [data-answer="decline"]')
    browser.wait("the declined answer", lambda: "elicitation: decline null" in browser.text("#transcript"), timeout=60)
    browser.wait("the declined card gone", lambda: count(browser, "#question") == 0)
    print("a URL question shows its host and its link, and is declined")


def runtime_mcp(browser):
    """The runtime panels list each runtime's MCP servers: the daemon's
    `local` runtime hosts the stdio fixture server, which connects, one
    that cannot start, which fails with its reason, and the fixture once for
    the runtime, shared by its workspaces (test-web-page.sh adds them to
    this group's daemon)."""
    new_session(browser)
    send(browser, "hello there")
    browser.wait("the session", lambda: browser.text("#session-title") != "New session" and answers(browser) >= 1, timeout=60)
    menu(browser, "runtime")
    local = '#sheet .runtime-row[data-attachment^="local"]'
    browser.wait("the local runtime", lambda: count(browser, local) == 1, timeout=40)
    browser.wait(
        "the connected fixture server",
        lambda: count(browser, local + ' [data-mcp-server="fixture"][data-mcp-state="connected"]') == 1,
        timeout=40,
    )
    browser.wait(
        "the failed server",
        lambda: count(browser, local + ' [data-mcp-server="broken"][data-mcp-state="failed"]') == 1,
        timeout=40,
    )
    fixture = browser.text(local + ' [data-mcp-server="fixture"]')
    assert "2 tools" in fixture, fixture
    # The runtime-scoped server is the runtime's: listed under its workspace
    # row too, marked runtime-wide.
    shared = local + ' [data-mcp-server="shared"][data-mcp-scope="runtime"]'
    browser.wait(
        "the runtime-wide server",
        lambda: count(browser, shared + '[data-mcp-state="connected"]') == 1,
        timeout=40,
    )
    shared_text = browser.text(shared)
    assert "runtime-wide" in shared_text and "2 tools" in shared_text, shared_text
    assert count(browser, local + ' [data-mcp-server="fixture"][data-mcp-scope="workspace"]') == 1
    reason = browser.text(local + ' [data-mcp-server="broken"] [data-mcp-message]')
    assert "broken" in reason and not reason.startswith("tool failed"), reason
    # `global` hosts the daemon's top-level servers, which wait for a
    # sign-in and say so; the local runtime's are not among them.
    global_row = '#sheet .runtime-row[data-attachment="global"]'
    browser.wait(
        "the global servers waiting for a sign-in",
        lambda: count(browser, global_row + ' [data-mcp-state="needs_auth"]') == 3,
        timeout=40,
    )
    assert count(browser, global_row + ' [data-mcp-server="fixture"]') == 0
    settle(browser)
    browser.shot("runtime-mcp-desktop")
    browser.phone(390, 844)
    settle(browser)
    browser.shot("runtime-mcp-phone")
    browser.resize(1280, 900)
    print("the runtime sheet lists the local runtime's MCP servers with state, tools, and reason")

    # The Machines view counts them by state on the runtime's row.
    browser.click("#runtime-open-machines")
    machine_mcp = '#page [data-runtime="local"] [data-runtime-mcp-count]'
    browser.wait("the local runtime's MCP servers", lambda: count(browser, machine_mcp) == 1, timeout=40)
    counted = browser.text(machine_mcp)
    assert "2 connected" in counted and "1 failed" in counted, counted
    # And lists them: the runtime-wide one once, the workspace's at its path.
    machine_runtime = '#page [data-runtime="local"]'
    assert count(browser, machine_runtime + ' [data-mcp-server="shared"][data-mcp-scope="runtime"]') == 1
    fixture_row = browser.text(machine_runtime + ' [data-mcp-server="fixture"]')
    assert "at " in fixture_row, fixture_row
    # Each server's tools, by the server's own names, under a disclosure.
    tools = machine_runtime + ' [data-mcp-server="shared"] [data-mcp-tools]'
    assert count(browser, tools) == 1
    assert count(browser, tools + ' [data-mcp-tool="echo/text"]') == 1
    assert count(browser, tools + ' [data-mcp-tool-filtered]') == 0
    browser.click(tools + " summary")
    settle(browser)
    browser.shot("runtime-mcp-machines-desktop")
    browser.phone(390, 844)
    settle(browser)
    browser.shot("runtime-mcp-machines-phone")
    browser.resize(1280, 900)
    print("the Machines view counts the local runtime's MCP servers")

    # Leaving a tool out edits the server's table, which the runtime takes
    # at once; taking it back undoes it.
    echo = tools + ' [data-mcp-tool="echo/text"]'
    # The cards render again as the servers change, closing the disclosure.
    open_tools = "document.querySelector('" + tools + "').open = true;"
    browser.script(open_tools)
    browser.click(echo + " [data-mcp-tool-toggle]")
    browser.wait(
        "echo/text left out",
        lambda: count(browser, echo + "[data-mcp-tool-filtered]") == 1,
        timeout=40,
    )
    browser.script(open_tools)
    browser.click(echo + " [data-mcp-tool-toggle]")
    browser.wait(
        "echo/text taken back",
        lambda: count(browser, echo + "[data-mcp-tool-filtered]") == 0,
        timeout=40,
    )
    print("a tool is left out and taken back from the Machines view")

    # An ACP agent is declared on the runtime, listed, and removed.
    # Its form opens over the page, in view however far the page scrolled,
    # and its close button (Escape, the backdrop) closes it as Cancel does.
    pick(browser, "runtime:local", "add-acp")
    browser.wait("the ACP agent form", lambda: count(browser, "[data-acp-form]") == 1)
    in_view = (
        "const r = document.querySelector('#machines-acp-form').getBoundingClientRect();"
        "return r.top >= 0 && r.bottom <= window.innerHeight && r.height > 0;"
    )
    assert browser.script(in_view), "the form opened out of view"
    settle(browser)
    browser.shot("runtime-acp-form-desktop")
    browser.click("#machines-acp-form [data-edit-dialog-close]")
    browser.wait("the form closed", lambda: count(browser, "[data-acp-form]") == 0)
    # A phone's is a page of its own, whose arrow goes back.
    browser.phone(390, 844)
    browser.script("document.querySelector('[data-row-menu=\"runtime:local\"]').click()")
    browser.wait("the phone's menu", lambda: count(browser, "[data-row-menu-list] [data-menu-item=add-acp]") == 1)
    browser.script("document.querySelector('[data-row-menu-list] [data-menu-item=add-acp]').click()")
    browser.wait("the phone's ACP agent form", lambda: count(browser, "[data-acp-form]") == 1)
    whole = browser.script(
        "const r = document.querySelector('#machines-acp-form').getBoundingClientRect();"
        "return [r.left, r.top, Math.round(r.width) - innerWidth, Math.round(r.height) - innerHeight];"
    )
    assert whole == [0, 0, 0, 0], whole
    settle(browser)
    browser.shot("runtime-acp-form-phone")
    browser.click("#machines-acp-form [data-edit-dialog-close]")
    browser.wait("the phone's form closed", lambda: count(browser, "[data-acp-form]") == 0)
    browser.resize(1280, 900)
    pick(browser, "runtime:local", "add-acp")
    browser.wait("the ACP agent form", lambda: count(browser, "[data-acp-form]") == 1)
    browser.type("#acp-agent", "helper")
    browser.script("document.querySelector('#acp-command').value = '';")
    browser.type("#acp-command", '["true"]')
    browser.click("#acp-save")
    helper = machine_runtime + ' [data-acp-agent="helper"]'
    browser.wait("the declared agent", lambda: count(browser, helper) == 1, timeout=40)
    assert "true" in browser.text(helper + " [data-acp-command]")
    assert count(browser, helper + " [data-acp-create-document]") == 1
    settle(browser)
    browser.shot("runtime-acp-machines-desktop")
    browser.click(helper + " [data-acp-remove]")
    browser.wait("the agent removed", lambda: count(browser, helper) == 0, timeout=40)
    print("an ACP agent is declared on and removed from a runtime in the Machines view")

    # One declared for every runtime, in the Agents view: listed under the
    # agents, offered by the runtime, turned off there by the runtime's own,
    # which removing undoes. The Machines view only points there.
    assert count(browser, "#page [data-shared-acp]") == 0, "the Machines view still declares shared agents"
    assert count(browser, "#page [data-shared-acp-moved]") == 1
    view(browser, "agents")
    browser.click("#agents-sidebar [data-shared-add-acp]")
    browser.wait("the shared agent form", lambda: count(browser, "#agents-acp-form [data-acp-form]") == 1)
    assert "every runtime" in browser.text("#agents-acp-form"), browser.text("#agents-acp-form")
    browser.type("#acp-agent", "everywhere")
    browser.script("document.querySelector('#acp-command').value = '';")
    browser.type("#acp-command", '["true"]')
    browser.click("#acp-save")
    top = '#agents-sidebar [data-shared-acp] [data-acp-agent="everywhere"]'
    here = machine_runtime + ' [data-acp-agent="everywhere"]'
    browser.wait("the shared agent listed", lambda: count(browser, top) == 1, timeout=40)
    browser.shot("agents-acp-shared")
    view(browser, "machines")
    browser.wait("offered by the runtime", lambda: count(browser, here + "[data-acp-shared]") == 1, timeout=40)
    # `global` hosts none: its card does not list it again.
    assert count(browser, '#page [data-runtime="global"] [data-acp-agent="everywhere"]') == 0
    settle(browser)
    browser.shot("runtime-acp-shared")
    browser.click(here + " [data-acp-turn-off]")
    browser.wait(
        "turned off here",
        lambda: count(browser, here + "[data-acp-shared]") == 0
        and count(browser, here + " [data-acp-replaces]") == 1
        and count(browser, here + "[data-acp-enabled]") == 0,
        timeout=40,
    )
    browser.click(here + " [data-acp-remove]")
    browser.wait("offered again", lambda: count(browser, here + "[data-acp-shared]") == 1, timeout=40)
    view(browser, "agents")
    browser.wait("the shared one still on", lambda: count(browser, top + "[data-acp-enabled]") == 1, timeout=40)
    browser.click(top + " [data-acp-remove]")
    browser.wait("the shared agent removed", lambda: count(browser, top) == 0, timeout=40)
    view(browser, "machines")
    browser.wait("gone from the runtime", lambda: count(browser, here) == 0, timeout=40)
    print("an ACP agent declared for every runtime is offered by each, and one runtime can turn it off")
    close_sheet(browser)


def choose_transcript(browser, mode):
    """Chooses transcript mode `mode` in Settings › Display, then goes back
    to the chat."""
    view(browser, "settings")
    browser.click("[data-section=display]")
    browser.wait("the transcript modes", lambda: count(browser, "[data-transcript-mode]") == 2)
    browser.click("[data-transcript-mode=%s]" % mode)
    browser.wait(
        "the stored mode",
        lambda: browser.script("return localStorage.getItem('cookie.transcript')") == mode,
    )
    view(browser, "chat")


def stored_elsewhere(browser, mode):
    """Another tab of the page choosing transcript mode `mode`."""
    browser.script(
        "localStorage.setItem('cookie.transcript', arguments[0]);"
        "dispatchEvent(new StorageEvent('storage', {key: 'cookie.transcript', newValue: arguments[0]}))",
        mode,
    )


def reduced_transcript(browser):
    """The reduced transcript: Settings › Display chooses it (beside the
    diagnostics, which left This browser), a reply's work folds into one
    row that says what it does while it runs and spins in place of the
    working row, the row opens the work, and another tab's choice applies
    here."""
    view(browser, "settings")
    browser.click("[data-section=display]")
    browser.wait("the display section", lambda: "Diagnostics in the transcript" in browser.text())
    browser.click("[data-section=browser]")
    browser.wait("this browser's section", lambda: "This daemon" in browser.text())
    assert "Diagnostics in the transcript" not in browser.text(), "This browser still shows the diagnostics"
    choose_transcript(browser, "reduced")
    print("Settings › Display holds the transcript mode and the diagnostics")

    new_session(browser)
    send(browser, "be chatty and narrate")
    # The call waiting for approval shows outside the fold.
    browser.wait("the approval", lambda: count(browser, "#transcript [data-action=approvals]") == 1)
    browser.click("#transcript [data-action=approvals]")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    work = "#transcript [data-work]"
    browser.wait(
        "the live work row",
        lambda: count(browser, "#transcript [data-work=live] [data-work-now]") == 1
        and count(browser, "#transcript [data-tool]") == 0,
        timeout=20,
    )
    label = browser.text(work + " [data-work-label]")
    assert label.startswith("Working…"), label
    # Its call shows on a line of its own, which keeps its node while the
    # time ticks, so it settles in once rather than every second.
    tool = work + " [data-work-tool]"
    assert "printf" in browser.text(tool), browser.text(tool)
    # What it said before the call shows above the row, outside its work.
    assert count(browser, work + " [data-work-text]") == 0, browser.text(work)
    assert "Printing the first step, then waiting." in browser.text("#transcript")
    assert "Printing the first step" not in browser.text(work)
    assert browser.script("return document.querySelector(arguments[0]).dataset.key", tool)
    browser.script("document.querySelector(arguments[0]).__seen = true", tool)
    before = browser.text(work + " [data-work-label]")
    browser.wait("the time ticking", lambda: browser.text(work + " [data-work-label]") != before, timeout=10)
    assert browser.script("return document.querySelector(arguments[0]).__seen === true", tool), "the call's line was drawn anew"
    # The live row stands in for the trailing working row.
    assert count(browser, "#working") == 0, "the working row repeats the live work row"
    print("a running reply's work row:", label, "/", browser.text(work + " [data-work-now]"))
    browser.shot("reduced-live")

    idle(browser, "the chatty run's end", text="The tool ran.")
    browser.wait("the worked row", lambda: count(browser, "#transcript [data-work=done]") == 1)
    label = browser.text(work + " [data-work-label]")
    assert label.startswith("Worked for"), label
    assert count(browser, work + " [data-work-now]") == 0, "a finished row says what it does"
    assert count(browser, "#transcript [data-tool]") == 0, "a folded reply shows its call"
    browser.click(work + " button")
    browser.wait("the open work", lambda: count(browser, "#transcript [data-tool]") == 1)
    assert browser.script("return document.querySelector(arguments[0]).getAttribute('aria-expanded')", work + " button") == "true"
    browser.shot("reduced-open")
    print("a finished reply's row:", label, "and it opens the work")

    # Another tab's choice applies here, and a return to the reduced mode
    # folds the work again.
    stored_elsewhere(browser, "full")
    browser.wait("the full transcript", lambda: count(browser, work) == 0 and count(browser, "#transcript [data-tool]") == 1)
    stored_elsewhere(browser, "reduced")
    browser.wait("the folded work", lambda: count(browser, work) == 1 and count(browser, "#transcript [data-tool]") == 0)
    print("another tab's transcript mode applies here")
    # Every button of the transcript, a folded one's toggle included, has
    # a name for a screen reader.
    unnamed = browser.script(
        "return [...document.querySelectorAll('#transcript button')]"
        ".filter((b) => !(b.getAttribute('aria-label') || b.textContent.trim() || b.title))"
        ".map((b) => b.outerHTML.slice(0, 200))"
    )
    assert not unnamed, unnamed
    # Folding open work keeps its row where it was on the screen, with a
    # long reply below it.
    send(browser, "stream only lines 300 label omega")
    idle(browser, "the long reply")
    # The chatty reply's row, not the pinned copy of it.
    toggle = (
        "const rows = [...document.querySelectorAll('#transcript [data-work=done]')]"
        ".filter((row) => !row.closest('[data-work-pinned]'));"
        "const button = rows[rows.length - 1].querySelector(':scope > button');"
    )
    top = lambda: browser.script(toggle + "return button.getBoundingClientRect().top")
    opened = lambda: browser.script(toggle + "return button.getAttribute('aria-expanded')")
    # Safari anchors no scrolling, so the page keeps the row in place itself.
    browser.script("document.querySelector('#transcript').style.overflowAnchor = 'none'")
    browser.script(toggle + "button.scrollIntoView({block: 'center'}); button.click()")
    browser.wait("the open work", lambda: opened() == "true" and count(browser, "#transcript [data-tool]") == 1)
    settle(browser)
    # The row a third of the way down, its work and the reply below it;
    # again until the rows drawn on the way (`content-visibility`) have
    # their sizes.
    place = (
        toggle + "const scroller = document.querySelector('#transcript');"
        "const at = scroller.getBoundingClientRect().top + scroller.clientHeight / 3;"
        "const off = Math.round(button.getBoundingClientRect().top - at);"
        "scroller.scrollTop += off; return Math.abs(off);"
    )
    for _ in range(10):
        if browser.script(place) <= 1:
            break
        settle(browser)
    settle(browser)
    before = top()
    assert 0 < before < browser.script("return innerHeight"), "the row is off the screen at %s" % before
    browser.script(toggle + "button.click()")
    browser.wait("the folded work", lambda: opened() == "false")
    settle(browser)
    browser.script("document.querySelector('#transcript').style.overflowAnchor = ''")
    assert abs(top() - before) <= 2, "the folded row moved from %s to %s" % (before, top())
    print("folding the work keeps its row in place")
    choose_transcript(browser, "full")


# The open tool row's header: its height, its title span's, the gap between
# the tops of its status mark and its title, whether the title
# holds the command's last word, and, open, whether the lines after the
# first run on under the status mark: a box as wide as a line can be does
# not fit beside the mark, so it goes below it, as wide as those lines.
HEADER_FIT = """
const row = [...document.querySelectorAll('#transcript [data-tool]')].pop();
const header = row.querySelector('[data-header]');
const status = row.querySelector('[data-tool-status]');
let under = null;
if (row.dataset.expanded === 'true') {
    const probe = document.createElement('span');
    probe.style.cssText = 'display: inline-block; width: 100%; height: 0';
    header.after(probe);
    under = probe.getBoundingClientRect().right > status.getBoundingClientRect().left;
    probe.remove();
}
return {height: header.getBoundingClientRect().height,
    top: Math.abs(status.getBoundingClientRect().top - header.getBoundingClientRect().top),
    under, whole: header.innerText.includes('word40'), text: header.innerText};
"""


def open_tool_header(browser):
    """An open call's header wraps to show its whole command, its status on
    the first line and the lines after it the row's full width; folded, it
    is one line again."""
    new_session(browser)
    send(browser, "run a wordy command")
    browser.wait("the approval", lambda: count(browser, "#transcript [data-action=approvals]") == 1)
    browser.click("#transcript [data-action=approvals]")
    browser.wait("the approval sheet", lambda: count(browser, "#sheet [data-decision=approve_once]") > 0)
    browser.click("#sheet [data-decision=approve_once]")
    close_sheet(browser)
    idle(browser, "the tool's answer", text="The tool ran.")
    folded = browser.script(HEADER_FIT)
    toggle = "[...document.querySelectorAll('#transcript [data-tool]')].pop().querySelector('[data-action=toggle-tool]').click()"
    browser.script(toggle)
    browser.wait("the open row", lambda: browser.script(HEADER_FIT)["height"] > 2 * folded["height"])
    opened = browser.script(HEADER_FIT)
    assert opened["whole"], "the open header does not show the command's last word: %s" % opened["text"]
    assert opened["top"] < 12, "the status left the first line: %s" % opened
    assert opened["under"], "the lines after the first stop short of the status: %s" % opened
    browser.script("[...document.querySelectorAll('#transcript [data-tool]')].pop().scrollIntoView({block: 'start'})")
    browser.shot("open-tool-header")
    browser.script(toggle)
    browser.wait("the folded row", lambda: browser.script(HEADER_FIT)["height"] == folded["height"])
    print("an open header wraps over %d px from %d px, its status on the first line" % (opened["height"], folded["height"]))


def share_link_of(browser, label):
    """The selector of the card of the link labelled `label` in the share panel."""
    link = browser.script(
        """return [...document.querySelectorAll('[data-session-link]')]
            .find((card) => card.querySelector('[data-link-label]').innerText === arguments[0])
            .dataset.sessionLink""",
        label,
    )
    return '[data-session-link="%s"]' % link


def guest_assets(browser):
    """A guest opens the session's assets as the owner does: an HTML page's
    card and the side panel frame `viewer.html` from the guest page, whose
    origin is opaque, and the page runs in them."""
    choose_transcript(browser, "reduced")
    new_session(browser)
    send(browser, "show a figure")
    idle(browser, "the figure's call")
    menu(browser, "share")
    browser.wait("the share panel", lambda: count(browser, "#session-share-form") == 1)
    browser.type("#session-share-label", "Alice")
    browser.click("#session-share-create")
    browser.wait("the link", lambda: count(browser, "[data-session-link]") == 1)
    url = browser.script(
        "return document.querySelector(arguments[0]).value",
        share_link_of(browser, "Alice") + " [data-link-url]",
    )
    guest = Browser()
    try:
        guest.go(url)
        guest.wait("the guest page", lambda: count(guest, "#guest-bar") == 1, timeout=40)
        card = "#transcript [data-attach-row] [data-asset-view='page']"
        guest.wait("the page's card", lambda: count(guest, card + "[data-shown='yes']") == 1, timeout=60)
        assert page_runs(guest, card + " iframe[data-asset-frame]"), "the card's page did not run"
        guest.click(card + " [data-action='asset-panel']")
        frame = "#asset-panel iframe[data-asset-frame]"
        guest.wait("the page in the panel", lambda: count(guest, frame) == 1, timeout=30)
        assert page_runs(guest, frame), "the panel's page did not run"
        print("a guest's HTML asset runs in its card and in the side panel")
    finally:
        guest.close()
    # The owner's share panel is still open over the page.
    browser.click('#session-share-dialog [aria-label="Close"]')
    browser.wait("the share panel closed", lambda: count(browser, "#session-share-dialog") == 0)
    # The scenarios after it read tool rows of the full transcript.
    choose_transcript(browser, "full")


def page_runs(browser, frame):
    """Whether the figure's page runs in the viewer frame `frame`: its
    script writes `#state`. A viewer the page may not frame shows Chrome's
    error page instead, and never does."""
    element = browser.find(frame)
    call("POST", browser.path("/frame"), {"id": {ELEMENT: element}})
    try:
        inner = call("POST", browser.path("/element"), {"using": "css selector", "value": "iframe"})[ELEMENT]
        call("POST", browser.path("/frame"), {"id": {ELEMENT: inner}})
        browser.wait("the page's script", lambda: browser.text("#state").startswith("ran"), timeout=20)
        return True
    except (RuntimeError, KeyError):
        return False
    finally:
        call("POST", browser.path("/frame"), {"id": None})


def guest_link(browser):
    """A conversation share: the owner makes links in one panel, and whoever
    opens one uses the session in a sandboxed page that cannot reach the
    owner's token, until the owner revokes it."""
    new_session(browser)
    # A session that is not created yet has nothing to share, and says so.
    menu(browser, "share")
    browser.wait("why not", lambda: "send a message before sharing" in browser.text("body"))
    assert count(browser, "#session-share-dialog") == 0
    send(browser, "before the guest")
    browser.wait("the reply", lambda: answers(browser) == 1)
    idle(browser)

    # The session list's own menu opens the panel, on the form of a first link.
    row = "aside [data-session-row]:has([aria-current=true])"
    hover(browser, row)
    browser.wait("the ⋮", lambda: shown(browser, row + " [data-row-menu]"))
    browser.click(row + " [data-row-menu]")
    browser.wait("the row's menu", lambda: count(browser, "aside [data-row-menu-list]") == 1)
    browser.click("aside [data-row-menu-list] [data-menu-item=share]")
    browser.wait("the share panel", lambda: count(browser, "#session-share-form") == 1)
    assert count(browser, "[data-session-link]") == 0
    # Its field keeps its focus and its text while it is typed in, a key at a
    # time as a person types.
    browser.script("document.querySelector('#session-share-label').focus()")
    for letter in "Alice":
        perform(browser, [{"type": "key", "id": "keys", "actions": [
            {"type": "keyDown", "value": letter}, {"type": "keyUp", "value": letter},
        ]}])
    assert browser.script("return document.activeElement.id") == "session-share-label"
    assert browser.script("return document.querySelector('#session-share-label').value") == "Alice"
    browser.click("#session-share-create")
    browser.wait("the first link", lambda: count(browser, "[data-session-link]") == 1)
    assert count(browser, "#session-share-form") == 0
    assert count(browser, "#session-share-revoke-all") == 0, "one link has nothing to revoke all of"

    # Another link lists beside it, and asks before it goes.
    browser.click("#session-share-add")
    browser.wait("the form", lambda: count(browser, "#session-share-label") == 1)
    browser.type("#session-share-label", "Lab")
    browser.click("#session-share-create")
    browser.wait("the second link", lambda: count(browser, "[data-session-link]") == 2)
    alice = share_link_of(browser, "Alice")
    lab = share_link_of(browser, "Lab")
    browser.shot("guest-link-panel")
    browser.click(lab + " [data-link-revoke]")
    browser.wait("the question", lambda: count(browser, lab + " [data-link-revoke-confirm]") == 1)
    assert count(browser, "[data-session-link]") == 2, "a revoke asks first"
    browser.click(lab + " [data-link-revoke-yes]")
    browser.wait("one link left", lambda: count(browser, "[data-session-link]") == 1)
    url = browser.script("return document.querySelector(arguments[0]).value", alice + " [data-link-url]")
    assert "/s/" in url, url

    guest = Browser()
    try:
        guest.go(url)
        guest.wait("the guest page", lambda: count(guest, "#guest-bar") == 1, timeout=40)
        assert "Alice" in guest.text("#guest-bar"), guest.text("#guest-bar")
        guest.wait("the transcript", lambda: "before the guest" in guest.text("#transcript"))
        # The page's sandbox: an opaque origin, with none of the owner's
        # storage, the token among it.
        sandbox = guest.script(
            """
            const out = { origin: window.origin };
            try { localStorage.length; out.storage = true; } catch (e) { out.storage = false; }
            try { document.cookie; out.cookie = true; } catch (e) { out.cookie = false; }
            return out;
            """
        )
        assert sandbox == {"origin": "null", "storage": False, "cookie": False}, sandbox
        # No sidebar, and the setup is the owner's.
        assert count(guest, "#sidebar") == 0 and count(guest, "aside [data-new-session]") == 0
        for chip in ["#agent-chip", "#model-chip", "#permission-mode"]:
            assert guest.script("return document.querySelector(arguments[0]).disabled", chip), chip
        guest.shot("guest-link-page")

        # The commands act in the session or show it, and do not set it up.
        guest.script("document.querySelector('main button[aria-label=Commands]').click()")
        guest.wait("the commands", lambda: count(guest, '[data-command="compact"]') == 1)
        sheet_at_rest(guest)
        for command in ["goal", "skills", "permissions"]:
            assert count(guest, '[data-command="%s"]' % command) == 1, command
        for command in ["rename", "share", "schedule", "webhook", "preset"]:
            assert count(guest, '[data-command="%s"]' % command) == 0, command
        guest.click("#sheet [data-command=permissions]")
        guest.wait("the note", lambda: count(guest, "[data-owner-only]") == 1)
        assert count(guest, "#permission-form") == 0
        guest.shot("guest-link-permissions")
        # Every tab of the session panel opens without a refused request.
        for tab in ["Usage", "Runtimes", "Skills", "Goal", "Background", "Events"]:
            # The tabs show their icons; each names itself in its label
            # (docs/site/specs/web-polish.md, B10).
            session_tab(guest, tab)
            settle(guest)
            guest.shot("guest-link-tab-" + tab.lower())
            assert "cannot use" not in guest.text("body"), (tab, guest.text("body"))
        # The goal is a guest's to set.
        guest.script("document.querySelector('[data-session-tab=\"goal\"]').click()")
        guest.wait("the goal's field", lambda: count(guest, "#goal-input") == 1)
        guest.type("#goal-input", "the guest's goal")
        guest.click("#goal-set")
        browser.wait("the goal for the owner", lambda: count(browser, "#goal-bar") == 1)
        guest.script("document.activeElement && document.activeElement.blur()")
        guest.type("body", ESCAPE)

        # A guest's message reaches the agent while the goal's runs go, one
        # right after another, labelled for people.
        guest.wait("the composer", lambda: count(guest, "#composer") == 1)
        guest.type("#composer", "from the guest")
        guest.type("#composer", ENTER)
        guest.wait("the guest's message", lambda: "from the guest" in guest.text("#transcript"))
        guest.wait("the label", lambda: count(guest, "[data-guest-label]") == 1)
        browser.wait("the label for the owner", lambda: count(browser, "[data-guest-label]") == 1)
        # Its text, not `innerText`: an off-screen row skips rendering
        # (`content-visibility: auto`), and its `innerText` can be empty.
        label = lambda: browser.script("return document.querySelector('[data-guest-label]').textContent")
        browser.wait("the label names Alice for the owner", lambda: "Alice" in label())
        browser.shot("guest-link-owner")
        guest.check()

        # The scripted model never finishes a goal, so it ends here.
        guest.script("document.querySelector('#goal-open').click()")
        guest.wait("the cancel", lambda: count(guest, "#sheet [data-goal-action=cancel]") == 1)
        guest.click("#sheet [data-goal-action=cancel]")
        guest.wait("the goal's end", lambda: count(guest, "#goal-bar") == 0)
        guest.type("body", ESCAPE)

        # Revoking all of them ends the link for whoever has it open, once
        # the owner says so.
        browser.click("#session-share-add")
        browser.wait("the form", lambda: count(browser, "#session-share-label") == 1)
        browser.click("#session-share-create")
        browser.wait("two links", lambda: count(browser, "[data-session-link]") == 2)
        browser.click("#session-share-revoke-all")
        browser.wait("the question", lambda: count(browser, "#session-share-revoke-all-confirm") == 1)
        assert count(browser, "[data-session-link]") == 2, "revoking all asks first"
        browser.click("#session-share-revoke-all-yes")
        browser.wait("no links", lambda: count(browser, "[data-session-link]") == 0)
        browser.wait("the form again", lambda: count(browser, "#session-share-form") == 1)
        guest.wait("the link's end", lambda: count(guest, "#guest-gone") == 1, timeout=40)
        guest.shot("guest-link-gone")
    finally:
        guest.close()
    browser.click("#session-share-close")


MODEL_SERVER = os.environ.get("MODEL_SERVER", "")
FAKE_MICROPHONE = ("--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream")


def dictation_phase(browser):
    return browser.script(
        "const b = document.querySelector('[data-dictation]'); return b ? b.dataset.dictation : 'idle'"
    )


def dictate(browser, then="#dictation-stop"):
    """Records a second of Chrome's fake microphone, then clicks `then`."""
    browser.click("#mic")
    browser.wait("the recording", lambda: dictation_phase(browser) == "recording", timeout=20)
    time.sleep(1.2)
    browser.click(then)


def dictation():
    """The composer's microphone (voice input spec section 3), through
    Chrome's fake microphone: the words land at the end of the draft, a
    failure keeps the recording for Retry, Escape abandons a recording, and
    the Settings switch sends the words at once. The daemon's first backend
    is the mock model's provider; its second is never there."""
    mic = Browser(switches=FAKE_MICROPHONE)
    try:
        mic.go(LINK)
        mic.wait("the connection", lambda: mic.text("#connected") != "")
        new_session(mic)
        mic.wait("the microphone", lambda: count(mic, "#mic") == 1)
        set_text(mic, "#composer", "Fix it")
        dictate(mic)
        mic.wait("the words", lambda: composer_text(mic).startswith("Fix it and add a test ("), timeout=30)
        recorded = composer_text(mic)
        # Its daemon's `[speech] recording` is WAV (test-web-page.sh).
        assert recorded == "Fix it and add a test (wav)", recorded
        assert dictation_phase(mic) == "idle"
        assert mic.script("return document.activeElement.id") == "composer"
        print("dictated words join the draft:", recorded)

        # Every backend fails once: the bar says why, and Retry sends the
        # same recording again.
        urllib.request.urlopen(urllib.request.Request(MODEL_SERVER + "/v1/audio/fail-next", data=b"{}"), timeout=10)
        set_text(mic, "#composer", "")
        dictate(mic)
        mic.wait("the failure", lambda: dictation_phase(mic) == "failed", timeout=30)
        reason = mic.text("[data-dictation] [role=alert]")
        assert "custom.local" in reason and "nowhere" in reason, reason
        mic.click("#dictation-retry")
        mic.wait("the retried words", lambda: composer_text(mic).startswith("and add a test ("), timeout=30)
        print("a failure names each backend, and Retry transcribes the kept recording")

        # Escape abandons a recording and leaves the draft alone.
        set_text(mic, "#composer", "keep this")
        mic.click("#mic")
        mic.wait("the recording", lambda: dictation_phase(mic) == "recording", timeout=20)
        mic.script("window.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true}))")
        mic.wait("the composer's row", lambda: dictation_phase(mic) == "idle")
        time.sleep(1.5)
        assert composer_text(mic) == "keep this", composer_text(mic)
        print("Escape abandons a recording")

        # Sent at once, with the Settings switch.
        open_section(mic, "settings", "display")
        mic.click('[data-dictation-send="true"]')
        view(mic, "chat")
        mic.wait("the microphone", lambda: count(mic, "#mic") == 1)
        set_text(mic, "#composer", "")
        dictate(mic)
        mic.wait("the sent message", lambda: "and add a test (" in mic.text("#transcript"), timeout=30)
        assert composer_text(mic) == "", composer_text(mic)
        open_section(mic, "settings", "display")
        mic.click('[data-dictation-send="false"]')
        print("the switch sends dictated words at once")
        if SCREENSHOTS:
            dictation_shots(mic)
    finally:
        mic.close()


def dictation_shots(mic):
    """The bar's states in both themes, at desktop and phone sizes, for
    looking at (SCREENSHOT_DIR)."""
    for theme in ("light", "dark"):
        mic.script("localStorage.setItem('cookie.theme', arguments[0])", theme)
        mic.go(LINK.split("#")[0])
        mic.wait("the connection", lambda: mic.text("#connected") != "")
        for size, (width, height) in (("desktop", (1280, 800)), ("phone", (390, 844))):
            mic.phone(width, height)
            view(mic, "chat")
            mic.wait("the microphone", lambda: count(mic, "#mic") == 1)
            set_text(mic, "#composer", "Also add a test for an empty name")
            mic.shot("dictation-%s-idle-%s" % (size, theme))
            mic.click("#mic")
            mic.wait("the recording", lambda: dictation_phase(mic) == "recording", timeout=20)
            time.sleep(2)
            mic.shot("dictation-%s-recording-%s" % (size, theme))
            urllib.request.urlopen(urllib.request.Request(MODEL_SERVER + "/v1/audio/fail-next", data=b"{}"), timeout=10)
            mic.click("#dictation-stop")
            mic.wait("the failure", lambda: dictation_phase(mic) == "failed", timeout=30)
            mic.shot("dictation-%s-failed-%s" % (size, theme))
            mic.click("#dictation-discard")
            mic.wait("the composer's row", lambda: dictation_phase(mic) == "idle")


SCENARIOS = [
    ("basics", basics, "chat", []),
    ("torn_down", torn_down, "chat", ["basics"]),
    ("long_lived", long_lived, "chat", ["basics"]),
    ("composer", composer, "chat", []),
    ("composer_keys", composer_keys, "chat", []),
    ("tool_rows", tool_rows, "chat", []),
    ("pinned_rows", pinned_rows, "chat", ["tool_rows"]),
    ("streaming_scroll", streaming_scroll, "chat", []),
    ("open_row_streams", open_row_streams, "chat", []),
    ("streaming_text", streaming_text, "chat", []),
    ("long_opening", long_opening, "chat", []),
    ("long_session", long_session, "long", []),
    ("history_gap", history_gap, "long", ["long_session"]),
    ("newest_first", newest_first, "long", []),
    # It pauses its daemon.
    ("history_reconnect", history_reconnect, "long", ["newest_first"]),
    ("history_page_elsewhere", history_page_elsewhere, "long", ["newest_first"]),
    ("watched_history", watched_history, "long", []),
    ("near_view", near_view, "long", []),
    # Its daemon has sessions last active months ago (test-web-page.sh).
    ("session_list_older", session_list_older, "long", []),
    # Its daemon has only sessions last active weeks ago (test-web-page.sh).
    ("session_list_rollback", session_list_rollback, "rollback", []),
    ("message_menu", message_menu, "chat", ["basics"]),
    ("session_depth", session_depth, "depth", []),
    ("compaction_row", compaction_row, "depth", []),
    ("goal_requirements", goal_requirements, "depth", []),
    ("permission_rules", permission_rules, "depth", []),
    ("approval_suggestion_rules", approval_suggestion_rules, "depth", []),
    ("management", management, "chat", []),
    ("catalog_refresh", catalog_refresh, "catalog_refresh", []),
    ("views", views_2026, "chat", []),
    ("agent_missing", agent_missing, "chat", []),
    # Isolated daemon: startup has no cross-session usage to backfill.
    ("workspace_usage", workspace_usage, "usage", []),
    ("suspended_tab", suspended_tab, "chat", ["basics"]),
    # It pauses its daemon.
    ("notification_open", notification_open, "chat", []),
    ("reconnects", reconnects, "chat", []),
    # They pause the daemon.
    ("offline_launch", offline_launch, "chat", []),
    ("offline_cache", offline_cache, "chat", []),
    ("push_fetch", push_fetch, "chat", []),
    ("stale_build", stale_build, "chat", []),
    ("foreign_session", foreign_session, "chat", []),
    ("desktop_layout", desktop_layout, "chat", ["basics"]),
    ("files_switch", files_switch, "files", []),
    ("runtime_cards", runtime_cards, "chat", []),
    ("draft_first_message", draft_first_message, "chat", []),
    ("session_drafts", session_drafts, "chat", []),
    ("unread_and_select", unread_and_select, "chat", []),
    ("pins_and_filter", pins_and_filter, "chat", []),
    ("session_list_order", session_list_order, "chat", []),
    ("opens_on_sessions", opens_on_sessions, "chat", ["basics"]),
    ("skills_view", skills_view, "chat", []),
    ("rows_stay_put", rows_stay_put, "chat", []),
    ("sheet_stays_put", sheet_stays_put, "chat", []),
    ("sheet_focus", sheet_focus, "chat", []),
    ("reduced_transcript", reduced_transcript, "chat", []),
    ("asset_figures", asset_figures, "chat", []),
    ("guest_assets", guest_assets, "chat", []),
    ("assets_tab", assets_tab, "chat", []),
    ("open_tool_header", open_tool_header, "chat", []),
    ("session_badges", session_badges, "chat", ["management", "runtime_cards"]),
    ("renaming", renaming, "chat", ["basics"]),
    ("cron", cron_jobs, "chat", []),
    ("webhooks", webhooks, "chat", []),
    ("session_schedules", session_schedules, "chat", []),
    ("deleting", deleting, "chat", []),
    ("archiving", archiving, "archive", []),
    ("subagent_chips", subagent_chips, "chips", []),
    ("projects", projects, "chat", ["basics", "composer"]),
    ("narrow", narrow, "chat", []),
    ("foreign_origin", foreign_origin, "chat", []),
    ("phone_layout", phone_layout, "chat", []),
    ("touch_message_menu", touch_message_menu, "chat", []),
    ("sheet_grip", sheet_grip, "chat", []),
    ("projects_phone", projects_phone, "chat", []),
    ("phone_audit", audit, "chat", []),
    # Its daemon's agent keeps memory (test-web-page.sh).
    ("memory_changes", memory_changes, "memory", []),
    ("mcp_sign_in", mcp_sign_in, "oauth", []),
    # Its daemon's `local` runtime hosts MCP servers (test-web-page.sh).
    ("runtime_mcp", runtime_mcp, "runtime_mcp", []),
    ("acp_agents", acp_agents, "acp", []),
    ("acp_questions", acp_questions, "acp", []),
    ("acp_subagent_reports", acp_subagent_reports, "acp", []),
    ("acp_reconnect", acp_reconnect, "acp", []),
    # It restarts its daemon.
    ("acp_restart", acp_restart, "acp_restart", []),
    # It restarts its daemon.
    # It has a browser of its own for the guest, in its own group's load.
    ("guest_link", guest_link, "guest", []),
    # Its daemon has `[speech]` backends (test-web-page.sh), and it
    # records with a fake microphone.
    ("dictation", dictation, "dictation", []),
    ("session_restart", session_restart, "session_restart", []),
    # It restarts its daemon.
    ("queue_box", queue_box, "queue_box", []),
    # It restarts its daemon.
    ("restart_daemon", restart_daemon, "restart", []),
    # It restarts its daemon and holds its start (test-web-page.sh).
    ("daemon_starting", daemon_starting, "restart", []),
    ("install_prompt", install_prompt, "install", []),
    ("install_on_phones", install_on_phones, "install", []),
    ("panic_hook", panic_hook, "install", []),
    ("onboarding", onboarding, "install", []),
    # It changes its daemon's address, whose public port is set
    # (test-web-page.sh).
    ("address", address, "address", []),
    # It stops the other daemon.
    ("daemon_change", daemon_change, "install", []),
]


def plan(names):
    """The groups to run for scenarios `names` (all when empty), each the
    list of its scenarios in suite order with what they need."""
    known = {name: (group, needs) for name, _, group, needs in SCENARIOS}
    unknown = [name for name in names if name not in known]
    if unknown:
        sys.exit("unknown scenarios: %s (known: %s)" % (" ".join(unknown), " ".join(known)))
    chosen = set(names or known)
    pending = list(chosen)
    while pending:
        for need in known[pending.pop()][1]:
            if need not in chosen:
                chosen.add(need)
                pending.append(need)
    groups = {}
    for name, _, group, _ in SCENARIOS:
        if name in chosen:
            groups.setdefault(group, []).append(name)
    return list(groups.values())


def run(names):
    functions = {name: function for name, function, _, _ in SCENARIOS}
    browser = None
    try:
        for name in names:
            started = time.time()
            function = functions[name]
            SCENARIO[0] = name
            if function.__code__.co_argcount:
                if browser is None:
                    browser = Browser()
                    connect(browser)
                function(browser)
                browser.check()
            else:
                function()
            print("scenario %s passed in %.0f s" % (name, time.time() - started), flush=True)
    finally:
        if browser is not None:
            browser.close()


if PLAN:
    for group in plan(sys.argv[2:]):
        print(" ".join(group))
else:
    run(sys.argv[8:] or [name for name, _, _, _ in SCENARIOS])
