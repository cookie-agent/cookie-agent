# Installation

## Shell installer

On Linux or macOS, install the latest stable release with the cargo-dist
installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/cookie-agent/cookie-agent/releases/latest/download/cookie_agent-installer.sh | sh
```

The installer selects the archive for the current platform, verifies its
SHA256 checksum, and installs `cookie` under `$CARGO_HOME/bin` (normally
`~/.cargo/bin`).

## PowerShell installer

On Windows x86_64 or ARM64, install the latest stable release with the
cargo-dist PowerShell installer:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/cookie-agent/cookie-agent/releases/latest/download/cookie_agent-installer.ps1 | iex"
```

The installer selects the matching MSVC ZIP archive, verifies its SHA256
checksum, and installs `cookie.exe` under `%CARGO_HOME%\bin` (normally
`%USERPROFILE%\.cargo\bin`).

## Release archives

Stable and nightly [GitHub releases](https://github.com/cookie-agent/cookie-agent/releases)
provide an archive and `.sha256` checksum for:

- Linux x86_64 with glibc
- Linux x86_64 with musl
- Linux aarch64 with glibc
- macOS Apple silicon
- macOS Intel
- Windows x86_64 (MSVC), as a ZIP archive
- Windows ARM64 (MSVC), as a ZIP archive

Linux and macOS archives use tar; Windows archives use ZIP. Download the archive
for your platform, verify its checksum, extract it, and place `cookie` or
`cookie.exe` on your `PATH`.

## Nightly builds

Once a day, when `main` changed since the last nightly and passes every check,
CI publishes it as a timestamped `v*-alpha.<timestamp>` prerelease with
archives for all seven targets, kept for about two weeks. Nightlies are for
testing; `cookie --version` names the nightly and the commit it was built
from.

Open the [prerelease list](https://github.com/cookie-agent/cookie-agent/releases?q=prerelease%3Atrue)
and select a nightly to download an archive or use its generated installer
command. Each prerelease provides PowerShell (`irm ... | iex`) and shell
(`curl ... | sh`) installers pinned to that prerelease.

## Updating

```sh
cookie update
```

updates `cookie` to the newest release on the channel it came from: a stable
release to the newest stable, a nightly to the newest nightly. `cookie update
--check` only reports; `cookie update --channel nightly` (or `stable`)
switches channels, and `cookie update --version <tag>` installs one release.
It replaces the binary it runs from, wherever it was installed, after
checking the download's SHA-256 and that the new binary runs. A build from
`cargo install` or a checkout updates the way it was built, or with an
explicit `--channel`.

A running daemon keeps the version it started with until it restarts: run
`cookie daemon restart` when convenient (it waits for running turns and
background calls). Each machine's runtimes run that machine's own `cookie`,
so update it on each. See [`cookie update`](clients/cli.md#cookie-update).

## Connect a model

Run `cookie` in a project and choose **Set up** (or type `/onboard`).
Sign in to a provider and pick a default model, or add an ACP agent, then
choose **Finish**. The [quickstart](quickstart.md) walks through setup and
a first session. Do this before using `cookie run`: it does not download
[official agents](extend/agents.md#official-agents).

Keep credentials out of Git: provider keys live in `~/.cookie-agent`, and a
`config.toml` you share can name them with `${env:NAME}` (see
[Environment interpolation](engine/configuration.md#environment-interpolation)).
