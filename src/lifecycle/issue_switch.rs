//! Safe same-checkout issue-branch create/link/switch (issue 628 P4).
//!
//! The default `issue create` path creates the provider-scoped issue
//! branch when missing, records the durable link, and switches the
//! existing primary checkout onto it only when every gate holds: the
//! tree is clean, the current branch is the detected default (or the
//! explicit base), and no conflicting open task or fresh host occupancy owns this checkout.
//! Anything unsafe stays untouched with an actionable warning; dirty,
//! unknown, detached, and foreign-occupied states never stash, discard,
//! delete, or switch. Only local Git commands run here (`show-ref`,
//! `branch`, `checkout`, plus the read-only probes); default-branch
//! detection stays cached-only and no command touches the network.

use std::path::Path;

use crate::branch_links::{
    checkout_root, detect_default_branch, ensure_schema, read_origin_url, resolve_repo_key,
};
use crate::git_runner::GitRunner;
use crate::infra::storage::Storage;
use crate::worktree::{WorktreeRunner, is_clean};

#[path = "issue_switch/branch_name.rs"]
mod branch_name;
#[path = "issue_switch/switch_policy.rs"]
mod switch_policy;

// Explicit-branch provisioning is owned by the child module; the names
// stay reachable through this module for the lifecycle boundary.
pub use branch_name::{ExplicitLinkOutcome, ExplicitLinkParams, link_explicit_branch};

/// Inputs for [`create_link_and_switch`], bundled to stay under the
/// argument-count lint.
pub struct IssueSwitchParams<'a> {
    pub repo_path: &'a Path,
    pub issue_id: u64,
    pub task_id: Option<i64>,
    pub branch: &'a str,
    pub base: Option<&'a str>,
    pub scope_provider: &'a str,
    pub scope_project: Option<&'a str>,
    /// Explicit `--repository` scoping: a mismatch skips silently (this
    /// checkout is not the target).
    pub explicit_repository: Option<&'a str>,
    /// Session booking the switch; an association under the same
    /// `(issue, session)` pair is ours, while a still-open foreign task or
    /// fresh host occupancy of the checkout conflicts (mirroring acquire).
    pub session: Option<&'a str>,
    /// Closure evidence for the checkout's foreign associations. An absent
    /// answer keeps the previous conservative conflict; a confirmed closed
    /// historical task does not veto the switch.
    pub foreign_state: Option<&'a dyn crate::worktree::occupancy::ForeignIssueState>,
    /// The connected host whose fresh occupancy decides whether a foreign
    /// session still owns this checkout. An absent host keeps the switch
    /// conservative.
    pub host_api: Option<&'a dyn crate::worktree::opencode::OpenCodeApi>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CreateSwitchOutcome {
    Switched { branch: String, issue_id: u64 },
    AlreadyCurrent,
    Skipped { reason: String },
    Warning { reason: String },
    Blocked { reason: String },
}

impl CreateSwitchOutcome {
    /// Only genuine problems warn; deliberate skips and clean
    /// switches stay silent so stdout JSON is unchanged.
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::Warning { reason } | Self::Blocked { reason } => Some(super::bounded(reason)),
            _ => None,
        }
    }
}

/// Create `params.branch` when missing, record its durable link, and
/// switch the checkout onto it when safe. Best-effort throughout: no
/// outcome fails the remote create that already succeeded.
pub fn create_link_and_switch(
    git: &dyn GitRunner,
    wt: &dyn WorktreeRunner,
    params: &IssueSwitchParams<'_>,
) -> CreateSwitchOutcome {
    let issue_id = params.issue_id;
    let branch = params.branch.trim();
    if issue_id == 0 {
        return CreateSwitchOutcome::Warning {
            reason: "cannot link or switch: issue id must be greater than zero".to_owned(),
        };
    }
    if branch.is_empty() {
        return CreateSwitchOutcome::Warning {
            reason: format!("cannot link or switch issue {issue_id}: branch name is empty"),
        };
    }
    if params.scope_provider.trim().is_empty() {
        return CreateSwitchOutcome::Warning {
            reason: format!("cannot link or switch issue {issue_id}: provider scope is empty"),
        };
    }
    let project = match params
        .scope_project
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(project) => project,
        // The provider-scoped create path must name its project: stop
        // with guidance instead of silently guessing one.
        None => {
            return CreateSwitchOutcome::Blocked {
                reason: format!(
                    "cannot link or switch issue {issue_id}: project scope is unknown; \
                     re-run create with an explicit project scope, or link by hand with \
                     `phasegent issue bind {issue_id}`"
                ),
            };
        }
    };
    if let Err(reason) = super::current_checkout_matches(git, params.explicit_repository) {
        return CreateSwitchOutcome::Skipped { reason };
    }
    let identity = match crate::worktree::repo_identity(wt, params.repo_path) {
        Ok(identity) => identity,
        Err(error) => {
            return CreateSwitchOutcome::Warning {
                reason: format!(
                    "cannot verify directory ownership before switching: {}",
                    error.message
                ),
            };
        }
    };
    // One owner spans every fresh ownership probe and the checkout. The lock
    // is acquired once and never re-entered by the same call.
    let _lock = match crate::worktree::operation_lock::acquire(&identity) {
        Ok(lock) => lock,
        Err(error) => {
            return CreateSwitchOutcome::Warning {
                reason: format!(
                    "another phasegent worktree operation is in progress; leaving the current checkout untouched: {}",
                    error.message
                ),
            };
        }
    };
    // The current branch and repository scope are decided only after the
    // operation lock is held: a cooperating switch may have moved the branch
    // between the early validation and this point, and a stale branch must
    // never become the baseline or the switch gate.
    let current = match crate::git_runner::current_branch(git) {
        Ok(branch) => branch,
        Err(error) if error.kind == "branch" => {
            return CreateSwitchOutcome::Warning {
                reason: format!(
                    "issue {issue_id} linked nowhere: HEAD is detached; switch to a named \
                     branch and run `phasegent issue bind {issue_id}` by hand"
                ),
            };
        }
        Err(error) => {
            return CreateSwitchOutcome::Warning {
                reason: format!("cannot resolve current branch: {}", error.message),
            };
        }
    };
    let repo_key = match resolve_repo_key(read_origin_url(git).as_deref(), &checkout_root(git)) {
        Ok(resolved) => resolved.key,
        Err(error) => {
            return CreateSwitchOutcome::Warning {
                reason: format!("cannot scope branch link: {error}"),
            };
        }
    };
    let storage = match Storage::open() {
        Ok(storage) => storage,
        Err(error) => {
            return CreateSwitchOutcome::Warning {
                reason: format!("cannot record branch link: {error}"),
            };
        }
    };
    if let Err(error) = ensure_schema(&storage.connection) {
        return CreateSwitchOutcome::Warning {
            reason: format!("cannot initialise branch link table: {error}"),
        };
    }
    let base = params
        .base
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("HEAD");
    let Some(task_id) = params.task_id else {
        return CreateSwitchOutcome::Blocked {
            reason: format!(
                "cannot verify task identity; run `phasegent issue bind {issue_id}` manually"
            ),
        };
    };
    let issue = match crate::branch_links::IssueKey::new(
        params.scope_provider,
        project,
        issue_id.to_string(),
    ) {
        Ok(issue) => issue,
        Err(reason) => return CreateSwitchOutcome::Warning { reason },
    };
    let link = crate::branch_links::LinkParams {
        repo_key: &repo_key,
        branch,
        issue: &issue,
        issue_number: issue_id,
        source: "issue-create",
        now: crate::worktree::now_unix_secs().max(1),
    };
    if let Err(reason) = branch_name::check_automatic_link(&storage.connection, &link, task_id) {
        return CreateSwitchOutcome::Blocked { reason };
    }
    let exists = match git.run(&[
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ]) {
        Ok(result) if result.status == 0 => true,
        Ok(result) if result.status == 1 && current != branch => false,
        _ => {
            return CreateSwitchOutcome::Warning {
                reason: format!("cannot verify local branch '{branch}'"),
            };
        }
    };
    let record = |capture: Option<&super::restore::BaselineScope>| {
        if crate::git_runner::current_branch(git).as_deref().ok() != Some(branch)
            || crate::branch_links::resolve_checkout_repo_key(git)? != repo_key
            || crate::worktree::head_rev(wt, params.repo_path)
                .ok()
                .flatten()
                .is_none()
        {
            return Err(format!("cannot verify checkout of '{branch}'"));
        }
        let tx = storage
            .connection
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        branch_name::check_automatic_link(&tx, &link, task_id)?;
        let outcome = crate::branch_links::store::link_with_task(&tx, &link, Some(task_id))?;
        if let Some(scope) = capture
            && outcome == crate::branch_links::store::LinkOutcome::Created
        {
            super::restore::store::confirm_automatic_switch(&tx, scope, branch)?;
        }
        tx.commit().map_err(|e| e.to_string())
    };
    if branch == current {
        return match record(None) {
            Ok(()) => CreateSwitchOutcome::AlreadyCurrent,
            Err(reason) => CreateSwitchOutcome::Warning { reason },
        };
    }
    // Switch gates: every probe is read-only, and any failure to
    // establish safety leaves the checkout untouched.
    let blocked = |detail: &str| CreateSwitchOutcome::Blocked {
        reason: format!(
            "{detail}; leaving '{current}' untouched — isolate with `phasegent worktree acquire --issue {issue_id} --isolate`"
        ),
    };
    match is_clean(wt, params.repo_path) {
        Ok(true) => {}
        Ok(false) => return blocked("checkout is dirty"),
        Err(error) => {
            return blocked(&format!(
                "checkout cleanliness is unknown ({})",
                error.message
            ));
        }
    }
    // Switch only from the detected default branch (cached-only
    // detection, never a network query) or from the explicit base
    // when it names the current branch. Anything else stays put.
    let on_base = params
        .base
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| value == current);
    let default = detect_default_branch(git);
    if !(default.as_deref() == Some(current.as_str()) || on_base) {
        return blocked("current branch is not a verified default or explicit base");
    }
    if let Some(reason) = switch_policy::switch_conflict(
        &storage, &identity, &repo_key, params, issue_id, branch, &current,
    ) {
        return CreateSwitchOutcome::Blocked { reason };
    }
    // The pending baseline must be durable before the checkout runs: without
    // it a later close could not restore this checkout, so a failed capture
    // leaves the verified baseline branch untouched instead of switching.
    let baseline_scope = match super::restore::prepare_pending(&super::restore::CaptureParams {
        storage: &storage,
        worktree: wt,
        repo_path: params.repo_path,
        repo_key: &repo_key,
        provider: params.scope_provider,
        project,
        issue_number: issue_id,
        issue_branch: branch,
        baseline_branch: &current,
        default_branch: default.as_deref(),
    }) {
        super::restore::CaptureOutcome::Pending { scope } => Some(scope),
        super::restore::CaptureOutcome::Skipped { .. } => None,
        super::restore::CaptureOutcome::Failed { reason } => {
            return blocked(&format!("could not record pre-switch baseline ({reason})"));
        }
    };
    let mut args = vec!["switch", "--no-guess", "--no-overwrite-ignore"];
    if exists {
        args.extend(["--", branch]);
    } else {
        args.extend(["-c", branch, "--", base]);
    }
    let outcome = match git.run(&args) {
        Ok(result) if result.status == 0 => match record(baseline_scope.as_ref()) {
            Ok(()) => CreateSwitchOutcome::Switched {
                branch: branch.to_owned(),
                issue_id,
            },
            Err(reason) => CreateSwitchOutcome::Warning {
                reason: format!(
                    "cannot confirm branch link ({reason}); verify checkout and run `phasegent issue bind {issue_id}` manually"
                ),
            },
        },
        Ok(result) => CreateSwitchOutcome::Warning {
            reason: format!(
                "git switch to '{branch}' failed with exit status {}; verify checkout manually",
                result.status
            ),
        },
        Err(error) => CreateSwitchOutcome::Warning {
            reason: format!("git switch to '{branch}' failed: {}", error.message),
        },
    };
    if let Some(scope) = baseline_scope {
        // A failed finalize leaves the row pending, which close-time recovery
        // treats conservatively; it never changes the already-decided outcome.
        let _ = super::restore::finalize_after_checkout(wt, &storage, &scope);
    }
    outcome
}
