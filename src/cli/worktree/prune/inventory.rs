use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::infra::diag_log::RunCounts;
use crate::lifecycle::cleanup::target::resolve_main_checkout;
use crate::worktree::host::{HostApi, Inventory, cache_base_dir, projects};
use crate::worktree::probe::path_absent;
use crate::worktree::{RawOutputRunner, compute_fingerprint, repo_identity, same_directory};

#[derive(Default)]
pub(super) struct Pass {
    attempted: HashSet<String>,
    refreshed: u64,
    failures: u64,
    restricted: bool,
}

impl Pass {
    pub(super) fn restricted() -> Self {
        Self {
            restricted: true,
            ..Self::default()
        }
    }

    pub(super) fn after_removal(
        &mut self,
        api: &dyn HostApi,
        main: Result<&Path, &str>,
        identity: &str,
    ) {
        if self.restricted {
            return;
        }
        let Ok(main) = main else {
            self.failures += 1;
            return;
        };
        if self.attempted.insert(identity.to_owned()) {
            if api.refresh_repository_worktrees(main).is_ok() {
                self.refreshed += 1;
            } else {
                self.failures += 1;
            }
        }
    }

    pub(super) fn finish(
        self,
        api: &dyn HostApi,
        filter: Option<&str>,
        dry: bool,
        mut counts: RunCounts,
    ) -> RunCounts {
        if self.restricted {
            return counts;
        }
        counts.inventory_refreshed = self.refreshed;
        counts.inventory_failures = self.failures;
        if let Some(host) = api.inventory()
            && cache_base_dir()
                .is_none_or(|base| self.scan(host, filter, dry, &base, &mut counts).is_err())
        {
            counts.inventory_failures += 1;
        }
        if counts.inventory_failures + counts.inventory_refreshed + counts.inventory_would_refresh
            > 0
        {
            crate::cli::report_local_warnings(
                "OpenCode worktree inventory",
                Some(format!(
                    "stale projects {}, would refresh {}, refreshed {}, failures {}",
                    counts.inventory_stale_projects,
                    counts.inventory_would_refresh,
                    counts.inventory_refreshed,
                    counts.inventory_failures
                )),
            );
        }
        counts
    }

    fn scan(
        &self,
        host: &dyn Inventory,
        filter: Option<&str>,
        dry: bool,
        base: &Path,
        counts: &mut RunCounts,
    ) -> Result<(), ()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut rows = host
            .projects()
            .and_then(|body| projects(&body))
            .map_err(|_| ())?;
        if let Some(identity) = filter {
            let checkout = Path::new(identity).parent().ok_or(())?;
            let target = resolve_main_checkout(&RawOutputRunner, checkout, identity);
            let main = target
                .resolve()
                .map_err(|_| ())?
                .canonicalize()
                .map_err(|_| ())?;
            rows.retain(|row| row.canonical == main);
        } else {
            use std::hash::BuildHasher;
            rotate_start(&mut rows, std::hash::RandomState::new().hash_one(()));
        }
        for chunk in rows.chunks(4) {
            if Instant::now() >= deadline {
                return Err(());
            }
            let results = std::thread::scope(|scope| {
                let mut reads = Vec::new();
                for row in chunk {
                    let read = std::thread::Builder::new().spawn_scoped(scope, move || {
                        let main = &row.canonical;
                        if filter.is_none() && !main.join(".git").try_exists().map_err(|_| ())? {
                            return Ok(None);
                        }
                        if !row.unique || !main.is_dir() {
                            return Err(());
                        }
                        let identity = repo_identity(&RawOutputRunner, main).map_err(|_| ())?;
                        if filter.is_some_and(|id| id != identity)
                            || self.attempted.contains(&identity)
                        {
                            return Ok(None);
                        }
                        if !verified(main, &identity) {
                            return Err(());
                        }
                        let body = host.worktrees(&row.id).map_err(|_| ())?;
                        let root = base.join("worktrees").join(compute_fingerprint(&identity));
                        Ok(stale_path(&body, &root)?.map(|path| (row, identity, path)))
                    });
                    reads.push(read);
                }
                reads
                    .into_iter()
                    .map(|read| read.map_err(|_| ())?.join().map_err(|_| ())?)
                    .collect::<Vec<_>>()
            });
            for result in results {
                let Some((row, identity, path)) = (match result {
                    Ok(value) => value,
                    Err(()) => {
                        counts.inventory_failures += 1;
                        continue;
                    }
                }) else {
                    continue;
                };
                if Instant::now() >= deadline {
                    return Err(());
                }
                if !verified(&row.canonical, &identity) || path_absent(&path) != Ok(true) {
                    counts.inventory_failures += 1;
                    continue;
                }
                counts.inventory_stale_projects += 1;
                if dry {
                    counts.inventory_would_refresh += 1;
                } else if host.refresh(&row.id).is_ok() {
                    counts.inventory_refreshed += 1;
                } else {
                    counts.inventory_failures += 1;
                }
            }
        }
        Ok(())
    }
}

fn rotate_start<T>(rows: &mut [T], seed: u64) {
    if !rows.is_empty() {
        rows.rotate_left((seed % rows.len() as u64) as usize);
    }
}

fn verified(main: &Path, identity: &str) -> bool {
    resolve_main_checkout(&RawOutputRunner, main, identity)
        .resolve()
        .is_ok_and(|target| same_directory(target, main))
}

#[derive(serde::Deserialize)]
struct Saved {
    directory: String,
    #[serde(default, deserialize_with = "strategy")]
    strategy: Option<String>,
    #[serde(flatten)]
    _extra: std::collections::HashMap<String, serde::de::IgnoredAny>,
}

fn strategy<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(input).map(Some)
}

fn stale_path(body: &str, root: &Path) -> Result<Option<PathBuf>, ()> {
    let rows: Vec<Saved> = serde_json::from_str(body).map_err(|_| ())?;
    let mut stale = None;
    for row in rows {
        let path = Path::new(&row.directory);
        if !path.is_absolute() || row.strategy.is_some_and(|s| s.trim().is_empty()) {
            return Err(());
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some((issue, suffix)) = name
            .strip_prefix("phasegent-")
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        if issue
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && n.to_string() == issue)
            && suffix.len() == 6
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && root.join(name).as_os_str() == path.as_os_str()
            && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
            && path_absent(path).map_err(|_| ())?
        {
            stale = Some(path.to_owned());
        }
    }
    Ok(stale)
}
