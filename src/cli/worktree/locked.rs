use crate::cli::provider_context::ProviderContext;
use crate::infra::storage::Storage;
use crate::worktree::{
    self, AcquireOutcome, ProcessWorktreeRunner,
    git::{self, LockedHost},
    registry,
};
use std::path::Path;

pub(super) fn handoff(context: &ProviderContext, issue: u64, head: &str, label: &str) -> i32 {
    let result = (|| {
        if !cfg!(unix)
            || context.provider.is_some()
            || context.api_base.is_some()
            || context.repository.is_some()
            || context.project_id.is_some()
            || context.close_status_id.is_some()
            || std::env::vars_os().any(|(name, _)| name.as_encoded_bytes().starts_with(b"GIT_"))
        {
            return None;
        }
        let cwd = std::env::current_dir().ok()?;
        if cwd.canonicalize().ok()? != cwd || cwd.to_str()?.chars().any(char::is_control) {
            return None;
        }
        acquire(
            &cwd,
            issue,
            head,
            &format!("claude-op/{label}"),
            LockedHost::Claude,
        )
    })();
    let Some(result) = result else {
        eprintln!(
            "Handoff refused or incomplete; inspect Git branches, locked worktrees and registry manually before retrying."
        );
        return 1;
    };
    println!(
        "{}",
        serde_json::json!({
            "host":"claude", "issue":issue, "head":head, "branch":result.branch,
            "path":result.path, "directory_id":result.directory_id,
            "created":result.created, "locked":true,
            "launch_argv":["claude", "--permission-mode", "default", "--strict-mcp-config",
                "--disable-slash-commands", "--tools", "Read,Glob,Grep,Edit",
                "--disallowedTools", "mcp__*"]
        })
    );
    0
}

pub(super) fn acquire(
    cwd: &Path,
    issue: u64,
    head: &str,
    session: &str,
    host: LockedHost,
) -> Option<AcquireOutcome> {
    let runner = ProcessWorktreeRunner;
    let identity = worktree::repo_identity(&runner, cwd).ok()?;
    let _lock = worktree::pi_path::acquire(cwd, &identity).ok()?;
    if git::checkout_root(&runner, cwd).ok()? != cwd
        || worktree::repo_identity(&runner, cwd).ok()? != identity
        || git::head_rev(&runner, cwd).ok()?.as_deref() != Some(head)
    {
        return None;
    }
    let repo = registry::verified_repo_key(&identity)?;
    let binding = match host {
        LockedHost::Pi => super::pi::pi_binding(issue)?,
        LockedHost::Claude => {
            let storage = Storage::open_existing_read_only().ok()??;
            let [binding]: [_; 1] =
                crate::task_identity::bindings_for_repo_number(&storage, &repo, issue)
                    .ok()?
                    .try_into()
                    .ok()?;
            if binding.key().external_number() != Some(issue) {
                return None;
            }
            binding
        }
    };
    let scope = super::acquire::task_scope(&binding, issue).ok()?;
    let storage = Storage::open().ok()?;
    super::pi::require_membership(&storage, &repo, &binding)?;
    registry::ensure_schema(&storage).ok()?;
    worktree::acquire_locked(
        (host, head),
        &runner,
        &storage,
        &identity,
        cwd,
        &scope,
        session,
    )
    .ok()
}
