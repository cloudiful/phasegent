//! Thin `git` wrappers. The functions take
//! a [`WorktreeRunner`] (testable via `FakeWorktreeRunner`) and a
//! per-call working directory, and return structured
//! [`WorktreeError`] values on non-zero exits. Phase 1 only uses
//! `worktree_add` / `worktree_remove` from tests with temp repos; the
//! production call site for prune is Phase 2.

use std::path::{Path, PathBuf};

use crate::worktree::{WorktreeError, WorktreeListEntry, WorktreeRunner, bounded};

/// `git worktree add <path> -b <branch> HEAD` wrapper. The new
/// branch and the new worktree directory are created from the
/// current `HEAD` of `repo_path`. Failure exits are surfaced as
/// structured errors; stdout is sanitised.
#[allow(dead_code)]
pub fn worktree_add(
    runner: &dyn WorktreeRunner,
    repo_path: &Path,
    target: &Path,
    branch: &str,
) -> Result<(), WorktreeError> {
    worktree_add_from(runner, repo_path, target, branch, "HEAD")
}

/// `git worktree add <path> -b <branch> <base>` wrapper. `base` is any
/// revision Git resolves to a commit (a branch, tag, sha, or
/// `origin/main`); the caller validates it before this runs so a bad
/// ref never reaches `git worktree add`.
#[allow(dead_code)]
pub fn worktree_add_from(
    runner: &dyn WorktreeRunner,
    repo_path: &Path,
    target: &Path,
    branch: &str,
    base: &str,
) -> Result<(), WorktreeError> {
    let target_str = target.to_string_lossy();
    let output = runner.run(
        &["worktree", "add", &target_str, "-b", branch, base],
        repo_path,
    )?;
    if output.status != 0 {
        return Err(WorktreeError::new(
            "git",
            format!("git worktree add failed with exit status {}", output.status),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum LockedHost {
    Pi,
    Claude,
}
impl LockedHost {
    fn reason(self) -> &'static str {
        match self {
            Self::Pi => "phasegent-pi",
            Self::Claude => "phasegent-claude",
        }
    }
}

pub(super) fn add_locked(
    host: LockedHost,
    runner: &dyn WorktreeRunner,
    source: &Path,
    target: &Path,
    branch: &str,
    head: &str,
    identity: &str,
) -> Result<(), WorktreeError> {
    let failed = || WorktreeError::new("git", "locked worktree creation could not be verified");
    let path = target.to_str().ok_or_else(failed)?;
    if head_rev(runner, source)?.as_deref() != Some(head)
        || runner
            .run(
                &[
                    "worktree",
                    "add",
                    "--lock",
                    "--reason",
                    host.reason(),
                    "-b",
                    branch,
                    path,
                    head,
                ],
                source,
            )?
            .status
            != 0
    {
        return Err(failed());
    }
    verify_locked(host, runner, target, branch, head, identity)
}

fn host_lock(host: LockedHost, lock: &Path) -> Option<()> {
    use std::io::Read;
    let metadata = lock.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 32 {
        return None;
    }
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options.open(lock).ok()?;
    let mut reason = Vec::new();
    (&file).take(33).read_to_end(&mut reason).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let pinned = file.metadata().ok()?;
        let current = lock.symlink_metadata().ok()?;
        for entry in [&metadata, &pinned, &current] {
            if entry.nlink() != 1 || entry.dev() != pinned.dev() || entry.ino() != pinned.ino() {
                return None;
            }
        }
    }
    (reason.strip_suffix(b"\n").unwrap_or(&reason) == host.reason().as_bytes()).then_some(())
}

pub(crate) fn verify_locked(
    host: LockedHost,
    runner: &dyn WorktreeRunner,
    target: &Path,
    branch: &str,
    head: &str,
    identity: &str,
) -> Result<(), WorktreeError> {
    let failed = || WorktreeError::new("git", "locked worktree verification failed");
    let (dir, common) = checkout_git_dirs(runner, target)?;
    if common != identity
        || Path::new(&dir).parent() != Some(Path::new(identity).join("worktrees").as_path())
    {
        return Err(failed());
    }
    let backlink = Path::new(&dir).join("gitdir");
    let metadata = backlink.symlink_metadata().map_err(|_| failed())?;
    if !metadata.is_file() || metadata.len() > 8192 {
        return Err(failed());
    }
    use std::io::Read;
    let mut raw = String::new();
    std::fs::File::open(backlink)
        .map_err(|_| failed())?
        .take(8193)
        .read_to_string(&mut raw)
        .map_err(|_| failed())?;
    if raw.len() > 8192
        || Path::new(&dir)
            .join(path_line(&raw)?)
            .canonicalize()
            .map_err(|_| failed())?
            != target.join(".git")
        || host_lock(host, &Path::new(&dir).join("locked")).is_none()
        || checkout_root(runner, target)? != target
        || head_rev(runner, target)?.as_deref() != Some(head)
        || current_branch_for(runner, target)? != branch
    {
        return Err(failed());
    }
    Ok(())
}

/// True when `reference` resolves to a commit in `repo_path`.
///
/// `git rev-parse --verify --quiet <ref>^{commit}` is a network-free,
/// read-only probe used before `worktree add` so an explicit `--base`
/// that does not exist fails without creating a branch, a worktree
/// directory, or a registry entry.
pub fn ref_resolves_to_commit(
    runner: &dyn WorktreeRunner,
    repo_path: &Path,
    reference: &str,
) -> Result<bool, WorktreeError> {
    let spec = format!("{reference}^{{commit}}");
    let output = runner.run(&["rev-parse", "--verify", "--quiet", &spec], repo_path)?;
    Ok(output.status == 0)
}

/// Parse one machine path answer: strip at most one trailing line ending and
/// preserve every other byte, including leading or trailing spaces. An empty or
/// multi-line answer is malformed and fails closed.
pub(crate) fn path_line(raw: &str) -> Result<&str, WorktreeError> {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    // On Windows the text line ending is CRLF. On Unix a trailing CR is a
    // legal final filename byte and must stay part of the path.
    #[cfg(windows)]
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() {
        return Err(WorktreeError::new("git", "git returned an empty path"));
    }
    if line.contains('\n') {
        return Err(WorktreeError::new(
            "git",
            "git returned a malformed multi-line path",
        ));
    }
    #[cfg(windows)]
    if line.contains('\r') {
        return Err(WorktreeError::new("git", "git returned a malformed path"));
    }
    Ok(line)
}

/// Resolve the root of the work tree that contains `path` through
/// `git rev-parse --show-toplevel`. A failing, empty, relative, or
/// unresolvable answer is an error: callers that key a registry row or a
/// safety decision on the path must fail closed rather than guess a directory.
pub fn checkout_root(runner: &dyn WorktreeRunner, path: &Path) -> Result<PathBuf, WorktreeError> {
    let output = runner.run_path(&["rev-parse", "--show-toplevel"], path)?;
    if output.status != 0 {
        return Err(WorktreeError::new(
            "git",
            format!(
                "git rev-parse --show-toplevel failed with exit status {}",
                output.status
            ),
        ));
    }
    let raw = path_line(&output.stdout)?;
    let root = PathBuf::from(raw);
    if !root.is_absolute() {
        return Err(WorktreeError::new(
            "git",
            "git rev-parse --show-toplevel returned a relative path",
        ));
    }
    root.canonicalize().map_err(|error| {
        WorktreeError::new(
            "git",
            format!("git rev-parse --show-toplevel returned an unresolvable path: {error}"),
        )
    })
}

/// True when `path` is inside a Git work tree. A non-repository or an
/// unreadable path is `Ok(false)` rather than an error so a read-only
/// probe can report "not a Git worktree" structurally.
pub fn is_inside_work_tree(
    runner: &dyn WorktreeRunner,
    path: &Path,
) -> Result<bool, WorktreeError> {
    let output = runner.run(&["rev-parse", "--is-inside-work-tree"], path)?;
    if output.status != 0 {
        return Ok(false);
    }
    Ok(output.stdout.trim() == "true")
}

/// Resolve `HEAD` to its commit sha, or `None` on an unborn branch (a
/// fresh repository with no commit) or any failure. Read-only.
pub fn head_rev(runner: &dyn WorktreeRunner, path: &Path) -> Result<Option<String>, WorktreeError> {
    let output = runner.run(&["rev-parse", "--verify", "--quiet", "HEAD"], path)?;
    if output.status != 0 {
        return Ok(None);
    }
    let trimmed = output.stdout.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(bounded(trimmed)))
    }
}

/// `--git-dir` and `--git-common-dir` for `path`, each resolved to an
/// absolute path. For the main checkout the two are equal; a linked
/// worktree has a per-worktree `--git-dir` under the common dir, which
/// is how a read-only probe distinguishes the main checkout.
pub fn checkout_git_dirs(
    runner: &dyn WorktreeRunner,
    path: &Path,
) -> Result<(String, String), WorktreeError> {
    let git_dir = runner.run_path(&["rev-parse", "--git-dir"], path)?;
    let common = runner.run_path(&["rev-parse", "--git-common-dir"], path)?;
    if git_dir.status != 0 || common.status != 0 {
        return Err(WorktreeError::new(
            "git",
            "git rev-parse --git-dir/--git-common-dir failed",
        ));
    }
    Ok((
        absolute_git_dir(path, path_line(&git_dir.stdout)?)?,
        absolute_git_dir(path, path_line(&common.stdout)?)?,
    ))
}

/// Resolve a `git rev-parse --git-dir` style value against `base` and
/// canonicalise it so `.` and its absolute form compare equal. A failed
/// canonicalisation is an error: these paths decide safety, so a missing or
/// unresolvable answer must never be treated as a linked worktree.
fn absolute_git_dir(base: &Path, raw: &str) -> Result<String, WorktreeError> {
    if raw.is_empty() {
        return Err(WorktreeError::new("git", "git returned an empty path"));
    }
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base.join(candidate)
    };
    let canonical = resolved.canonicalize().map_err(|error| {
        WorktreeError::new(
            "git",
            format!("could not canonicalise a Git metadata path: {error}"),
        )
    })?;
    Ok(canonical.to_string_lossy().into_owned())
}

/// `git worktree remove <path>` wrapper. The `git` invocation is run
/// from `repo_root` (the canonical repo working directory) so the
/// command is robust against a missing or already-removed target —
/// `git worktree remove` resolves the worktree by path relative to
/// the repository's metadata, and Phase 2 prune also passes the
/// resolved repo root as `repo_root` for the same reason. Phase 1
/// used `target` as the workdir; the Phase 2 P3 fix takes the repo
/// root instead.
#[allow(dead_code)]
pub fn worktree_remove(
    runner: &dyn WorktreeRunner,
    repo_root: &Path,
    target: &Path,
) -> Result<(), WorktreeError> {
    super::cache::guard_clean_cache(target)
        .map_err(|reason| WorktreeError::new("state", reason))?;
    let target_str = target.to_string_lossy();
    let output = runner.run(&["worktree", "remove", &target_str], repo_root)?;
    if output.status != 0 {
        return Err(WorktreeError::new(
            "git",
            format!(
                "git worktree remove failed with exit status {}",
                output.status
            ),
        ));
    }
    Ok(())
}

/// Dirty probe used by the Phase 2 prune gate. Empty `git status
/// --porcelain` output is `Ok(true)` (clean); any line means
/// `Ok(false)`. Git errors are returned as `WorktreeError` so the
/// caller can decide whether dirty / unknown should block prune.
#[allow(dead_code)]
pub fn is_clean(runner: &dyn WorktreeRunner, worktree_path: &Path) -> Result<bool, WorktreeError> {
    Ok(porcelain(runner, worktree_path)?.trim().is_empty())
}

pub(crate) fn porcelain(
    runner: &dyn WorktreeRunner,
    worktree_path: &Path,
) -> Result<String, WorktreeError> {
    let output = runner.run(&["status", "--porcelain"], worktree_path)?;
    if output.status != 0 {
        return Err(WorktreeError::new(
            "git",
            format!("git status failed with exit status {}", output.status),
        ));
    }
    Ok(output.stdout)
}

/// `git symbolic-ref --quiet --short HEAD` wrapper used by the
/// `no_conflict` acquire path. Detached HEAD is reported as a
/// structured `branch` error so the caller can either check out a
/// named branch or treat it as a Phase 2 follow-up.
pub fn current_branch_for(
    runner: &dyn WorktreeRunner,
    repo_path: &Path,
) -> Result<String, WorktreeError> {
    let output = runner.run(&["symbolic-ref", "--quiet", "--short", "HEAD"], repo_path)?;
    if output.status != 0 {
        return Err(WorktreeError::new(
            "branch",
            "HEAD is detached; pick a named branch before acquire",
        ));
    }
    let trimmed = output.stdout.trim().to_string();
    if trimmed.is_empty() {
        return Err(WorktreeError::new(
            "branch",
            "HEAD is detached; pick a named branch before acquire",
        ));
    }
    Ok(bounded(&trimmed))
}

/// Parse `git worktree list --porcelain` output into a flat list of
/// entries. The parser is tolerant of extra fields so future Git
/// versions can add columns without breaking the module.
#[allow(dead_code)]
pub fn parse_worktree_list(raw: &str) -> Vec<WorktreeListEntry> {
    let mut entries: Vec<WorktreeListEntry> = Vec::new();
    let mut current: Option<WorktreeListEntry> = None;
    for raw_line in raw.split('\n') {
        #[cfg(windows)]
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line = raw_line;
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let key = parts.next().unwrap_or("");
        let value = parts.next().unwrap_or("");
        match key {
            "worktree" => {
                if let Some(entry) = current.take() {
                    entries.push(entry);
                }
                current = Some(WorktreeListEntry {
                    worktree: value.to_owned(),
                    head: None,
                    branch: None,
                });
            }
            "HEAD" => {
                if let Some(entry) = current.as_mut() {
                    entry.head = Some(value.to_owned());
                }
            }
            "branch" => {
                if let Some(entry) = current.as_mut() {
                    entry.branch = Some(value.to_owned());
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    entries
}
