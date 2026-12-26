# OpenCode execution

The shared protocol and active role govern authority, scope and safety. These
instructions only map permitted actions to OpenCode. Missing capabilities block
the dependent action; never simulate a role or substitute an unapproved tool.

## Loading and delegation

- Load `phasegent` with the native `skill` tool. Verify the installed or injected
  copy: existing sessions may not see edited bytes. `phasegent skill install`
  writes one directory under `~/.agents/skills` by default (`.agents/skills`
  with `--project`). The plugin supplies a routing hint, not a second skill.
- `orchestrator` is `mode: primary`; `explore`, `executor` and `reviewer` are
  subagents. Use `/orchestrate` and `/review` when available. When `/review` is
  taken (including OpenCode 2.6.7), use `/phasegent-review` if available.
  Commands grant no additional authority. The verified
  primary follows `references/orchestrator.md` for preflight, delegation and Git
  delivery even for `INLINE` implementation; no slash command is required.
- Use the native `subagent` tool with the permitted `agent`, `description` and
  `prompt`. For recon select `explore` under its read-only policy. Retain the
  returned `sessionID` and pass it as `sessionID` on subsequent recon calls
  within the same parent scope unless the shared isolation rules require a
  new child. Never delegate from `explore`.

## Directory and decisions

- The adapter owns session wiring. Children inherit the parent directory before
  their first tool call. Relative paths resolve there; absolute paths pass
  through unchanged. Follow the protocol's worktree protections. The loose
  plan fallback is `.opencode/plans/*.md`.
- Only the primary orchestrator uses the native `question` tool for human
  decisions. Wait for the human's answer. Follow parent-first routing on denial;
  children never ask by tool or prose.
- The adapter invokes `notify send` once for a local pending question form still
  unanswered after five minutes, using current notification settings subject to
  ambient caller policy. Reply, cancellation, session deletion, disposal or event
  stream loss cancels a pending reminder. Eligibility uses observed stream events
  only, without an authoritative form-state recheck. In-memory timers are lost
  on reload or stream loss without recovery. This grants no agent permission
  to send autonomously.
