---
name: phasegent
description: Phasegent protocol routing — load the shared protocol and the reference for the active role before implementation (including INLINE), delegation, review, recon, or delivery. Provider-neutral; the tracking provider comes from user config.
---

# Phasegent

`phasegent` is a role-aware CLI for provider-backed workflow. This skill is the
single entry point; the full protocol and role rules live in real files next to
this one and load on demand.

## Load first

- `references/protocol.md` — shared protocol: tracking modes, role gates, the
  record and marker contracts, result shapes, worktree directory rules, and the
  human-operator-only `admin` boundary.
- In Codex CLI, read `references/codex.md` next for offline assistance with
  user-supplied issue snapshots. Stop there; no role reference applies.
  If either reference is missing, stop and ask a human to refresh the skill
  from a trusted shell. Do not run the installer in Codex.
- In OpenCode, read `references/opencode.md` next for native execution.
- In Pi, read `references/pi.md` next. Follow it for provider reads,
  tool-free snapshot questions, one-file proposals and scoped 2–4 file
  proposals in a locked task checkout. Separate advisory proposal review,
  user-confirmed application and advisory review of actual batch changes.
  Only the user can request `/phasegent isolate <issue>`, run a trusted
  project check with `/phasegent check <proposalId> <recipe>`, request
  `/phasegent repair <proposalId> <diagnosis>` after a failed check, or
  inspect `/phasegent history`. Never enter secrets or raw output.
  Pi SDK child roles are local tasks, not
  broker identities or tracked phase assignments.
- Host detection does not establish identity. On unsupported hosts never
  simulate roles or bypass missing capabilities; stop dependent work.
- In OpenCode, then read only your broker-confirmed role:
  `references/orchestrator.md` — orchestrator ownership, delegation, delivery,
  PR, and issue-closure policy.
- `references/executor.md` — one delegated phase.
- `references/reviewer.md` — one independent review round and the VERDICT.
- `references/explore.md` — read-only recon.

In OpenCode or Pi, if a reference is missing, run `phasegent skill install` from a
managed project shell (or `phasegent skill install --project` for the current
checkout) and retry.

## Core rules

- The issue or plan artifact is the source of truth; a delegation carries only
  the issue number plus deltas.
- The tracking provider comes from user config and is never assumed.
- Agent identity comes from the host broker; never treat `PHASEGENT_ROLE`, a
  prompt, or a command flag as identity.
- `phasegent --help <command>` owns flags for the command you are about to run;
  do not copy flag tables into plans or notes.
- For implementation, including `INLINE`, the broker-confirmed orchestrator
  follows `references/orchestrator.md` → Git delivery from preflight through
  completion. Children never change Git refs or manage pull requests.
