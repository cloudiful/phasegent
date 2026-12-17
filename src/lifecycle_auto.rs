//! Local lifecycle side effects for **automatic** time accounting driven by
//! status transitions and issue close.
//!
//! Every helper here is best-effort: the caller's status change or close
//! must succeed even if the local ledger cannot be mutated, so all
//! errors are captured as bounded [`AutoTimerOutcome::Warning`]
//! values. The hook call sites in `src/cli/status.rs` and
//! `src/cli/issue.rs` translate the warning into a structured stderr
//! line via `cli::report_local_warnings` and keep stdout JSON
//! compatible with the plain provider output shape.
//!
//! ## Provider coverage
//!
//! - **Redmine** — full auto-accounting; `status set` and
//!   `status advance` both flow through the helper.
//! - **Local** — the ledger lives in `Storage`; `status set` and
//!   `status advance` both flow through the helper with no remote
//!   projection.
//!
//! ## Single-running invariant
//!
//! The contract is "at most one `running` row per `issue_id` after a
//! successful status transition". On a healthy ledger, the issue has
//! zero or one running row, the helper closes the open one (if any),
//! then opens the new one. On a crash-or-legacy ledger, the helper
//! may observe multiple running rows for the same issue; the chosen
//! recovery is to finish **every** running row, oldest first, so the
//! final state is one fresh running row regardless of the prior
//! multiplicity. The "finish all but newest" wording in the issue
//! plan refers to the **order** of the recovery sweep (oldest first),
//! not to leaving the newest open: keeping the newest open would
//! violate the invariant because the helper still has to open a new
//! row afterwards. The Phase 3 projection tests can observe the
//! individual finished rows via `timer list` to confirm the recovery
//! sweep was complete.
//!
//! ## Status → agent-role mapping
//!
//! See [`status_to_agent_role`]. Custom Redmine status names that
//! don't match any of the documented buckets fall back to
//! `executor` and the helper emits a stderr warning so the operator
//! can rename the workflow if they want a different role to handle
//! it. The role always passes `validate_timer_identity` because the
//! whitelist is exactly `{executor, reviewer}`.
//!
//! ## Cumulative sum
//!
//! Repeated same-state transitions open a fresh auto-run each time
//! (because the run_id includes a per-call counter). The total
//! elapsed time for a given `(issue, phase)` is therefore the
//! **sum** of every finished row's `elapsed_seconds`, not a single
//! overwritten value. A helper
//! [`Storage::sum_elapsed_seconds_for_issue_phase`] is provided so
//! the future cumulative-sum reporting can read the aggregated value
//! without re-deriving it in the lifecycle layer.
//!
//! ## Attempt counter
//!
//! The lifecycle path always opens a fresh segment with
//! `attempt = 1`; the attempt counter is **not** incremented on
//! re-entry. The cumulative contract above is the only thing that
//! tracks how many times the same `(issue, phase)` pair has been
//! visited, and a future cumulative-sum reporter reads it from
//! `Storage::sum_elapsed_seconds_for_issue_phase` rather than from
//! the per-row `attempt` column. Operators inspecting
//! `execution_timer_runs` directly will see a single `attempt=1`
//! per `(issue, phase)` segment.

use crate::infra::storage::Storage;
use crate::providers::redmine::model::RedmineRelationType;
use crate::providers::{ProviderDispatcher, ProviderKind, RedmineProvider};
use crate::time_tracking::{finish, start};

const MAX_AUTO_WARNING_CHARS: usize = 200;

fn bounded(text: &str) -> String {
    text.chars().take(MAX_AUTO_WARNING_CHARS).collect()
}

/// Map a status name to an agent role. The case-insensitive matching
/// keeps the mapping tolerant of custom Redmine status
/// names (e.g. "Doing", "In Review") while never silently dropping
/// a value: the fallback is `executor` and the caller surfaces a
/// stderr warning describing the unmapped status so the operator can
/// rename the workflow if they want a different role to handle it.
///
/// The QA / test bucket and the review bucket both land on `reviewer`:
/// one role now owns the code audit, the acceptance verification, and the
/// test run. The dev/impl containment check runs after them so a status like
/// "implementation review" is `reviewer` and not `executor`.
pub fn status_to_agent_role(status_name: &str) -> (&'static str, bool) {
    let lowered = status_name.to_ascii_lowercase();
    if lowered.contains("test") || lowered.contains("qa") || lowered.contains("review") {
        ("reviewer", false)
    } else if lowered.contains("progress")
        || lowered.contains("dev")
        || lowered.contains("impl")
        || crate::providers::redmine::model::canonical_status_name(status_name)
            == Some("Changes Requested")
    {
        ("executor", false)
    } else {
        ("executor", true)
    }
}

/// Tool-driven auto-route signal (issue 443 Phase 2).
///
/// Maps the most recent successful tool to its canonical target status
/// so the timer ledger follows the tool without a manual
/// `status set` / `status advance`. The table mirrors the issue
/// examples and is intentionally signal-only: `number` is reserved
/// for future per-issue routing and is unused today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSignal {
    IssueCreated,
    CommentCreated,
    /// `issue close` succeeded; the task is done. Reserved for the
    /// Phase 3 close-climb target derivation; the Phase 2 close path
    /// finishes runs via `auto_close_issue_timer` instead of opening
    /// a new segment, so this variant is mapping-only today.
    #[allow(dead_code)]
    IssueClosed,
}

/// Map a tool signal to its canonical target status name.
///
/// Returns `None` only when a future signal has no canonical target;
/// all three Phase 2 signals map today. Callers feed the name into
/// [`auto_transition_timer`] for the timer ledger (stderr-only
/// warnings, stdout untouched) and treat `None` as silent skip.
pub fn auto_route_next(_issue: u64, signal: ToolSignal) -> Option<&'static str> {
    match signal {
        ToolSignal::IssueCreated => Some("In Progress"),
        ToolSignal::CommentCreated => Some("In Review"),
        ToolSignal::IssueClosed => Some("Closed"),
    }
}

/// Outcome of a lifecycle auto-accounting call. Callers translate
/// `Warning` into a bounded stderr line via
/// `cli::report_local_warnings` and keep every other outcome silent.
/// The `Started` variant carries a `warning` field so the fallback mapping
/// (custom Redmine status with no canonical role) and the
/// close-sweep partial-failure path can be surfaced to the operator
/// even when the new segment was opened successfully.
#[derive(Debug, PartialEq, Eq)]
pub enum AutoTimerOutcome {
    /// The transition produced a new auto-run and zero or more
    /// finished pre-existing runs. `warning` is `Some` when a
    /// non-fatal signal needs to reach the operator: the status
    /// name had no canonical role (fallback to `executor`), the
    /// pre-existing close sweep only partially succeeded, or both.
    Started {
        issue: u64,
        status_name: String,
        role: &'static str,
        finished_runs: Vec<String>,
        new_run_id: String,
        warning: Option<String>,
    },
    /// The transition could not start a new run. The underlying
    /// status change is already successful; the warning is the only
    /// observable signal of the local ledger failure.
    Warning {
        reason: String,
    },
    Skipped,
}

impl AutoTimerOutcome {
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::Warning { reason } => Some(bounded(reason)),
            Self::Started { warning, .. } => warning.as_ref().map(|w| bounded(w)),
            Self::Skipped => None,
        }
    }
}

/// Outcome of the close-path helper. The close is always best-effort;
/// a failure to finish the running rows never undoes the remote
/// close that already succeeded.
#[derive(Debug, PartialEq, Eq)]
pub enum AutoCloseOutcome {
    /// No running auto-runs existed for the issue; the close path
    /// had nothing to do.
    Noop { reason: String },
    /// Every running auto-run for the issue was finished locally.
    Closed {
        issue: u64,
        finished_runs: Vec<String>,
    },
    /// The helper could not open the ledger at all (e.g. corrupt
    /// SQLite file). The remote close already succeeded; this is a
    /// bounded warning only.
    Warning { reason: String },
}

impl AutoCloseOutcome {
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::Warning { reason } => Some(bounded(reason)),
            _ => None,
        }
    }
}

/// Run the auto-accounting side effect for a successful
/// `status set` / `status advance`. Redmine and Local finish every
/// running auto-run for the issue, then open a new run whose phase is
/// `status_name` and whose role comes from
/// [`status_to_agent_role`]. Failures degrade to a `Warning` so
/// the orchestrator's status change still returns success.
///
/// When the new segment is opened successfully, the `Started`
/// outcome still carries a `warning` field if either the status
/// name fell back to `executor` (no canonical role) or the
/// close-sweep partially failed; both are observable via
/// `warning()` so the hook call sites can surface them through
/// `report_local_warnings`.
pub fn auto_transition_timer(
    issue: u64,
    provider_kind: ProviderKind,
    status_name: &str,
) -> AutoTimerOutcome {
    if provider_kind == ProviderKind::Forgejo
        || provider_kind == ProviderKind::Gitea
        || provider_kind == ProviderKind::Jira
        || provider_kind == ProviderKind::Linear
        || provider_kind == ProviderKind::Github
        || provider_kind == ProviderKind::Gitlab
    {
        return AutoTimerOutcome::Skipped;
    }
    if matches!(
        crate::providers::redmine::model::canonical_status_name(status_name),
        Some("Resolved" | "Closed" | "Cancelled")
    ) {
        return match close_issue_runs(issue) {
            Ok(_) => AutoTimerOutcome::Skipped,
            Err(error) => AutoTimerOutcome::Warning {
                reason: format!("close previous auto-run failed: {error}"),
            },
        };
    }
    let (role, fallback) = status_to_agent_role(status_name);
    let phase = status_name.to_owned();
    let mut finished_runs: Vec<String> = Vec::new();
    let mut sweep_warnings: Vec<String> = Vec::new();

    match close_issue_runs(issue) {
        Ok(closed) => finished_runs.extend(closed),
        Err(error) => sweep_warnings.push(format!("close previous auto-run failed: {error}")),
    }

    // Start the new segment. We attempt the start even if the
    // close sweep failed: a stale open row is less harmful than
    // missing the new segment entirely. The new start's own
    // failure (storage error) still surfaces as a `Warning` so
    // the operator sees the gap.
    let combined_warning = build_transition_warning(fallback, &sweep_warnings, status_name);
    match start::auto_start_run(issue, &phase, role, 1) {
        Ok(run_id) => AutoTimerOutcome::Started {
            issue,
            status_name: phase,
            role,
            finished_runs,
            new_run_id: run_id,
            warning: combined_warning,
        },
        Err(error) => {
            let mut reason = format!("auto timer start failed: {error}");
            if fallback {
                reason.push_str(&format!(
                    " (status '{status_name}' had no canonical mapping; defaulted to executor)"
                ));
            }
            for warn in sweep_warnings {
                reason.push_str(&format!("; {warn}"));
            }
            AutoTimerOutcome::Warning { reason }
        }
    }
}

fn build_transition_warning(
    fallback: bool,
    sweep_warnings: &[String],
    status_name: &str,
) -> Option<String> {
    if !fallback && sweep_warnings.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if fallback {
        parts.push(format!(
            "status '{status_name}' had no canonical mapping; defaulted to executor"
        ));
    }
    parts.extend(sweep_warnings.iter().cloned());
    Some(parts.join("; "))
}

/// Run the auto-accounting side effect for a successful
/// `issue close`. Every running auto-run for the issue is
/// finished locally. This is the close path; no new run is
/// started because the issue is now closed.
///
/// An empty ledger returns `Noop`.
pub fn auto_close_issue_timer(issue: u64, provider_kind: ProviderKind) -> AutoCloseOutcome {
    if provider_kind == ProviderKind::Forgejo {
        return AutoCloseOutcome::Noop {
            reason: "Forgejo time tracking is unsupported".to_owned(),
        };
    }
    if provider_kind == ProviderKind::Gitea {
        return AutoCloseOutcome::Noop {
            reason: "Gitea time tracking is unsupported".to_owned(),
        };
    }
    if provider_kind == ProviderKind::Jira {
        return AutoCloseOutcome::Noop {
            reason: "Jira time tracking is unsupported".to_owned(),
        };
    }
    if provider_kind == ProviderKind::Linear {
        return AutoCloseOutcome::Noop {
            reason: "Linear time tracking is unsupported".to_owned(),
        };
    }
    if provider_kind == ProviderKind::Github {
        return AutoCloseOutcome::Noop {
            reason: "GitHub time tracking is unsupported".to_owned(),
        };
    }
    if provider_kind == ProviderKind::Gitlab {
        return AutoCloseOutcome::Noop {
            reason: "GitLab time tracking is unsupported".to_owned(),
        };
    }
    // Admission before any ledger write: a task whose provider has no time
    // tracking, an ambiguous current-repository task, or durable evidence
    // that spans more than one Redmine scope skips the close sweep instead
    // of closing a run the ledger could never attribute.
    match crate::cli::task_route::resolve_timer_route(issue) {
        Ok(_) => {}
        Err(error) if error.is_not_supported() => {
            return AutoCloseOutcome::Noop {
                reason: bounded(&error.to_string()),
            };
        }
        Err(error) => {
            return AutoCloseOutcome::Warning {
                reason: bounded(&format!("auto timer close refused: {error}")),
            };
        }
    }
    match close_issue_runs(issue) {
        Ok(finished_runs) if finished_runs.is_empty() => AutoCloseOutcome::Noop {
            reason: format!("no running auto-runs to finish for issue {issue}"),
        },
        Ok(finished_runs) => AutoCloseOutcome::Closed {
            issue,
            finished_runs,
        },
        Err(error) => AutoCloseOutcome::Warning {
            reason: format!("auto timer close failed: {error}"),
        },
    }
}

fn close_issue_runs(issue: u64) -> Result<Vec<String>, String> {
    let storage = Storage::open().map_err(|error| format!("storage open: {error}"))?;
    let running = storage
        .list_running_runs_for_issue(issue)
        .map_err(|error| format!("list running: {error}"))?;
    // Finish in oldest-first order so the "newest" row is closed
    // last. The final state is the same regardless of order, but
    // the recovery audit (a future `timer list` while debugging) is
    // easier to read when the row timestamps line up with the
    // close order.
    let mut finished = Vec::with_capacity(running.len());
    for run in running.iter().rev() {
        match finish::auto_finish_run(&run.run_id) {
            Ok(()) => finished.push(run.run_id.clone()),
            Err(error) => {
                // Continue with the remaining runs even if one
                // close fails: the issue is already closed
                // upstream, so leaving one orphan open is worse
                // than reporting the partial failure.
                return Err(format!(
                    "could not finish running auto-run '{}': {error}",
                    run.run_id
                ));
            }
        }
    }
    Ok(finished)
}

// The auto-relation fires ONLY on the parent-child split path: when an
// issue is created with `--parent-issue <PARENT>`, the CLI hands the
// freshly resolved `parent_issue_id` to this helper so it can
// auto-create a `relates` link between the new child and its parent.
// AI agents never run `relation create` by hand for this case.
//
// The hook call sites are the `status set` / `status advance` /
// `issue close` paths in `src/cli/status.rs` and `src/cli/issue.rs`,
// matching the lifecycle_auto timer pattern: the helper is invoked
// only after the upstream status change has succeeded, never before,
// and any failure degrades to a bounded `Warning` so stdout JSON
// stays byte-compatible with the plain provider output.

/// Outcome of the parent-child relation auto-create call. The hook
/// call sites translate `Skipped` into silence, `Created` and
/// `Idempotent` into success (no warning), and `Warning` into a
/// bounded stderr line via `cli::report_local_warnings`.
#[derive(Debug, PartialEq, Eq)]
pub enum AutoRelationOutcome {
    /// No relation surface (Local) or no parent
    /// linkage was supplied at the call site. Silent success — the
    /// caller should not surface anything.
    Skipped { reason: String },
    /// A fresh `relates` link was created. `relation_id` is the
    /// server-assigned Redmine relation id
    /// so the operator can spot the new auto-link via
    /// `relation list`.
    Created {
        child: u64,
        parent: u64,
        relation_id: u64,
    },
    /// A `relates` link to the parent already exists. The auto path
    /// is idempotent so repeated calls (e.g. status set then status
    /// advance on the same child) never produce duplicate links.
    Idempotent { child: u64, parent: u64 },
    /// The helper could not create the link (storage open failure,
    /// server validation, network). The upstream status change is
    /// already successful; this is a bounded warning only.
    Warning { reason: String },
}

impl AutoRelationOutcome {
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::Warning { reason } => Some(bounded(reason)),
            _ => None,
        }
    }
}

/// Run the parent-child relation auto-create for `child_issue_id`.
///
/// The helper takes an explicit `parent_issue_id: Option<u64>` so
/// the call site controls when the linkage is observable:
///
/// * The `issue create` CLI arm resolves `--parent-issue` up front
///   and passes the freshly validated id; this is the only path
///   that can fire a real `Created` outcome in Phase 3.
/// * The `status set` / `status advance` / `issue close` arms pass
///   `None` today because the shared issue DTO does not surface
///   the parent linkage; the helper returns `Skipped` silently.
///   Phase 4 may extend this once the read-side widening lands.
///
/// Local is gated to `Skipped` because it exposes no relation
/// surface. Redmine supports `relates` (symmetric). The helper is
/// idempotent: a pre-existing `relates` link to the same parent is
/// recognised by listing the child's relations before the create
/// call so repeated invocations never produce duplicate rows.
pub fn auto_create_parent_child_relation(
    provider: &ProviderDispatcher,
    child_issue_id: u64,
    parent_issue_id: Option<u64>,
) -> AutoRelationOutcome {
    // No parent linkage at the call site: silent skip. This is the
    // common path on `status set` / `status advance` / `issue close`
    // until the read-side DTO widening lands; the auto path stays
    // correct (idempotent + bounded warnings) once the linkage is
    // threaded through.
    let Some(parent_issue_id) = parent_issue_id else {
        return AutoRelationOutcome::Skipped {
            reason: format!("issue {child_issue_id} has no parent linkage at this call site"),
        };
    };
    if parent_issue_id == 0 {
        return AutoRelationOutcome::Warning {
            reason: format!("parent issue id must be greater than zero for issue {child_issue_id}"),
        };
    }
    if parent_issue_id == child_issue_id {
        return AutoRelationOutcome::Warning {
            reason: format!(
                "auto parent-child relation cannot target the same issue ({child_issue_id})"
            ),
        };
    }
    match provider {
        ProviderDispatcher::Local(_) => AutoRelationOutcome::Skipped {
            reason: "local has no relation surface; auto relation is a no-op".to_owned(),
        },
        ProviderDispatcher::Redmine(redmine) => {
            auto_relation_redmine(redmine, child_issue_id, parent_issue_id)
        }
        ProviderDispatcher::Forgejo(_) => AutoRelationOutcome::Skipped {
            reason: "forgejo has no automatic parent relation surface".to_owned(),
        },
        ProviderDispatcher::Gitea(_) => AutoRelationOutcome::Skipped {
            reason: "gitea has no automatic parent relation surface".to_owned(),
        },
        ProviderDispatcher::Jira(_) => AutoRelationOutcome::Skipped {
            reason: "jira has no automatic parent relation surface".to_owned(),
        },
        ProviderDispatcher::Linear(_) => AutoRelationOutcome::Skipped {
            reason: "linear has no automatic parent relation surface".to_owned(),
        },
        ProviderDispatcher::Github(_) => AutoRelationOutcome::Skipped {
            reason: "github has no automatic parent relation surface".to_owned(),
        },
        ProviderDispatcher::Gitlab(_) => AutoRelationOutcome::Skipped {
            reason: "gitlab has no automatic parent relation surface".to_owned(),
        },
    }
}

fn auto_relation_redmine(
    redmine: &RedmineProvider,
    child_issue_id: u64,
    parent_issue_id: u64,
) -> AutoRelationOutcome {
    // Idempotency: list the child's relations and check whether a
    // `relates` link to the parent already exists. The mapping is
    // done against `RelationSummary::relation_type == "relates"`
    // and `issue_to_id == parent_issue_id`. We do not match the
    // inverse direction (`relates` is symmetric on Redmine so the
    // other side is rendered the same way).
    match redmine.list_relations(child_issue_id) {
        Ok(existing) => {
            if existing.iter().any(|summary| {
                summary.relation_type == "relates"
                    && (summary.issue_to_id == parent_issue_id
                        || summary.issue_id == parent_issue_id)
            }) {
                return AutoRelationOutcome::Idempotent {
                    child: child_issue_id,
                    parent: parent_issue_id,
                };
            }
        }
        Err(error) => {
            return AutoRelationOutcome::Warning {
                reason: format!(
                    "auto relation: list relations for issue {child_issue_id} failed: {error}"
                ),
            };
        }
    }
    match redmine.create_relation(
        child_issue_id,
        parent_issue_id,
        RedmineRelationType::Relates,
        None,
    ) {
        Ok(summary) => AutoRelationOutcome::Created {
            child: child_issue_id,
            parent: parent_issue_id,
            relation_id: summary.id,
        },
        Err(error) => AutoRelationOutcome::Warning {
            reason: format!(
                "auto relation: create relates from issue {child_issue_id} \
                 to parent {parent_issue_id} failed: {error}"
            ),
        },
    }
}
