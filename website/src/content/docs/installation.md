---
title: Installation
description: Install the track CLI with Homebrew, the native installer, Cargo, or a prebuilt binary.
---

**Upgrading from Track 2?** Check [script changes](/track-cli/commands/#upgrading-scripts-from-track-2)
and [unfinished plans](/track-cli/commands/#migrating-apply-plans) before replacing
the binary. A version 1 resume file cannot resume a Track 3 plan.

## Homebrew (Package Manager)

```bash
brew tap OrekGames/tap
brew install track
```

Shell completions for bash, zsh, and fish are installed automatically.

To set up AI coding agents (Orek.ai, Claude Code, Codex, Cursor, Antigravity, Gemini CLI
and Copilot), run `track agent install` (Homebrew can't write into your home directory
itself).

## Native Install

macOS and Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/OrekGames/track-cli/main/scripts/install.sh | bash
```

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/OrekGames/track-cli/main/scripts/install.ps1 | iex
```

The native installers download the latest GitHub release archive, verify it with
`checksums-sha256.txt`, install `track` into a user-owned directory, and install
shell completions where supported.

On Linux, the release binaries need glibc 2.39 or newer (for example Ubuntu
24.04, Debian 13, Fedora 40 or RHEL 10). This applies to the native installer,
Homebrew on Linux and the downloaded archives. On an older distribution, build
from source instead (see [From Source](#from-source)).

Override the install directory with `TRACK_INSTALL_DIR`, or set
`TRACK_SKIP_PATH=1` to skip shell startup file or user PATH changes.

Pin a release with `TRACK_VERSION`. Replace `2.0.0` in both places with the
version you want:

```bash
curl -fsSL https://raw.githubusercontent.com/OrekGames/track-cli/v2.0.0/scripts/install.sh | TRACK_VERSION=2.0.0 bash
```

```powershell
$env:TRACK_VERSION = "2.0.0"; irm https://raw.githubusercontent.com/OrekGames/track-cli/v2.0.0/scripts/install.ps1 | iex
```

Optional editor skills install after the CLI is available (useful for
AI-assisted and scripted workflows). They install the bundled `track` reference
for Orek.ai, Claude Code, Codex, Cursor, Antigravity, Gemini CLI and Copilot:

```bash
track init --skills     # the skills only
track agent install     # the skills, plus session-start hooks and instructions where the tool has them
```

## From Source

```bash
cargo install --path crates/track
```

## Download a Binary

Download prebuilt binaries from the
[latest release](https://github.com/OrekGames/track-cli/releases). Archives are
available for macOS (arm64, x86_64), Linux (x86_64, arm64), and Windows
(x86_64, arm64).

## Shell completions

Generate completions for your shell:

```bash
track completions bash > track.bash
track completions zsh  > _track
track completions fish > track.fish
```

(Homebrew installs completions for you automatically.)
