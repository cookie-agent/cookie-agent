# Cookie Agent

<p align="center"><img src="assets/logo.png" alt="Cookie Agent logo" width="256"></p>

One home for all your agents.

[![Website](https://img.shields.io/badge/website-cookie--agent.github.io-orange)](https://cookie-agent.github.io/)
[![Documentation](https://img.shields.io/badge/docs-cookie--agent.github.io%2Fdoc-blue)](https://cookie-agent.github.io/doc/)

Cookie Agent keeps your agents in one always-on daemon. They remember what
they learn, work on any of your machines, run on a schedule, and hand you what
they make, and you open every session from a terminal, a browser, or your
phone. Use Cookie Agent's own agents, or bring Claude Code and Codex. Written
in Rust.

## Quick start

Install the latest release on Linux or macOS:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/cookie-agent/cookie-agent/releases/latest/download/cookie_agent-installer.sh | sh
```

On Windows, use PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/cookie-agent/cookie-agent/releases/latest/download/cookie_agent-installer.ps1 | iex"
```

See the [installation guide](https://cookie-agent.github.io/doc/latest/install/)
for direct binary downloads, nightly builds, configuration, and the first run.
Running `cookie` opens the TUI on the daemon already running on this
machine, or starts one inside its own process when none is. In the TUI, type
`/onboard` to open **Set up**. Sign in to a provider and pick a default
model, or add an ACP agent. Choose **Finish** to save and start a session.

```sh
cookie
```

For headless use after setup (`cookie run` does not download agents):

```sh
cookie run "Review this workspace"
```

## Documentation

Setup, configuration, and guides are at
[cookie-agent.github.io/doc](https://cookie-agent.github.io/doc/).

## License

Cookie Agent is licensed under the [Cookie Agent License](LICENSE): the Apache
License 2.0 with one added condition. You can use, modify, fork, and self-host
it for free, including commercially and as an internal tool for your team. The
exception: an organization with annual revenue of USD 10,000 or more needs a
commercial license to offer Cookie Agent (its daemon, gateway, or runtime, or a
product that embeds them) to third parties as a hosted service. Contact
realquantumcookie@gmail.com for one.

By submitting a contribution, you agree to the contribution terms in the
license, which let the project owner include your contribution in commercial
licenses.

The `cookie_agent_identity`, `cookie_agent_protocol`,
`cookie_agent_protocol_transport`, and `cookie_agent_plugin_sdk` crates are
licensed under the standard
[Apache License 2.0](LICENSE-APACHE), so plugins, clients, and runtimes that
speak the protocol can be built and distributed under any terms. Releases
published before 2026-10-16 remain under the MIT License.
