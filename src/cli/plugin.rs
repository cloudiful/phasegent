//! Executor for the `plugin` command group (issue #239 Phase 3; issue #22 P2
//! scope cleanup).
//!
//! Subcommand routing is mirror-shaped with the hooks install surface: no
//! role is required, no provider is touched, no network is involved. The
//! executor funnels the subcommands through the same `install_at` /
//! `uninstall_at` helpers in [`crate::plugin`] so the CLI layer stays purely
//! presentational.
//!
//! The default target is the global plugin directory. `--project` selects the
//! project directory, and `--path DIR` replaces the project selector with one
//! explicit plugin directory. `--global` was removed.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::command::PluginCommand;
use crate::plugin::{
    Host, InstallOutcome, PluginError, PluginTargetStatus, UninstallOutcome, inspect_host,
    install_at, resolve_global_dir, resolve_pi_dir, resolve_project_dir, status_global,
    status_project, uninstall_at,
};

/// JSON envelope returned by `plugin install`. `target_path` names the selected
/// plugin file; the scope-specific path fields are retained for compatibility.
#[derive(Debug, Serialize)]
pub struct InstallEnvelope {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
}

impl InstallEnvelope {
    fn filled(outcome: &InstallOutcome) -> Self {
        Self {
            installed: outcome.installed.clone(),
            updated: outcome.updated.clone(),
            skipped: outcome.skipped.clone(),
            warnings: outcome.warnings.clone(),
            errors: outcome.errors.clone(),
            global_path: None,
            project_path: None,
            target_path: None,
        }
    }

    fn with_global(mut self, path: &Path) -> Self {
        self.global_path = Some(path.to_string_lossy().to_string());
        self
    }

    fn with_project(mut self, path: &Path) -> Self {
        self.project_path = Some(path.to_string_lossy().to_string());
        self
    }

    fn with_target(mut self, path: &Path) -> Self {
        self.target_path = Some(path.to_string_lossy().to_string());
        self
    }
}

#[derive(Debug, Serialize)]
pub struct UninstallEnvelope {
    pub removed: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
}

impl UninstallEnvelope {
    fn filled(outcome: &UninstallOutcome) -> Self {
        Self {
            removed: outcome.removed.clone(),
            warnings: outcome.warnings.clone(),
            errors: outcome.errors.clone(),
            global_path: None,
            project_path: None,
            target_path: None,
        }
    }

    fn with_global(mut self, path: &Path) -> Self {
        self.global_path = Some(path.to_string_lossy().to_string());
        self
    }

    fn with_project(mut self, path: &Path) -> Self {
        self.project_path = Some(path.to_string_lossy().to_string());
        self
    }

    fn with_target(mut self, path: &Path) -> Self {
        self.target_path = Some(path.to_string_lossy().to_string());
        self
    }
}

/// JSON envelope returned by `plugin status`. Exactly one slot is set: the
/// global target by default, the project target with `--project`, or the
/// explicit `target` with `--path`. The inner `PluginTargetStatus` shape is
/// stable: `{path, exists, managed, size, mtime}`.
#[derive(Debug, Serialize)]
pub struct StatusEnvelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global: Option<PluginTargetStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<PluginTargetStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<PluginTargetStatus>,
}

pub(crate) fn execute_plugin(command: PluginCommand) -> i32 {
    match command {
        PluginCommand::Install {
            project,
            force,
            path,
        } => execute_install(Host::OpenCode, project, force, path),
        PluginCommand::Status { project, path } => execute_status(Host::OpenCode, project, path),
        PluginCommand::Uninstall { project, path } => {
            execute_uninstall(Host::OpenCode, project, path)
        }
        PluginCommand::PiInstall { force, path } => execute_install(Host::Pi, false, force, path),
        PluginCommand::PiStatus { path } => execute_status(Host::Pi, false, path),
        PluginCommand::PiUninstall { path } => execute_uninstall(Host::Pi, false, path),
    }
}

fn execute_install(host: Host, project: bool, force: bool, path: Option<String>) -> i32 {
    if let Some(dir) = path {
        return install_explicit(host, Path::new(&dir), force);
    }
    let dir = match selected_dir(host, project) {
        Ok(dir) => dir,
        Err(error) => return super::structured_error(error.json(), 1),
    };
    let envelope = install_envelope(host, &dir, force);
    let envelope = if project {
        envelope.with_project(&dir.join(host.filename()))
    } else {
        envelope.with_global(&dir.join(host.filename()))
    };
    super::print_json(&envelope)
}

/// `plugin install --path DIR`: one explicit directory, no project selector.
fn install_explicit(host: Host, dir: &Path, force: bool) -> i32 {
    let target = dir.join(host.filename());
    super::print_json(&install_envelope(host, dir, force).with_target(&target))
}

fn install_envelope(host: Host, dir: &Path, force: bool) -> InstallEnvelope {
    match install_at(host, dir, force) {
        Ok(outcome) => InstallEnvelope::filled(&outcome),
        Err(error) => {
            let mut envelope = InstallEnvelope::filled(&InstallOutcome::default());
            envelope.errors.push(error.to_string());
            envelope
        }
    }
}

fn execute_status(host: Host, project: bool, path: Option<String>) -> i32 {
    if let Some(dir) = path {
        return super::print_json(&StatusEnvelope {
            global: None,
            project: None,
            target: Some(inspect_host(host, Path::new(&dir))),
        });
    }
    if project {
        let cwd = current_dir();
        return super::print_json(&StatusEnvelope {
            global: None,
            project: Some(status_project(&cwd)),
            target: None,
        });
    }
    let status = match host {
        Host::Pi => resolve_pi_dir().map(|dir| inspect_host(host, &dir)),
        Host::OpenCode => status_global(),
    };
    match status {
        Ok(status) => super::print_json(&StatusEnvelope {
            global: Some(status),
            project: None,
            target: None,
        }),
        Err(error) => super::structured_error(error.json(), 1),
    }
}

fn execute_uninstall(host: Host, project: bool, path: Option<String>) -> i32 {
    if let Some(dir) = path {
        return uninstall_explicit(host, Path::new(&dir));
    }
    let dir = match selected_dir(host, project) {
        Ok(dir) => dir,
        Err(error) => return super::structured_error(error.json(), 1),
    };
    let envelope = uninstall_envelope(host, &dir);
    let envelope = if project {
        envelope.with_project(&dir.join(host.filename()))
    } else {
        envelope.with_global(&dir.join(host.filename()))
    };
    super::print_json(&envelope)
}

/// `plugin uninstall --path DIR`: one explicit directory, no project selector.
fn uninstall_explicit(host: Host, dir: &Path) -> i32 {
    let target = dir.join(host.filename());
    super::print_json(&uninstall_envelope(host, dir).with_target(&target))
}

fn uninstall_envelope(host: Host, dir: &Path) -> UninstallEnvelope {
    match uninstall_at(host, dir) {
        Ok(outcome) => UninstallEnvelope::filled(&outcome),
        Err(error) => {
            let mut envelope = UninstallEnvelope::filled(&UninstallOutcome::default());
            envelope.errors.push(error.to_string());
            envelope
        }
    }
}

fn selected_dir(host: Host, project: bool) -> Result<PathBuf, PluginError> {
    match host {
        Host::Pi => resolve_pi_dir(),
        Host::OpenCode if project => Ok(resolve_project_dir(&current_dir())),
        Host::OpenCode => resolve_global_dir(),
    }
}

fn current_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}
