use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

use super::{WorktreeError, naming, operation_lock};

fn unsafe_path() -> WorktreeError {
    WorktreeError::new("storage", "cannot verify private worktree cache")
}

fn entry(path: &Path) -> Result<Option<Metadata>, WorktreeError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(unsafe_path()),
    }
}

#[cfg(unix)]
fn private(metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    unsafe extern "C" {
        safe fn geteuid() -> u32;
    }
    metadata.uid() == geteuid()
        && if metadata.is_dir() {
            metadata.mode() & 0o7777 == 0o700
        } else {
            metadata.is_file()
                && metadata.nlink() == 1
                && metadata.len() == 0
                && matches!(metadata.mode() & 0o7777, 0o600 | 0o640 | 0o644)
        }
}

#[cfg(not(unix))]
fn private(_: &Metadata) -> bool {
    false
}

struct Paths {
    root: PathBuf,
    lock: PathBuf,
}

fn preflight(source: &Path, identity: &str) -> Result<Paths, WorktreeError> {
    let base = naming::cache_base_dir().ok_or_else(unsafe_path)?;
    let worktrees = base.join("worktrees");
    let root = worktrees.join(naming::compute_fingerprint(identity));
    let lock = operation_lock::lock_path(identity)?;
    if !cfg!(unix)
        || !base.is_absolute()
        || base.to_str().is_none()
        || std::env::var_os("PHASEGENT_WORKTREE_CACHE_DIR")
            .is_some_and(|raw| raw != base.as_os_str())
        || base.components().collect::<PathBuf>().as_os_str() != base.as_os_str()
        || root.starts_with(source)
        || root.starts_with(identity)
        || lock.parent() != Some(&worktrees)
    {
        return Err(unsafe_path());
    }
    let mut path = PathBuf::new();
    for component in root.components() {
        if matches!(component, std::path::Component::ParentDir)
            || component.as_os_str().eq_ignore_ascii_case(".git")
        {
            return Err(unsafe_path());
        }
        path.push(component);
        if let Some(metadata) = entry(&path)?
            && (!metadata.is_dir()
                || path.canonicalize().ok().as_ref() != Some(&path)
                || entry(&path.join(".git"))?.is_some()
                || entry(&path.join("HEAD"))?.is_some()
                || (path == worktrees || path == root) && !private(&metadata))
        {
            return Err(unsafe_path());
        }
    }
    if let Some(metadata) = entry(&lock)?
        && (!metadata.is_file() || !private(&metadata))
    {
        return Err(unsafe_path());
    }
    Ok(Paths { root, lock })
}

fn create(path: &Path) -> Result<(), WorktreeError> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(path)
        .map_err(|_| unsafe_path())
}

pub(crate) fn acquire(
    source: &Path,
    identity: &str,
) -> Result<operation_lock::OperationLock, WorktreeError> {
    let paths = preflight(source, identity)?;
    create(paths.lock.parent().ok_or_else(unsafe_path)?)?;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = operation_lock::open_lock(paths.lock, options)?;
    preflight(source, identity)?;
    Ok(lock)
}

pub(super) fn cache_root(source: &Path, identity: &str) -> Result<PathBuf, WorktreeError> {
    let paths = preflight(source, identity)?;
    create(&paths.root)?;
    Ok(preflight(source, identity)?.root)
}
