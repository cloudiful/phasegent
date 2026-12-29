//! Capture primary-checkout ownership and restore the verified default branch.
//!
//! Issue create writes a pending baseline immediately before its safe
//! automatic checkout. Issue close, after the remote close and guarded
//! to the verified origin default and fast-forward only its matching upstream.
//! Every step is best-effort and conservative: missing evidence, dirty state,
//! another open associated task, another hosted session or a third-party branch change
//! skips the mutation with a bounded warning and never fails the close.

use std::path::{Path, PathBuf};

use crate::branch_links::{read_origin_url, resolve_repo_key};
use crate::git_runner::GitRunner;
use crate::infra::storage::Storage;
use crate::worktree::host::{HostApi, occupants_of_directory};
use crate::worktree::{WorktreeRunner, bounded};

#[path = "restore/git.rs"]
mod git;
#[path = "restore/store.rs"]
pub(crate) mod store;

#[allow(unused_imports)]
pub(crate) use store::{
    BaselineRecord, BaselineScope, CLEAN_EVIDENCE, CheckoutState, InsertOutcome, NewBaseline,
    UpdateState, ensure_schema, insert_pending, mark_restored, read_baseline, set_update_state,
    transition_pending,
};

/// Inputs for [`prepare_pending`], bundled to stay under the argument-count
/// lint. Every value is already established by the caller's switch gates.
pub(crate) struct CaptureParams<'a> {
    pub storage: &'a Storage,
    pub worktree: &'a dyn WorktreeRunner,
    pub repo_path: &'a Path,
    pub repo_key: &'a str,
    pub provider: &'a str,
    pub project: &'a str,
    pub issue_number: u64,
    pub issue_branch: &'a str,
    pub baseline_branch: &'a str,
    pub default_branch: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CaptureOutcome {
    /// The checkout is not a verified primary checkout, so there is no
    /// baseline to capture; the pre-existing switch decision is unchanged.
    Skipped { reason: String },
    /// The pending baseline is durable and the caller may switch.
    Pending { scope: BaselineScope },
    /// No durable evidence could be written, or the baseline inputs are
    /// unusable; the caller must leave the checkout untouched.
    Failed { reason: String },
}

/// Persist a pending baseline for an eligible automatic primary-checkout
/// switch. The caller invokes this immediately before its checkout command.
pub(crate) fn prepare_pending(params: &CaptureParams<'_>) -> CaptureOutcome {
    match crate::worktree::checkout_git_dirs(params.worktree, params.repo_path) {
        Ok((git_dir, common_dir)) if !git_dir.is_empty() && git_dir == common_dir => {}
        Ok(_) => {
            return CaptureOutcome::Skipped {
                reason: "checkout is not the primary checkout".to_owned(),
            };
        }
        Err(error) => {
            return CaptureOutcome::Failed {
                reason: format!(
                    "could not verify the primary checkout: {}",
                    crate::lifecycle::bounded(&error.message)
                ),
            };
        }
    }
    let actual_branch =
        match crate::worktree::git::current_branch_for(params.worktree, params.repo_path) {
            Ok(branch) => branch,
            Err(error) => {
                return CaptureOutcome::Failed {
                    reason: format!(
                        "could not re-read the current branch: {}",
                        crate::lifecycle::bounded(&error.message)
                    ),
                };
            }
        };
    if actual_branch != params.baseline_branch {
        return CaptureOutcome::Failed {
            reason: format!(
                "current branch changed to '{actual_branch}' after the switch gates; \
                 refusing to capture a stale baseline"
            ),
        };
    }
    let baseline_head = match crate::worktree::head_rev(params.worktree, params.repo_path) {
        Ok(Some(head)) => head,
        Ok(None) => {
            return CaptureOutcome::Failed {
                reason: "HEAD is unborn or cannot be resolved".to_owned(),
            };
        }
        Err(error) => {
            return CaptureOutcome::Failed {
                reason: format!(
                    "could not resolve HEAD: {}",
                    crate::lifecycle::bounded(&error.message)
                ),
            };
        }
    };
    let checkout_path = canonical_checkout_path(params.repo_path);
    let scope = match BaselineScope::new(
        params.repo_key,
        params.provider,
        params.project,
        params.issue_number,
        &checkout_path,
    ) {
        Ok(scope) => scope,
        Err(reason) => return CaptureOutcome::Failed { reason },
    };
    if let Err(error) = ensure_schema(&params.storage.connection) {
        return CaptureOutcome::Failed { reason: error };
    }
    let now = crate::worktree::now_unix_secs().max(1);
    let new = NewBaseline {
        scope: &scope,
        issue_branch: params.issue_branch,
        baseline_branch: params.baseline_branch,
        baseline_head: &baseline_head,
        clean_evidence: CLEAN_EVIDENCE,
        default_branch: params.default_branch,
        recorded_at: now,
    };
    match insert_pending(&params.storage.connection, &new) {
        Ok(InsertOutcome::Created(_)) => CaptureOutcome::Pending { scope },
        Ok(InsertOutcome::Preserved(_)) => CaptureOutcome::Failed {
            reason: "existing checkout evidence must be preserved".into(),
        },
        Err(reason) => CaptureOutcome::Failed { reason },
    }
}

/// Classify the branch actually left behind by the checkout command.
///
/// `active` requires the captured issue branch; `aborted` requires both the
/// original branch and commit to be unchanged; every other or unreadable
/// result stays `pending` so close-time recovery can make the final call
/// without a guessed rollback.
pub(crate) fn finalize_after_checkout(
    worktree: &dyn WorktreeRunner,
    storage: &Storage,
    scope: &BaselineScope,
) -> Result<CheckoutState, String> {
    let record = read_baseline(&storage.connection, scope)?
        .ok_or_else(|| "checkout baseline is missing after capture".to_owned())?;
    let checkout_path = Path::new(&record.scope.checkout_path);
    let branch = crate::worktree::git::current_branch_for(worktree, checkout_path).ok();
    let head = crate::worktree::head_rev(worktree, checkout_path)
        .ok()
        .flatten();
    match branch.as_deref() {
        Some(branch) if branch == record.issue_branch => {
            transition_pending(&storage.connection, scope, CheckoutState::Active)?;
            Ok(CheckoutState::Active)
        }
        Some(branch)
            if branch == record.baseline_branch
                && head.as_deref() == Some(record.baseline_head.as_str()) =>
        {
            transition_pending(&storage.connection, scope, CheckoutState::Aborted)?;
            Ok(CheckoutState::Aborted)
        }
        _ => Ok(CheckoutState::Pending),
    }
}

/// A verified main checkout and its repository identity, resolved before the
/// close's worktree cleanup so a removed working directory is never needed
/// again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloseTarget {
    pub identity: String,
    pub main_checkout: PathBuf,
}

/// Resolve the repository's verified main checkout without mutating anything.
/// Resolution failures keep their bounded reason so a recorded baseline can
/// turn them into a visible warning rather than a silent no-op.
pub(crate) fn resolve_close_target(
    worktree: &dyn WorktreeRunner,
    repo_path: &Path,
) -> Result<CloseTarget, String> {
    let identity = crate::worktree::repo_identity(worktree, repo_path).map_err(|error| {
        format!(
            "could not resolve repository identity: {}",
            bounded(&error.message)
        )
    })?;
    let resolver = crate::lifecycle::cleanup::TargetResolver::new(repo_path, &identity);
    let main_checkout = resolver
        .get()
        .resolve()
        .map_err(|reason| format!("no verified main checkout: {reason}"))?
        .to_path_buf();
    let main_checkout = std::fs::canonicalize(&main_checkout).unwrap_or(main_checkout);
    Ok(CloseTarget {
        identity,
        main_checkout,
    })
}

pub(crate) struct CloseRestoreParams<'a> {
    pub storage: &'a Storage,
    pub git: &'a dyn GitRunner,
    pub worktree: &'a dyn WorktreeRunner,
    pub api: &'a dyn HostApi,
    pub target: &'a CloseTarget,
    pub scope: &'a crate::worktree::WorktreeScope,
    pub foreign: &'a dyn crate::worktree::occupancy::ForeignIssueState,
    pub issue_number: u64,
    pub session: Option<&'a str>,
    pub operator: bool,
}

impl CloseRestoreParams<'_> {
    fn checkout(&self) -> git::Checkout<'_> {
        git::Checkout {
            runner: self.worktree,
            path: &self.target.main_checkout,
        }
    }
}

fn warning(issue: u64, what: &str, detail: &str) -> Option<String> {
    Some(format!(
        "issue {issue} closed; {what}: {}. Verify the main checkout manually before continuing",
        bounded(detail)
    ))
}

pub(crate) fn restore_on_close(params: &CloseRestoreParams<'_>) -> Option<String> {
    if let Err(error) = crate::worktree::ensure_schema(params.storage) {
        return warning(
            params.issue_number,
            "could not prepare the directory registry",
            &error,
        );
    }
    if let Err(error) = ensure_schema(&params.storage.connection) {
        return warning(
            params.issue_number,
            "could not prepare the checkout baseline store",
            &error,
        );
    }
    // Restoration checks and the checkout run under the same per-repository
    // operation lock as acquire, switch, cleanup and prune.
    let _lock = match crate::worktree::operation_lock::acquire(&params.target.identity) {
        Ok(lock) => lock,
        Err(error) => {
            return warning(
                params.issue_number,
                "checkout restoration was skipped because another phasegent worktree operation is in progress",
                &error.message,
            );
        }
    };
    let repo_key = match resolve_repo_key(
        read_origin_url(params.git).as_deref(),
        &params.target.main_checkout,
    ) {
        Ok(repo) => repo.key,
        Err(error) => {
            return warning(
                params.issue_number,
                "could not resolve the repository key",
                &error,
            );
        }
    };
    let checkout_path = canonical_checkout_path(&params.target.main_checkout);
    let provider = params.scope.provider();
    let project = params.scope.project();
    let scope = match BaselineScope::new(
        &repo_key,
        provider,
        project,
        params.issue_number,
        &checkout_path,
    ) {
        Ok(scope) => scope,
        Err(reason) => {
            return warning(
                params.issue_number,
                "could not scope the checkout baseline",
                &reason,
            );
        }
    };
    complete(params, &scope).err().and_then(|reason| {
        warning(
            params.issue_number,
            "checkout completion incomplete",
            &reason,
        )
    })
}

fn verify_membership(params: &CloseRestoreParams<'_>, scope: &BaselineScope) -> Result<(), String> {
    let connection = &params.storage.connection;
    let memberships = crate::task_identity::bindings_for_repo_number_with(
        connection,
        &scope.repo_key,
        scope.issue_number,
    )?;
    let mut matching = memberships.iter().filter(|binding| {
        binding.key().provider() == scope.provider && binding.key().project() == scope.project
    });
    let binding = matching.next();
    if scope.issue_number != params.scope.external_id()
        || matching.next().is_some()
        || binding.map(|b| b.task_id()) != params.scope.task_id()
        || binding.map(|b| b.key().instance()) != params.scope.instance()
    {
        return Err("ambiguous or unverified task membership".into());
    }
    Ok(())
}

fn complete(params: &CloseRestoreParams<'_>, scope: &BaselineScope) -> Result<(), String> {
    let connection = &params.storage.connection;
    verify_membership(params, scope)?;
    let check_links = |branch: &str, require_binding: bool| {
        store::verify_branch_links(
            connection,
            scope,
            branch,
            params.scope.task_id(),
            require_binding,
        )
    };
    let record = read_baseline(connection, scope)?;
    if let Some(record) = &record {
        let state = if record.state == CheckoutState::Pending {
            recover_pending(params, record)?
        } else {
            Some(record.state)
        };
        if state != Some(CheckoutState::Active)
            || record.restored_at.is_some() && record.update_state == UpdateState::Updated
        {
            return Ok(());
        }
    }
    let git = params.checkout();
    let current = git.branch()?;
    let captured = record.as_ref().is_some_and(|r| r.issue_branch == current);
    let origin = read_origin_url(params.git).ok_or("cannot verify origin")?;
    let check_origin = || {
        if read_origin_url(params.git).as_ref() != Some(&origin) {
            return Err("origin changed during checkout completion");
        }
        Ok(())
    };
    if record.is_none() {
        let target = git.destination()?;
        if current == target.branch {
            let verify_current = || -> Result<(), String> {
                check_origin()?;
                if crate::worktree::repo_identity(params.worktree, git.path)
                    .map_err(|e| e.message)?
                    != params.target.identity
                {
                    return Err("repository identity changed".into());
                }
                git.clean_idle()?;
                git.tracking(&target)?;
                if git.branch()? != current
                    || git.local(&current)? != target.commit
                    || head_rev(params)?.as_deref() != Some(&target.commit)
                {
                    return Err("main checkout does not match live origin HEAD".into());
                }
                Ok(())
            };
            verify_current()?;
            if git.destination()? != target {
                return Err("origin default changed during verification".into());
            }
            verify_current()?;
            return Ok(());
        }
        check_links(&current, true)
            .map_err(|reason| format!("missing checkout baseline: {reason}"))?;
    }
    main_gates(params, &current)?;
    head_rev(params)?.ok_or("current HEAD is unborn or unresolved")?;
    let target = git.destination()?;
    let branch = &target.branch;
    let switching = current != *branch;
    if switching && record.as_ref().is_some_and(|r| r.restored_at.is_some()) {
        return Err("incomplete update can only retry on the verified default".into());
    }
    if !switching && record.is_none() {
        return Err("missing checkout baseline on default branch".into());
    }
    check_links(&current, switching && !captured)?;
    if switching {
        check_links(branch, false)?;
    }
    let local = git.local(branch)?;
    git.fetch(&target, &local)?;
    if git.destination()? != target {
        return Err("origin default changed during fetch".into());
    }
    if switching {
        main_gates(params, &current)?;
        verify_membership(params, scope)?;
        check_links(&current, !captured)?;
        check_links(branch, false)?;
        if git.local(branch)? != local {
            return Err("local default changed during fetch".into());
        }
        git.tracking(&target)?;
        check_origin()?;
        git.switch(branch)?;
    }
    if git.branch()? != *branch {
        return Err("switch to default could not be verified".into());
    }
    let now = crate::worktree::now_unix_secs().max(1);
    let transaction = connection
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    if record.is_none() {
        let new = NewBaseline {
            scope,
            issue_branch: &current,
            baseline_branch: branch,
            baseline_head: &local,
            clean_evidence: CLEAN_EVIDENCE,
            default_branch: Some(branch),
            recorded_at: now,
        };
        if !matches!(
            insert_pending(&transaction, &new)?,
            InsertOutcome::Created(_)
        ) || !transition_pending(&transaction, scope, CheckoutState::Active)?
        {
            return Err("manual checkout evidence changed".into());
        }
    }
    if !mark_restored(&transaction, scope, UpdateState::Pending, now)? {
        return Err("could not record checkout completion".into());
    }
    transaction.commit().map_err(|e| e.to_string())?;
    main_gates(params, branch)?;
    verify_membership(params, scope)?;
    check_origin()?;
    check_links(branch, false)?;
    git.tracking(&target)?;
    if git.local(branch)? != local || head_rev(params)?.as_deref() != Some(&local) {
        return Err("local default changed before fast-forward".into());
    }
    if local != target.commit {
        git.fast_forward(&target)?;
    }
    main_gates(params, branch)?;
    check_origin()?;
    git.tracking(&target)?;
    if git.local(branch)? != target.commit || head_rev(params)?.as_deref() != Some(&target.commit) {
        return Err("default HEAD does not match fetched upstream".into());
    }
    if !set_update_state(connection, scope, UpdateState::Updated)? {
        return Err("could not record verified upstream".into());
    }
    if record.is_some() {
        retire_automatic_link(params, scope);
    }
    Ok(())
}

fn retire_automatic_link(params: &CloseRestoreParams<'_>, scope: &BaselineScope) {
    let Some(task_id) = params.scope.task_id() else {
        return;
    };
    let Ok(tx) = params.storage.connection.unchecked_transaction() else {
        return;
    };
    let Ok(Some(branch)) = store::automatic_branch(&tx, scope, task_id) else {
        return;
    };
    let Ok(identities) = crate::worktree::registry::repo_identities(params.storage) else {
        return;
    };
    for identity in identities {
        if identity == params.target.identity {
            continue;
        }
        let Some(path) = Path::new(&identity)
            .parent()
            .filter(|path| path.is_absolute())
        else {
            return;
        };
        if crate::worktree::repo_identity(params.worktree, path)
            .ok()
            .as_ref()
            != Some(&identity)
            || !matches!(crate::worktree::registry::verified_repo_key(&identity),
                Some(key) if key != scope.repo_key && !key.starts_with("local:"))
        {
            return;
        }
    }
    if ![None, Some("Bug")]
        .into_iter()
        .any(|tracker| super::branch_name_for_issue(tracker, scope.issue_number) == branch)
        || crate::branch_links::resolve_checkout_repo_key(params.git).as_deref()
            != Ok(scope.repo_key.as_str())
        || verify_membership(params, scope).is_err()
        || store::verify_branch_links(&tx, scope, &branch, Some(task_id), true).is_err()
        || !params.checkout().branch_unused(&branch)
    {
        return;
    }
    let Ok(issue) = crate::branch_links::IssueKey::new(
        &scope.provider,
        &scope.project,
        scope.issue_number.to_string(),
    ) else {
        return;
    };
    if crate::branch_links::store::detach(
        &tx,
        &scope.repo_key,
        &branch,
        &issue,
        "issue-close",
        crate::worktree::now_unix_secs().max(1),
    )
    .is_ok()
    {
        let _ = tx.commit();
    }
}

fn recover_pending(
    params: &CloseRestoreParams<'_>,
    record: &BaselineRecord,
) -> Result<Option<CheckoutState>, String> {
    let branch = current_branch(params)?;
    if branch == record.issue_branch {
        transition_pending(
            &params.storage.connection,
            &record.scope,
            CheckoutState::Active,
        )?;
        return Ok(Some(CheckoutState::Active));
    }
    let head = head_rev(params)?;
    if branch == record.baseline_branch && head.as_deref() == Some(record.baseline_head.as_str()) {
        transition_pending(
            &params.storage.connection,
            &record.scope,
            CheckoutState::Aborted,
        )?;
        return Ok(Some(CheckoutState::Aborted));
    }
    Err(format!(
        "pending baseline does not match the captured issue branch or unchanged baseline \
         (current '{branch}')"
    ))
}

fn main_gates(params: &CloseRestoreParams<'_>, expected_branch: &str) -> Result<(), String> {
    let path = &params.target.main_checkout;
    if crate::worktree::repo_identity(params.worktree, path).map_err(|e| e.message)?
        != params.target.identity
    {
        return Err("repository identity changed".into());
    }
    if let Some(directory) =
        crate::worktree::record_for_path(params.storage, &params.target.identity, path)
            .map_err(|e| e.message)?
    {
        for task in &directory.tasks {
            if Some(task.task_id) != params.scope.task_id()
                && !params.foreign.task_closed(path, task)
            {
                return Err(format!("task {} is not confirmed closed", task.task_id));
            }
        }
        for issue in &directory.legacy_issues {
            if !params.foreign.legacy_closed(path, issue) {
                return Err(format!(
                    "associated issue {} is not confirmed closed",
                    issue.issue
                ));
            }
        }
    }
    params.checkout().clean_idle()?;
    let branch = current_branch(params)?;
    if branch != expected_branch {
        return Err(format!(
            "main checkout is on '{branch}', expected '{expected_branch}'"
        ));
    }
    let session = params
        .session
        .map(str::trim)
        .filter(|session| !session.is_empty())
        .filter(|session| crate::worktree::host::owns_session(session))
        .ok_or_else(|| {
            "close has no OpenCode session identity; occupancy cannot be verified".to_owned()
        })?;
    let occupants = occupants_of_directory(params.api, &params.target.main_checkout)
        .map_err(|error| format!("could not read complete host occupancy: {}", error.message))?;
    if params.operator
        && params
            .api
            .active_sessions()
            .map_err(|error| error.message)?
            .iter()
            .any(|id| id == session)
    {
        return Err(
            "the supplied OpenCode session is running; retry after it becomes idle".to_owned(),
        );
    }
    if let Some(other) = occupants.iter().find(|occupant| occupant.id != session) {
        return Err(format!(
            "OpenCode session '{}' is still hosted in the main checkout",
            other.id
        ));
    }
    Ok(())
}

fn current_branch(params: &CloseRestoreParams<'_>) -> Result<String, String> {
    params.checkout().branch()
}

fn head_rev(params: &CloseRestoreParams<'_>) -> Result<Option<String>, String> {
    crate::worktree::head_rev(params.worktree, &params.target.main_checkout)
        .map_err(|error| bounded(&error.message))
}

fn canonical_checkout_path(path: &Path) -> String {
    let absolute = PathBuf::from(path);
    let absolute = if absolute.is_absolute() {
        absolute
    } else {
        std::env::current_dir()
            .map(|current| current.join(&absolute))
            .unwrap_or(absolute)
    };
    std::fs::canonicalize(&absolute)
        .unwrap_or(absolute)
        .to_string_lossy()
        .into_owned()
}
