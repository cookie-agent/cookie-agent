# Onboarding: the daemon's URL

Status: **implemented** (2026-12-27; client protocol 6.3.0); see the
[implementation notes](#implementation-notes). Approved by the user on
2026-12-27, with a preview of every screen.

Onboarding never asks where the daemon can be reached, so links the daemon,
an agent, or the TUI makes point at `127.0.0.1` or at nothing, and share
links work for nobody else. This adds an optional last step, **URL**, a
check that a URL reaches this daemon, and the same form where a link is
about to be made. It adds no setting: it writes `[server] page_url`,
`[public] url`, and `[public] listen`
([Server](../engine/server.md)).

## 1. The step

It comes after Tools, in every client. It is never required: Finish works
without it, and it is not among the daemon's `missing` requirements, so a
daemon that is already set up is not reported as incomplete.

> Optional: where will you open Cookie from? Its links to files and apps then work there.

| Answer | Asks for | Saves |
|---|---|---|
| **Only this computer** | nothing | removes the three keys where they are set |
| **My other devices too** | where you open Cookie | `[server] page_url` |
| **Other people too** | that, and where other people open your links | the same, and `[public]` |

- The answer starts at what the configuration says, so opening the step and
  finishing changes nothing.
- The web client fills in the page's own URL when `page_url` is unset and
  the page is not on a loopback address, and says so.
- **Where other people open your links** is **A separate URL** (the default)
  or **The same URL**. A separate URL sets `[public] listen`, kept as it
  is when set, else `127.0.0.1:7420`, and `[public] url`. It shows the
  cloudflared and Tailscale Funnel lines that point a tunnel at that port;
  cookie runs none of them. The same URL leaves `[public]` unset and says
  the sign-in page is then on the internet, protected only by the token.
- The step counts as done once `page_url` or `[public] url` is set.

Finish saves the URLs first, with `config.apply` (`set` changes, only for
keys that differ), then runs `onboarding.run`. A refused change shows its
reason and stays on the step.

## 2. Checking a URL

`address.check { url, listen? }` (client protocol 6.3.0) asks the daemon to
open `url` itself:

1. It makes a random challenge, held in memory while the check runs.
2. With `listen`, and nothing of its own listening there, it serves the
   public paths on that address until the check ends, so a tunnel can be
   tested before it is saved.
3. It requests `<url>/.well-known/cookie-agent/<challenge>`, following no
   redirect, for at most 10 seconds.
4. Both listeners answer a challenge in progress with its text, and anything
   else under that path with `404`.

The result is `outcome` (an open enum) and, when something answered, its HTTP
`status`:

| `outcome` | Meaning | Shown as |
|---|---|---|
| `reached` | this daemon answered | This URL reaches this Cookie. |
| `no_answer` | no HTTP answer | Nothing answered there. If the tunnel is running, your network may not let this computer open its own URL, so try it on your phone. |
| `other` | something else answered | Something answered, but not this Cookie. Check where the tunnel points. |
| `cannot_listen` | `listen` could not be opened | Port 7420 is in use by another program. |

For `other` with a redirect, `401`, or `403`, the text says the URL asks
for a sign-in first, as Cloudflare Access does.

A check never blocks saving. A guest cannot call it. The result carries
nothing of what answered but its status.

## 3. The public port opens at once

`[public] listen` now takes effect when the configuration is applied: the
daemon closes the old public listener and opens the new one. When the port
cannot be opened, the configuration still applies and
`ConfigStatus.diagnostics` says why until it opens or the key changes. At
start, a port that cannot be opened stops the daemon, as today.

## 4. Where a link is made

The warning that a link works only where the page can be reached, in the
web client's share dialog, Sharing view, conversation shares, and Webhooks
view, gets a **Set up URL** button in place of its link to the docs. It
opens the same form in a dialog of its own, starting at **Other people too**,
and returns to where it was opened. The warning follows the saved URL at
once, in every connected client. Guests never see the button.

## 5. The TUI and the command line

- The TUI's `/onboard` panel has the step, with the same words.
- `cookie onboard` asks the same questions last, and takes `--page-url <URL>`,
  `--public-url <URL>`, and `--public-listen <ADDR:PORT>`. `--public-url`
  alone uses the default port; `--yes` asks nothing and changes no URL
  that no option names. It prints each URL's check.

The words, the answers, the changes to save, and the check's texts are in
`client_state`, one copy for the three clients.

## 6. Out of scope

Running tunnels, detecting Tailscale, TLS certificates, and changing
`--listen` or `[server] host`.

## Implementation notes

Where the code differs from the text above, or settles what it leaves open:

- The approved preview called the step **Address**. The user renamed it, and
  every sentence of it, to URL on 2026-12-27; the protocol method and the
  names in the code keep "address".
- A reached public URL reads "Share links work at this URL.", as the
  approved preview had it, not the table's sentence. The web form and the TUI add "You can still finish."
  or "You can still save." after a check that failed.
- A URL the web client filled in is saved only once the user changes
  the form, so that opening the step and finishing changes nothing. The
  answer stays at what the configuration says even then; the preview moved
  it to **My other devices too** by itself. The TUI fills in nothing.
- With `[public] url` set and no `listen`, the form keeps both as they are
  and shows no port or tunnel lines. Changing that URL adds the default
  port.
- **Other people too** with no public URL typed saves `[public] listen`
  alone. **My other devices too** and **The same URL** remove the
  `[public]` keys that were set.
- The options of `cookie onboard` replace its questions about URLs, and change
  only the keys they name. `--public-url` alone keeps the `listen` there is.
- A `listen` at the daemon's own port answers `cannot_listen`.
- A public port that could not be opened is tried again every 10 seconds.
- Clients learn a new URL from `config.get`, which they read again on
  each configuration change; nothing was added to the protocol for it.
  Plugins learn a new `page_url` when they restart.
- The Sharing view had no warning; it has one now while it lists links.
- The `tailscale serve` line uses `[server] port`, so it is wrong for a
  daemon given another port with `--port`.
- The TUI's `/onboard` panel now scrolls, and drops the first tabs where
  they do not all fit, as this step is longer and its tab the last.
