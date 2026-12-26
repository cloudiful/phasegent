# phasegent

[简体中文](README.zh-CN.md)

`phasegent` is a CLI for tracking issues and linking them to Git branches and
worktrees. Use it on its own or with OpenCode, Pi, Claude Code or Codex CLI.

## Install

Build from source with Git, stable Rust and Cargo:

```sh
git clone https://forgejo.cloud1ful.com/tools/phasegent.git
cd phasegent
cargo install --path . --features postgres,notify-dingtalk,notify-email
```

On Windows x64, you can instead install the MSI from the
[releases page](https://forgejo.cloud1ful.com/tools/phasegent/releases)
and open a new terminal.

## Try it offline

In a regular terminal, choose a directory **outside any Git repository** so
`issue create` won't create or switch branches. With the default settings,
`local` stores issues in SQLite and needs no account or network connection.

```sh
phasegent --provider local issue create --title "Fix login" --body "Handle expired sessions"
phasegent --provider local issue search --query "Fix login"
```

The search results should include the new issue. Use its number in place of
`N` in `phasegent --provider local issue get N` to read the full description.

## Connect a remote tracker

Run `phasegent --help admin auth` for provider-specific settings. For example,
to connect to Redmine, replace the URL and enter your API key at the prompt:

```sh
phasegent --provider redmine admin auth setup --api-base https://redmine.example.com
```

Only human operators can run `admin` commands. Keep
[phasegent.jsonc](docs/config-file.md) private: it stores credentials in plain text.

## Agent integrations

For OpenCode, Pi and Codex CLI, run `phasegent skill install` in a trusted terminal
first. The shared skill provides instructions, not permissions.

| Host | Capabilities | Get started |
| --- | --- | --- |
| OpenCode | Role-based delegation, structured records and session worktrees | Run `phasegent plugin install`. For project-only setup, add `--project` to both install commands. |
| [Pi](skills/phasegent/references/pi.md) | Read-only tracker access and user-approved local changes | Run `phasegent plugin install --host pi` globally, then `/reload` and `/phasegent authorize` in Pi. |
| Claude Code | Advice only: explore, plan or review within an explicit project scope | From a trusted checkout, load `claude --plugin-dir /absolute/path/to/phasegent/assets/claude` and try `/phasegent:plan`. |
| [Codex CLI](skills/phasegent/references/codex.md) | Offline issue analysis without live access or a verified role | Invoke `$phasegent` with an issue snapshot you have reviewed, redacted and approved for sharing. |

## Help

Start with `phasegent --help` or `phasegent --help issue create`.
See [agent records](docs/agent-records.md) and [worktrees](docs/worktree-maintenance.md).

**License:** [Apache-2.0](LICENSE)
