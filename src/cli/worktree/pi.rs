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
    let session = crate::host_context::authorize_isolation(issue, &head, cwd.to_str()?)?;
    acquire(&cwd, issue, &head, &session)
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
