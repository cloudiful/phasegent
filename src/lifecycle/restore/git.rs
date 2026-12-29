//! Narrow Git operations for close-time checkout restoration.
//!
//! Every command runs in the verified main checkout and is argument-safe:
//! discrete argv entries, no shell, no force, no tag fetch, and no reset,
//! stash, clean, branch deletion, or merge commit.

use std::path::Path;

use crate::worktree::{WorktreeRunner, bounded};

pub(super) struct Checkout<'a> {
    pub runner: &'a dyn WorktreeRunner,
    pub path: &'a Path,
}

#[derive(PartialEq, Eq)]
pub(super) struct Destination {
    pub branch: String,
    pub commit: String,
}

impl Checkout<'_> {
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let output = self
            .runner
            .run_path(args, self.path)
            .map_err(|error| bounded(&error.message))?;
        if output.status != 0 {
            return Err(format!(
                "git {} failed with exit status {}",
                args[0], output.status
            ));
        }
        Ok(output.stdout.trim_end_matches(['\r', '\n']).to_owned())
    }

    pub fn clean_idle(&self) -> Result<(), String> {
        let (dir, common) = crate::worktree::checkout_git_dirs(self.runner, self.path)
            .map_err(|e| bounded(&e.message))?;
        if dir != common {
            return Err("not the main checkout".into());
        }
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "BISECT_START",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "index.lock",
            "HEAD.lock",
        ] {
            match std::fs::symlink_metadata(Path::new(&dir).join(name)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => {
                    return Err(format!(
                        "Git operation in progress or unreadable state ({name})"
                    ));
                }
            }
        }
        if !self
            .run(&[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ])?
            .is_empty()
        {
            return Err("main checkout has uncommitted or untracked files".into());
        }
        Ok(())
    }

    pub fn branch(&self) -> Result<String, String> {
        self.run(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?
            .strip_prefix("refs/heads/")
            .filter(|s| !s.is_empty() && !s.contains('\u{fffd}'))
            .map(str::to_owned)
            .ok_or_else(|| "HEAD is not an attached local branch".into())
    }

    pub fn destination(&self) -> Result<Destination, String> {
        let output = self.run(&["ls-remote", "--symref", "origin", "HEAD"])?;
        let mut lines = output.lines();
        let branch = lines
            .next()
            .and_then(|s| s.strip_prefix("ref: refs/heads/"))
            .and_then(|s| s.strip_suffix("\tHEAD"))
            .filter(|s| !s.is_empty() && !s.starts_with('-') && !s.contains('\u{fffd}'))
            .ok_or("origin HEAD does not identify a default branch")?;
        let commit = lines
            .next()
            .and_then(|s| s.strip_suffix("\tHEAD"))
            .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("origin HEAD commit could not be verified")?;
        if lines.next().is_some() || self.run(&["check-ref-format", "--branch", branch])? != branch
        {
            return Err("ambiguous origin HEAD".into());
        }
        Ok(Destination {
            branch: branch.to_owned(),
            commit: commit.to_owned(),
        })
    }

    pub fn local(&self, branch: &str) -> Result<String, String> {
        let reference = format!("refs/heads/{branch}");
        let tracking = format!("refs/remotes/origin/{branch}");
        let row = self.run(&[
            "for-each-ref",
            "--format=%(refname)%09%(upstream)%09%(symref)%09%(objectname)",
            &reference,
        ])?;
        let local = row
            .strip_prefix(&format!("{reference}\t{tracking}\t\t"))
            .filter(|s| !s.is_empty() && !s.contains('\n'))
            .ok_or_else(|| format!("require existing local '{branch}' tracking origin/{branch}"))?;
        if self.run(&["config", "--get-all", &format!("branch.{branch}.remote")])? != "origin"
            || self.run(&["config", "--get-all", &format!("branch.{branch}.merge")])? != reference
        {
            return Err(format!("expected exact upstream origin/{branch}"));
        }
        let options = self
            .runner
            .run_path(
                &[
                    "config",
                    "--null",
                    "--get-all",
                    &format!("branch.{branch}.mergeOptions"),
                ],
                self.path,
            )
            .map_err(|error| bounded(&error.message))?;
        match options.status {
            1 if options.stdout.is_empty() => {}
            0 if !options.stdout.is_empty() && options.stdout.bytes().all(|b| b == 0) => {}
            _ => {
                return Err(format!(
                    "branch.{branch}.mergeOptions is nonempty or unverifiable"
                ));
            }
        }
        Ok(local.to_owned())
    }

    pub fn tracking(&self, target: &Destination) -> Result<(), String> {
        let tracking = format!("refs/remotes/origin/{}", target.branch);
        if self.run(&[
            "for-each-ref",
            "--format=%(refname)%09%(symref)%09%(objectname)",
            &tracking,
        ])? != format!("{tracking}\t\t{}", target.commit)
        {
            return Err("origin tracking ref does not match verified default HEAD".into());
        }
        Ok(())
    }

    pub fn branch_unused(&self, branch: &str) -> bool {
        let Ok(list) = self.run(&["worktree", "list", "--porcelain", "-z"]) else {
            return false;
        };
        let Some(records) = list.strip_suffix("\0\0") else {
            return false;
        };
        if records.contains('\u{fffd}') {
            return false;
        }
        let mut main_seen = false;
        for record in records.split("\0\0") {
            let mut fields = record.split('\0');
            let Some(path) = fields.next().and_then(|s| s.strip_prefix("worktree ")) else {
                return false;
            };
            let Some(head) = fields.next().and_then(|s| s.strip_prefix("HEAD ")) else {
                return false;
            };
            let Some(name) = fields
                .next()
                .and_then(|s| s.strip_prefix("branch refs/heads/"))
            else {
                return false;
            };
            let path = Path::new(path);
            let checkout = Checkout {
                runner: self.runner,
                path,
            };
            if !path.is_absolute()
                || name == branch
                || fields.next().is_some()
                || !matches!(head.len(), 40 | 64)
                || !head.bytes().all(|b| b.is_ascii_hexdigit())
                || checkout.branch().as_deref() != Ok(name)
            {
                return false;
            }
            main_seen |= path == self.path;
        }
        main_seen
    }

    pub fn fetch(&self, target: &Destination, local: &str) -> Result<(), String> {
        let branch = &target.branch;
        let tracking = format!("refs/remotes/origin/{branch}");
        let probe = self
            .runner
            .run_path(
                &["symbolic-ref", "--quiet", "--no-recurse", &tracking],
                self.path,
            )
            .map_err(|error| bounded(&error.message))?;
        if probe.status != 1 || !probe.stdout.is_empty() {
            return Err("symbolic or unverifiable remote tracking ref".into());
        }
        self.run(&[
            "fetch",
            "--no-tags",
            "--no-prune",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            &format!("refs/heads/{branch}:{tracking}"),
        ])?;
        if self.run(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])? != target.commit {
            return Err("fetched commit differs from origin HEAD".into());
        }
        self.tracking(target)?;
        self.run(&["merge-base", "--is-ancestor", local, &target.commit])
            .map_err(|_| "local default is ahead, diverged or ancestry is unknown".to_owned())?;
        Ok(())
    }

    pub fn switch(&self, branch: &str) -> Result<(), String> {
        self.run(&["switch", "--no-guess", "--no-overwrite-ignore", branch])?;
        Ok(())
    }

    pub fn fast_forward(&self, target: &Destination) -> Result<(), String> {
        self.run(&[
            "merge",
            "--ff-only",
            "--quiet",
            "--no-autostash",
            "--no-overwrite-ignore",
            &target.commit,
        ])?;
        Ok(())
    }
}
