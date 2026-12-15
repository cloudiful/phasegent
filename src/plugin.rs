//! Managed OpenCode plugin installation (issue #239 Phase 3).
//!
//! `phasegent plugin install` writes the worktree adapter into the
//! OpenCode plugin directory: `$XDG_CONFIG_HOME/opencode/plugins/`,
//! `<HOME>/.config/opencode/plugins/`, or, on Windows without `HOME`,
//! `<USERPROFILE>/.config/opencode/plugins/` for the default global
//! target, or `.opencode/plugins/` (relative to the current working
//! directory) when `--project` is selected. The installer targets OpenCode
//! only: it never probes other agent hosts. Files are tagged with
//! the `// phasegent:managed` header marker and never clobber
//! foreign files unless the operator passes `--force`, in which
//! case the foreign file is moved to
//! `phasegent-worktree.js.phasegent-orig`.
//!
//! The installed bytes are the checked-in generated dist
//! (`assets/opencode/phasegent-worktree.js`; `// phasegent:managed` on
//! line 1, the `@generated` header on line 2). Its sources of truth are
//! `assets/opencode/src/**` plus the `skills/phasegent/*.md` prompts,
//! and `bun run build:plugin` regenerates it; edit the sources and
//! rebuild, never the dist or an installed copy.
//!
//! The installed adapter is the OpenCode v2 plugin shape
//! `export default { id, setup }` (opencode v2.0.11
//! `packages/core/src/plugin/module.ts`), replacing the v1 workspace
//! adapter that the v2 loader rejects; OpenCode >= 2.0 is required.
//! `setup` registers the issue #440 `tool.execute.before` redirect hook
//! and claims the v2 worktree strategy (`context.worktree.transform`)
//! only when the checkout already carries a phasegent issue binding, so
//! a non-phasegent project keeps the host git strategy. The strategy
//! runs `phasegent worktree acquire --issue N --format json` and falls back
//! to a plain git worktree when acquire fails. The acquired worktree
//! becomes the session directory through `context.session.move`,
//! because the v2 worktree domain has no v1 `target` callback.
//!
//! `setup` also registers the issue #533 surface: no embedded skill and no
//! slash command. The `phasegent` skill is one filesystem directory installed
//! by `phasegent skill install`, so the host's normal skill discovery owns it
//! and the adapter never registers a conflicting embedded copy. Each protocol
//! agent receives only a short routing/safety hint, never a full role document.
//!
//! `PHASEGENT_SESSION_ID` and `PHASEGENT_WORKTREE_NO_DISCOVER=1` are the
//! only hard environment guarantees; the managed shell bridge carries the
//! broker endpoint/token for verified identity (issue #22 P1).
//!
//! Once a session has acquired a worktree, relative file paths and a
//! bare or relative shell `workdir` are redirected into it, while
//! absolute paths and sessions without a worktree pass through
//! untouched. Redirecting never disables the `external_directory`
//! permission check because absolute paths are returned verbatim. No
//! branch or directory is ever deleted by the adapter; deletion stays
//! with `phasegent worktree prune`.
//!
//! This module reuses the `hooks.rs` install pattern (marker check,
//! idempotent update, foreign-file backup, atomic temp+rename) so the
//! Phase 3 surface reads the same as Phase 1 / 2 for an operator
//! already familiar with `phasegent hooks install`.

use std::path::Path;

mod paths;

pub(crate) use paths::resolve_pi_dir;
pub use paths::{resolve_global_dir, resolve_project_dir};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Host {
    OpenCode,
    Pi,
}

impl Host {
    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::OpenCode => PLUGIN_FILENAME,
            Self::Pi => "phasegent.js",
        }
    }

    pub(crate) fn bytes(self) -> &'static [u8] {
        match self {
            Self::OpenCode => embedded_adapter_bytes(),
            Self::Pi => include_bytes!("../assets/pi/phasegent.js"),
        }
    }
}

/// Marker comment embedded at the top of every managed plugin file so
/// later installs can recognise and update their own scripts without
/// touching foreign ones. Mirrors `hooks::MANAGED_MARKER` so the
/// managed-file detection logic stays uniform.
pub const MANAGED_MARKER: &str = "// phasegent:managed";

pub const PLUGIN_FILENAME: &str = "phasegent-worktree.js";

pub const FOREIGN_BACKUP_SUFFIX: &str = ".phasegent-orig";

/// Embedded adapter dist, compiled in via `include_str!` so a rebuilt
/// dist busts the Cargo fingerprint. The file is the checked-in
/// generated artifact at `assets/opencode/phasegent-worktree.js`: its
/// sources are `assets/opencode/src/**` and `skills/phasegent/*.md`,
/// and `bun run build:plugin` regenerates it. The dist also lives on
/// the repo source tree, so the tests can assert against the exact
/// bytes that ship with the binary.
const ADAPTER_JS: &str = include_str!("../assets/opencode/phasegent-worktree.js");

/// The embedded adapter bytes, compared with an installed copy by the
/// freshness check.
pub(crate) fn embedded_adapter_bytes() -> &'static [u8] {
    ADAPTER_JS.as_bytes()
}

/// Outcome of a single-scope install. The CLI executor merges the
/// global + project outcomes into one JSON envelope so the operator
/// sees the full picture even when both scopes install at once.
#[derive(Debug, Default, Clone)]
pub struct InstallOutcome {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub skipped: Vec<String>,
    /// Human-readable notes (e.g. foreign-file backup path).
    pub warnings: Vec<String>,
    /// Structured failures (e.g. filesystem errors during install).
    /// Errors that did not block the other scope still surface here
    /// so the operator can see them in the JSON envelope.
    pub errors: Vec<String>,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct PluginTargetStatus {
    pub path: String,
    pub exists: bool,
    /// True when the file exists AND its bytes contain [`MANAGED_MARKER`].
    pub managed: bool,
    /// File size in bytes; `0` when the file does not exist.
    pub size: u64,
    /// Unix-epoch mtime seconds; `None` when the file does not exist.
    pub mtime: Option<i64>,
}

#[derive(Debug, Default, Clone)]
pub struct UninstallOutcome {
    pub removed: Vec<String>,
    /// Notes (e.g. file was not managed and was refused).
    pub warnings: Vec<String>,
    /// Structured failures (e.g. filesystem errors).
    pub errors: Vec<String>,
}

/// Structured error type. Mirrors `hooks::GitError` so
/// the CLI layer can reuse `structured_error` + `json()` plumbing.
#[derive(Debug)]
pub struct PluginError {
    pub kind: &'static str,
    pub message: String,
}

impl PluginError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "kind": self.kind, "message": self.message })
    }
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for PluginError {}

/// Install into the given directory. Idempotent: a re-run against an
/// already-managed file either reports `skipped` (when the bytes
/// already match) or `updated` (when the embedded dist changed).
/// Foreign files (no marker) are refused unless `force` is true; in
/// the forced case the foreign file is renamed to
/// `<name>.phasegent-orig` before the managed file is written.
pub fn install_at(host: Host, dir: &Path, force: bool) -> Result<InstallOutcome, PluginError> {
    if host == Host::Pi {
        paths::check_pi_dir(dir)?;
    }
    ensure_dir(dir, host)?;
    let filename = host.filename();
    let target = dir.join(filename);
    match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_managed(host, &target, None)?;
            Ok(InstallOutcome {
                installed: vec![target_label(&target)],
                ..InstallOutcome::default()
            })
        }
        Err(error) => Err(PluginError::new(
            "filesystem",
            format!("cannot inspect plugin path {}: {error}", target.display()),
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to manage {}: it is a symlink; remove or repoint it manually, then re-run plugin install",
                        target.display()
                    ),
                ));
            }
            if !meta.is_file() {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to manage {}: it is not a regular file; inspect it manually",
                        target.display()
                    ),
                ));
            }
            let current = read_managed(host, &target).map_err(|error| {
                PluginError::new(
                    "filesystem",
                    format!(
                        "cannot read existing plugin file {}: {error}",
                        target.display()
                    ),
                )
            })?;
            if let Some(current) = current {
                if current.as_slice() == host.bytes() {
                    return Ok(InstallOutcome {
                        skipped: vec![target_label(&target)],
                        ..InstallOutcome::default()
                    });
                }
                write_managed(host, &target, Some(&meta))?;
                return Ok(InstallOutcome {
                    updated: vec![target_label(&target)],
                    ..InstallOutcome::default()
                });
            }
            if !force {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to replace {}: first line is not exactly `{}`; \
                         move it manually, or re-run with --force to rename the existing file to {}{}",
                        target.display(),
                        MANAGED_MARKER,
                        filename,
                        FOREIGN_BACKUP_SUFFIX,
                    ),
                ));
            }
            let backup_path = dir.join(format!("{filename}{FOREIGN_BACKUP_SUFFIX}"));
            if !matches!(backup_path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to displace {}: backup {} already exists; remove it manually, then re-run plugin install",
                        target.display(),
                        backup_path.display()
                    ),
                ));
            }
            std::fs::rename(&target, &backup_path).map_err(|error| {
                PluginError::new(
                    "filesystem",
                    format!(
                        "cannot move existing plugin {} to {}: {error}",
                        target.display(),
                        backup_path.display()
                    ),
                )
            })?;
            write_managed(host, &target, Some(&meta))?;
            Ok(InstallOutcome {
                installed: vec![target_label(&target)],
                warnings: vec![format!(
                    "moved existing plugin to {}; the managed adapter now owns {}",
                    backup_path.display(),
                    target.display()
                )],
                ..InstallOutcome::default()
            })
        }
    }
}

/// Compute the status of the default global slot without touching the
/// filesystem beyond metadata reads. Propagates the resolver error instead of
/// falling back to a relative current-directory target.
pub fn status_global() -> Result<PluginTargetStatus, PluginError> {
    Ok(inspect_target(&resolve_global_dir()?))
}

/// Compute the status of the project slot under `cwd`.
pub fn status_project(cwd: &Path) -> PluginTargetStatus {
    inspect_target(&resolve_project_dir(cwd))
}

/// Remove the managed file at `dir` only when it exists AND contains
/// the marker. Foreign files are refused with a structured conflict
/// error. Used by `plugin uninstall`.
pub fn uninstall_at(host: Host, dir: &Path) -> Result<UninstallOutcome, PluginError> {
    if host == Host::Pi {
        paths::check_pi_dir(dir)?;
    }
    let target = dir.join(host.filename());
    match std::fs::symlink_metadata(&target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(UninstallOutcome {
            warnings: vec![format!(
                "{} was not present; nothing to remove",
                target.display()
            )],
            ..UninstallOutcome::default()
        }),
        Err(error) => Err(PluginError::new(
            "filesystem",
            format!("cannot inspect plugin path {}: {error}", target.display()),
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to remove {}: it is a symlink; remove or repoint it manually",
                        target.display()
                    ),
                ));
            }
            if !meta.is_file() {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to remove {}: not a regular file",
                        target.display()
                    ),
                ));
            }
            let current = read_managed(host, &target).map_err(|error| {
                PluginError::new(
                    "filesystem",
                    format!("cannot read plugin file {}: {error}", target.display()),
                )
            })?;
            if current.is_none() {
                return Err(PluginError::new(
                    "conflict",
                    format!(
                        "refusing to remove {}: first line is not exactly `{}`; remove it manually",
                        target.display(),
                        MANAGED_MARKER
                    ),
                ));
            }
            std::fs::remove_file(&target).map_err(|error| {
                PluginError::new(
                    "filesystem",
                    format!("cannot remove plugin file {}: {error}", target.display()),
                )
            })?;
            Ok(UninstallOutcome {
                removed: vec![target_label(&target)],
                ..UninstallOutcome::default()
            })
        }
    }
}

fn ensure_dir(dir: &Path, host: Host) -> Result<(), PluginError> {
    if host == Host::Pi {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(dir).map_err(|error| {
            PluginError::new(
                "filesystem",
                format!("cannot create Pi directory {}: {error}", dir.display()),
            )
        })?;
        return paths::check_pi_dir(dir);
    }
    let existed = match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => true,
        Ok(_) => {
            return Err(PluginError::new(
                "conflict",
                format!(
                    "refusing to manage plugin directory {}: it is not a directory",
                    dir.display()
                ),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(PluginError::new(
                "filesystem",
                format!("cannot inspect plugin directory {}: {error}", dir.display()),
            ));
        }
    };
    if existed {
        // A pre-existing directory keeps its mode: a private plugin root must
        // not be widened by an install or a refusal.
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|error| {
        PluginError::new(
            "filesystem",
            format!("cannot create plugin directory {}: {error}", dir.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).map_err(|error| {
            PluginError::new(
                "filesystem",
                format!(
                    "cannot set plugin directory mode {}: {error}",
                    dir.display()
                ),
            )
        })?;
    }
    Ok(())
}

/// Writes via a sibling temp file plus rename so readers never
/// observe a partially written plugin file. Mirrors the atomic
/// write helper in `hooks.rs` so the install contract stays uniform.
fn write_managed(
    host: Host,
    path: &Path,
    _previous: Option<&std::fs::Metadata>,
) -> Result<(), PluginError> {
    use std::io::Write;
    let filename = host.filename();
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let temp = dir.join(format!(
        ".{filename}.phasegent-{}-{unique}.tmp",
        std::process::id(),
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(_previous.map_or(0o600, |meta| meta.permissions().mode() & 0o600));
    }
    let mut file = options.open(&temp).map_err(|error| {
        PluginError::new(
            "filesystem",
            format!("cannot create {}: {error}", temp.display()),
        )
    })?;
    let replace = || -> std::io::Result<()> {
        file.write_all(host.bytes())?;
        #[cfg(unix)]
        if host == Host::OpenCode {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        }
        drop(file);
        std::fs::rename(&temp, path)
    };
    replace().map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        PluginError::new(
            "filesystem",
            format!("cannot replace {}: {error}", path.display()),
        )
    })?;
    Ok(())
}

/// Inspect the managed file inside one plugin directory without writing.
/// `pub(crate)` so `plugin status --path DIR` reports an explicit target
/// through the same inspection primitive as the scoped slots.
pub(crate) fn inspect_target(dir: &Path) -> PluginTargetStatus {
    inspect_host(Host::OpenCode, dir)
}

pub(crate) fn inspect_host(host: Host, dir: &Path) -> PluginTargetStatus {
    let path = dir.join(host.filename());
    let label = path.to_string_lossy().to_string();
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            let managed = matches!(read_managed(host, &path), Ok(Some(_)));
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs() as i64);
            PluginTargetStatus {
                path: label,
                exists: true,
                managed,
                size: meta.len(),
                mtime,
            }
        }
        Ok(_) => PluginTargetStatus {
            path: label,
            exists: false,
            managed: false,
            size: 0,
            mtime: None,
        },
        Err(_) => PluginTargetStatus {
            path: label,
            exists: false,
            managed: false,
            size: 0,
            mtime: None,
        },
    }
}

/// The marker bytes at the head of a managed plugin file.
pub(crate) fn managed_marker_bytes() -> &'static [u8] {
    MANAGED_MARKER.as_bytes()
}

/// Whether the head of a file is exactly the managed marker.
///
/// Ownership is decided on the marker bytes alone, so a foreign body is never
/// read past its marker.
pub(crate) fn owns_managed_copy(head: &[u8], marker: &[u8]) -> bool {
    matches!(head.strip_prefix(marker), Some(b"" | b"\n" | b"\r\n"))
}

pub(crate) fn read_managed(host: Host, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let marker = managed_marker_bytes();
    let mut bytes = Vec::new();
    file.by_ref()
        .take((marker.len() + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.strip_prefix(marker) == Some(b"\r") {
        file.by_ref().take(1).read_to_end(&mut bytes)?;
    }
    if !owns_managed_copy(&bytes, marker) {
        return Ok(None);
    }
    let remaining = host.bytes().len() + 1 - bytes.len();
    file.take(remaining as u64).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn target_label(path: &Path) -> String {
    path.to_string_lossy().to_string()
}
