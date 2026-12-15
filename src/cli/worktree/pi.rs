use std::path::Path;

use crate::cli::{provider_context::ProviderContext, task_route};
use crate::infra::storage::Storage;
use crate::policy::Role;
use crate::worktree::{self, AcquireOutcome, ProcessWorktreeRunner, git, registry};

pub(crate) fn run() -> i32 {
    let Some(result) = isolate() else {
        eprintln!(
            "Pi isolation refused or incomplete; inspect Git branches, locked worktrees and registry manually before retrying."
        );
        return 1;
    };
    println!(
        "{}",
        serde_json::json!({"path":result.path,"branch":result.branch,"created":true})
    );
    0
}

fn isolate() -> Option<AcquireOutcome> {
    let (cwd, issue, head, session) = authorized(crate::PiOperation::Isolate)?;
    acquire(&cwd, issue, &head, &session)
}

pub(crate) fn verify() -> i32 {
    let result = authorized(crate::PiOperation::Verify)
        .and_then(|(cwd, issue, head, _)| proof(&cwd, issue, &head));
    let Some(result) = result else {
        eprintln!("Pi worktree verification refused.");
        return 1;
    };
    println!("{result}");
    0
}

fn authorized(operation: crate::PiOperation) -> Option<(std::path::PathBuf, u64, String, String)> {
    let mut args = std::env::args_os().skip(2);
    let number = args.next()?.into_string().ok()?;
    let issue = number.parse::<u64>().ok()?;
    let head = args.next()?.into_string().ok()?;
    if args.next().is_some()
        || issue == 0
        || issue > 9_007_199_254_740_991
        || issue.to_string() != number
        || !matches!(head.len(), 40 | 64)
        || !head
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || std::env::vars_os().any(|(name, _)| name.as_encoded_bytes().starts_with(b"GIT_"))
    {
        return None;
    }
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    let session = crate::host_context::authorize_pi(operation, issue, &head, cwd.to_str()?)?;
    Some((cwd, issue, head, session))
}

fn proof(cwd: &Path, issue: u64, head: &str) -> Option<serde_json::Value> {
    use crate::worktree::WorktreeRunner;
    let runner = ProcessWorktreeRunner;
    let identity = worktree::repo_identity(&runner, cwd).ok()?;
    let branch = git::current_branch_for(&runner, cwd).ok()?;
    let suffix = branch.strip_prefix(&format!("phasegent/{issue}-"))?;
    if !cfg!(unix)
        || suffix.len() != 12
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || git::checkout_root(&runner, cwd).ok()? != cwd
    {
        return None;
    }
    let binding =
        task_route::resolve_number_task(Role::Orchestrator, &ProviderContext::default(), issue)
            .ok()??;
    let repo = registry::verified_repo_key(&identity)?;
    let storage = Storage::open_existing_read_only().ok()??;
    let _snapshot = storage.connection.unchecked_transaction().ok()?;
    let record = registry::pi_record(&storage, &identity, cwd)?;
    let [task] = record.tasks.as_slice() else {
        return None;
    };
    if record.branch != branch
        || task.issue != issue
        || task.task_id <= 0
        || binding.task_id() != task.task_id
        || crate::task_identity::binding_for_task_id(&storage, task.task_id).ok()?? != binding
        || binding.key().external_number() != Some(issue)
        || !crate::task_identity::task_repo_membership_exists_on(
            &storage.connection,
            &repo,
            task.task_id,
        )
        .ok()?
    {
        return None;
    }
    let reference = runner.run(&["symbolic-ref", "--quiet", "HEAD"], cwd).ok()?;
    if reference.status != 0 || reference.stdout.trim() != format!("refs/heads/{branch}") {
        return None;
    }
    git::verify_locked_pi(&runner, cwd, &branch, head, &identity).ok()?;
    Some(serde_json::json!({
        "branch": branch,
        "directoryId": record.directory_id,
        "taskId": task.task_id.to_string(),
    }))
}

fn acquire(cwd: &Path, issue: u64, head: &str, session: &str) -> Option<AcquireOutcome> {
    let runner = ProcessWorktreeRunner;
    let identity = worktree::repo_identity(&runner, cwd).ok()?;
    let _lock = worktree::pi_path::acquire(cwd, &identity).ok()?;
    if git::checkout_root(&runner, cwd).ok()? != cwd
        || worktree::repo_identity(&runner, cwd).ok()? != identity
        || git::head_rev(&runner, cwd).ok()?.as_deref() != Some(head)
    {
        return None;
    }
    let binding =
        task_route::resolve_number_task(Role::Orchestrator, &ProviderContext::default(), issue)
            .ok()??;
    if binding.key().external_number() != Some(issue) {
        return None;
    }
    let scope = super::acquire::task_scope(&binding, issue).ok()?;
    let repo = registry::verified_repo_key(&identity)?;
    let storage = Storage::open().ok()?;
    if !crate::task_identity::task_repo_membership_exists_on(
        &storage.connection,
        &repo,
        binding.task_id(),
    )
    .ok()?
    {
        return None;
    }
    registry::ensure_schema(&storage).ok()?;
    worktree::acquire_pi(&runner, &storage, &identity, cwd, &scope, session, head).ok()
}
