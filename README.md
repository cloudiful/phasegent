# phasegent

[简体中文](README.zh-CN.md)

`phasegent` is a CLI for tracking issues and linking them to Git branches and
worktrees. Use it on your own or with OpenCode agents that share structured
progress updates and review results.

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

## Use with OpenCode

Install the plugin for session worktree management and the `phasegent` skill
for tracking and role instructions. Add `--project` to each command to install
only in the current checkout.

```sh
phasegent plugin install
phasegent skill install
```

## Help

Start with `phasegent --help` or `phasegent --help issue create`.
See [agent records](docs/agent-records.md) and [worktrees](docs/worktree-maintenance.md).

**License:** [Apache-2.0](LICENSE)
