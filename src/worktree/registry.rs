//! The worktree directory registry.
//!
//! A directory is identified by its repository identity and canonical path.
//! Each directory references one or more durable tasks or unknown legacy
//! issue identities, and the sessions observed in it. The registry stores no
//! occupancy state: a directory is live because an associated task is open or
//! a session currently reports it, never because a row says so.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::OptionalExtension;

use crate::infra::storage::Storage;
use crate::pagination::PageRequest;
use crate::worktree::WorktreeError;

use super::registry_schema::{ensure_registry, table_exists};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryTask {
    pub task_id: i64,
    pub issue: u64,
    pub provider: Option<String>,
    pub instance: Option<String>,
    pub project: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryLegacyIssue {
    pub issue: u64,
    pub provider: String,
    pub project: String,
    pub external_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRecord {
    pub directory_id: String,
    pub repo_identity: String,
    pub checkout_path: String,
    pub worktree_path: String,
    pub branch: String,
    pub created_at: i64,
    pub tasks: Vec<DirectoryTask>,
    pub legacy_issues: Vec<DirectoryLegacyIssue>,
    pub sessions: Vec<String>,
}

impl DirectoryRecord {
    pub fn issue_numbers(&self) -> Vec<u64> {
        let mut issues: Vec<u64> = self
            .tasks
            .iter()
            .map(|task| task.issue)
            .chain(self.legacy_issues.iter().map(|issue| issue.issue))
            .collect();
        issues.sort_unstable();
        issues.dedup();
        issues
    }

    pub fn has_issue(&self, issue: u64) -> bool {
        self.issue_numbers().contains(&issue)
    }

    pub fn has_session(&self, session: &str) -> bool {
        let session = session.trim();
        !session.is_empty() && self.sessions.iter().any(|known| known == session)
    }

    pub fn is_scoped(&self) -> bool {
        !self.tasks.is_empty()
            || self
                .legacy_issues
                .iter()
                .any(|issue| !issue.provider.is_empty() && !issue.project.is_empty())
    }

    pub fn canonical_path(&self) -> std::path::PathBuf {
        super::canonical_or_self(Path::new(&self.worktree_path))
    }
}

#[derive(Debug, Clone)]
pub enum NewAssociation {
    Task {
        task_id: i64,
        issue: u64,
        provider: String,
        project: String,
        external_id: u64,
    },
    Legacy {
        issue: u64,
        provider: String,
        project: String,
        external_id: u64,
    },
    Unscoped {
        issue: u64,
    },
}

impl NewAssociation {
    pub fn issue(&self) -> u64 {
        match self {
            Self::Task { issue, .. } | Self::Legacy { issue, .. } | Self::Unscoped { issue } => {
                *issue
            }
        }
    }
}

pub struct NewDirectory<'a> {
    pub directory_id: &'a str,
    pub repo_identity: &'a str,
    pub checkout_path: &'a str,
    pub worktree_path: &'a str,
    pub branch: &'a str,
    pub created_at: i64,
    pub session: &'a str,
    pub associations: &'a [NewAssociation],
}

/// Stable directory id for an existing physical directory. Migration and
/// reconciliation both use it, so an upgraded store and a freshly registered
/// directory converge on one id.
pub fn stable_directory_id(repo_identity: &str, canonical_path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in repo_identity
        .bytes()
        .chain(std::iter::once(0))
        .chain(canonical_path.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("dir-{hash:016x}")
}

pub fn ensure_schema(storage: &Storage) -> Result<(), String> {
    ensure_registry(storage)
}

/// Every directory of one repository (or every recorded repository when
/// `identity` is `None`). This read never creates, migrates, or drops a store:
/// a legacy store is projected in memory and an absent store is empty.
pub fn load_records(
    storage: &Storage,
    identity: Option<&str>,
) -> Result<Vec<DirectoryRecord>, WorktreeError> {
    let connection = &storage.connection;
    let has_legacy = table_exists(connection, "worktree_leases")
        .map_err(|error| WorktreeError::new("storage", error))?;
    if registry_present(connection)? {
        let mut records = read_registry(connection, identity)?;
        if has_legacy {
            // A mixed store is read as the union of both proven sources. The
            // post-upgrade registry is newer, so it wins shared fields, while
            // every legacy-only directory and association remains visible.
            merge_records(&mut records, read_legacy(connection, identity)?);
        }
        return Ok(records);
    }
    if has_legacy {
        return read_legacy(connection, identity);
    }
    Ok(Vec::new())
}

fn merge_records(records: &mut Vec<DirectoryRecord>, legacy: Vec<DirectoryRecord>) {
    for incoming in legacy {
        if let Some(existing) = records
            .iter_mut()
            .find(|record| record.directory_id == incoming.directory_id)
        {
            for task in incoming.tasks {
                if !existing.tasks.iter().any(|known| {
                    known.task_id == task.task_id
                        && known.issue == task.issue
                        && known.provider == task.provider
                        && known.instance == task.instance
                        && known.project == task.project
                        && known.external_id == task.external_id
                }) {
                    existing.tasks.push(task);
                }
            }
            for issue in incoming.legacy_issues {
                if !existing.legacy_issues.iter().any(|known| {
                    known.issue == issue.issue
                        && known.provider == issue.provider
                        && known.project == issue.project
                        && known.external_id == issue.external_id
                }) {
                    existing.legacy_issues.push(issue);
                }
            }
            for session in incoming.sessions {
                if !existing.sessions.iter().any(|known| known == &session) {
                    existing.sessions.push(session);
                }
            }
        } else {
            records.push(incoming);
        }
    }
    for record in records.iter_mut() {
        record.tasks.sort_by_key(|task| task.task_id);
        record.tasks.dedup();
        record.legacy_issues.sort_by(|left, right| {
            (left.issue, &left.provider, &left.project, left.external_id).cmp(&(
                right.issue,
                &right.provider,
                &right.project,
                right.external_id,
            ))
        });
        record.legacy_issues.dedup();
        record.sessions.sort();
        record.sessions.dedup();
    }
    records.sort_by(|left, right| {
        (left.repo_identity.as_str(), left.worktree_path.as_str())
            .cmp(&(right.repo_identity.as_str(), right.worktree_path.as_str()))
    });
}

fn registry_present(connection: &rusqlite::Connection) -> Result<bool, WorktreeError> {
    let meta = table_exists(connection, "worktree_registry_meta")
        .map_err(|error| WorktreeError::new("storage", error))?;
    if !meta
        || !table_exists(connection, "worktree_directories")
            .map_err(|error| WorktreeError::new("storage", error))?
    {
        return Ok(false);
    }
    let version: Option<String> = connection
        .query_row(
            "SELECT value FROM worktree_registry_meta WHERE name = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| WorktreeError::new("storage", format!("registry version: {error}")))?;
    match version.as_deref() {
        Some(super::registry_schema::REGISTRY_VERSION) => Ok(true),
        Some(other) => Err(WorktreeError::new(
            "storage",
            format!("unsupported worktree registry version '{other}'"),
        )),
        None => Ok(false),
    }
}

fn read_registry(
    connection: &rusqlite::Connection,
    identity: Option<&str>,
) -> Result<Vec<DirectoryRecord>, WorktreeError> {
    let sql = if identity.is_some() {
        "SELECT directory_id, repo_identity, checkout_path, worktree_path, branch, created_at \
           FROM worktree_directories WHERE repo_identity = ?1 ORDER BY worktree_path, directory_id"
    } else {
        "SELECT directory_id, repo_identity, checkout_path, worktree_path, branch, created_at \
           FROM worktree_directories ORDER BY repo_identity, worktree_path, directory_id"
    };
    let mut statement = connection.prepare(sql).map_err(|error| {
        WorktreeError::new("storage", format!("prepare directory read: {error}"))
    })?;
    let decode = |row: &rusqlite::Row<'_>| {
        Ok(DirectoryRecord {
            directory_id: row.get(0)?,
            repo_identity: row.get(1)?,
            checkout_path: row.get(2)?,
            worktree_path: row.get(3)?,
            branch: row.get(4)?,
            created_at: row.get(5)?,
            tasks: Vec::new(),
            legacy_issues: Vec::new(),
            sessions: Vec::new(),
        })
    };
    let mut records = if let Some(identity) = identity {
        statement
            .query_map([identity], decode)
            .map_err(|error| WorktreeError::new("storage", format!("directory read: {error}")))?
            .collect::<Result<Vec<_>, _>>()
    } else {
        statement
            .query_map([], decode)
            .map_err(|error| WorktreeError::new("storage", format!("directory read: {error}")))?
            .collect::<Result<Vec<_>, _>>()
    }
    .map_err(|error| WorktreeError::new("storage", format!("directory row: {error}")))?;
    if records.is_empty() {
        return Ok(records);
    }
    let mut index: std::collections::HashMap<String, usize> = records
        .iter()
        .enumerate()
        .map(|(position, record)| (record.directory_id.clone(), position))
        .collect();
    attach_tasks(connection, &mut records, &index)?;
    attach_legacy(connection, &mut records, &index)?;
    attach_sessions(connection, &mut records, &index)?;
    let _ = &mut index;
    Ok(records)
}

fn attach_tasks(
    connection: &rusqlite::Connection,
    records: &mut [DirectoryRecord],
    index: &std::collections::HashMap<String, usize>,
) -> Result<(), WorktreeError> {
    let mut statement = connection
        .prepare(
            "SELECT t.directory_id, t.task_id, t.issue, b.provider, b.instance, b.project, \
                    b.external_id \
               FROM worktree_directory_tasks t \
               LEFT JOIN task_bindings b ON b.task_id = t.task_id \
              ORDER BY t.directory_id, t.task_id",
        )
        .map_err(|error| WorktreeError::new("storage", format!("prepare task read: {error}")))?;
    let mut rows = statement
        .query([])
        .map_err(|error| WorktreeError::new("storage", format!("task read: {error}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|error| WorktreeError::new("storage", format!("task row: {error}")))?
    {
        let directory_id: String = row.get(0).map_err(row_error)?;
        let Some(position) = index.get(&directory_id) else {
            continue;
        };
        let external: Option<String> = row.get(6).map_err(row_error)?;
        records[*position].tasks.push(DirectoryTask {
            task_id: row.get(1).map_err(row_error)?,
            issue: positive(row.get::<_, i64>(2).map_err(row_error)?),
            provider: row.get(3).map_err(row_error)?,
            instance: row.get(4).map_err(row_error)?,
            project: row.get(5).map_err(row_error)?,
            external_id: external,
        });
    }
    Ok(())
}

fn attach_legacy(
    connection: &rusqlite::Connection,
    records: &mut [DirectoryRecord],
    index: &std::collections::HashMap<String, usize>,
) -> Result<(), WorktreeError> {
    let mut statement = connection
        .prepare(
            "SELECT directory_id, issue, provider, project, external_id \
               FROM worktree_directory_legacy_issues \
              ORDER BY directory_id, issue, provider, project, external_id",
        )
        .map_err(|error| WorktreeError::new("storage", format!("prepare legacy read: {error}")))?;
    let mut rows = statement
        .query([])
        .map_err(|error| WorktreeError::new("storage", format!("legacy read: {error}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|error| WorktreeError::new("storage", format!("legacy row: {error}")))?
    {
        let directory_id: String = row.get(0).map_err(row_error)?;
        let Some(position) = index.get(&directory_id) else {
            continue;
        };
        records[*position].legacy_issues.push(DirectoryLegacyIssue {
            issue: positive(row.get::<_, i64>(1).map_err(row_error)?),
            provider: row.get(2).map_err(row_error)?,
            project: row.get(3).map_err(row_error)?,
            external_id: positive(row.get::<_, i64>(4).map_err(row_error)?),
        });
    }
    Ok(())
}

fn attach_sessions(
    connection: &rusqlite::Connection,
    records: &mut [DirectoryRecord],
    index: &std::collections::HashMap<String, usize>,
) -> Result<(), WorktreeError> {
    let mut statement = connection
        .prepare(
            "SELECT directory_id, session FROM worktree_directory_sessions \
              ORDER BY directory_id, session",
        )
        .map_err(|error| WorktreeError::new("storage", format!("prepare session read: {error}")))?;
    let mut rows = statement
        .query([])
        .map_err(|error| WorktreeError::new("storage", format!("session read: {error}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|error| WorktreeError::new("storage", format!("session row: {error}")))?
    {
        let directory_id: String = row.get(0).map_err(row_error)?;
        let Some(position) = index.get(&directory_id) else {
            continue;
        };
        records[*position]
            .sessions
            .push(row.get(1).map_err(row_error)?);
    }
    Ok(())
}

/// Read a legacy store without writing it. The projection uses the same
/// directory identity a migration would produce, so a preview reports the same
/// directories before and after the one-time upgrade.
fn read_legacy(
    connection: &rusqlite::Connection,
    identity: Option<&str>,
) -> Result<Vec<DirectoryRecord>, WorktreeError> {
    let has_task_id =
        super::registry_schema::column_exists(connection, "worktree_lease_scopes", "task_id")
            .map_err(|error| WorktreeError::new("storage", error))?;
    // A value the new registry cannot represent is refused before projection,
    // so a negative or zero issue never becomes an invented `0` association.
    super::registry_schema::validate_legacy_value_domains(connection)
        .map_err(|error| WorktreeError::new("storage", error))?;
    if has_task_id {
        // A read-only projection is still evidence: a contradictory durable
        // task reference is refused rather than shown as an ordinary legacy
        // scope that a later cleanup could treat as trusted.
        super::registry_schema::validate_legacy_task_identities(connection)
            .map_err(|error| WorktreeError::new("storage", error))?;
    }
    let task_bindings: BTreeMap<i64, (String, String, String, String)> = if has_task_id {
        let mut statement = connection
            .prepare("SELECT task_id, provider, instance, project, external_id FROM task_bindings")
            .map_err(|error| {
                WorktreeError::new("storage", format!("prepare legacy task read: {error}"))
            })?;
        let mut rows = statement
            .query([])
            .map_err(|error| WorktreeError::new("storage", format!("legacy task read: {error}")))?;
        let mut map = BTreeMap::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| WorktreeError::new("storage", format!("legacy task row: {error}")))?
        {
            let task_id: i64 = row.get(0).map_err(row_error)?;
            map.insert(
                task_id,
                (
                    row.get(1).map_err(row_error)?,
                    row.get(2).map_err(row_error)?,
                    row.get(3).map_err(row_error)?,
                    row.get(4).map_err(row_error)?,
                ),
            );
        }
        map
    } else {
        BTreeMap::new()
    };
    let sql = if identity.is_some() {
        "SELECT lease_id, repo_identity, issue, session, checkout_path, worktree_path, branch, \
                created_at FROM worktree_leases WHERE repo_identity = ?1 \
          ORDER BY created_at ASC, lease_id ASC"
    } else {
        "SELECT lease_id, repo_identity, issue, session, checkout_path, worktree_path, branch, \
                created_at FROM worktree_leases ORDER BY created_at ASC, lease_id ASC"
    };
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| WorktreeError::new("storage", format!("prepare legacy read: {error}")))?;
    let mut rows = if let Some(identity) = identity {
        statement
            .query([identity])
            .map_err(|error| WorktreeError::new("storage", format!("legacy read: {error}")))?
    } else {
        statement
            .query([])
            .map_err(|error| WorktreeError::new("storage", format!("legacy read: {error}")))?
    };
    let mut directories: BTreeMap<(String, String), DirectoryRecord> = BTreeMap::new();
    let mut lease_ids: BTreeMap<String, (String, String)> = BTreeMap::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| WorktreeError::new("storage", format!("legacy row: {error}")))?
    {
        let lease_id: String = row.get(0).map_err(row_error)?;
        let repo_identity: String = row.get(1).map_err(row_error)?;
        let session: String = row.get(3).map_err(row_error)?;
        let checkout_path: String = row.get(4).map_err(row_error)?;
        let worktree_path: String = row.get(5).map_err(row_error)?;
        let branch: String = row.get(6).map_err(row_error)?;
        let created_at: i64 = row.get(7).map_err(row_error)?;
        let canonical = super::canonical_or_self(Path::new(&worktree_path))
            .to_string_lossy()
            .into_owned();
        let key = (repo_identity.clone(), canonical.clone());
        let record = directories
            .entry(key.clone())
            .or_insert_with(|| DirectoryRecord {
                directory_id: stable_directory_id(&repo_identity, &canonical),
                repo_identity: repo_identity.clone(),
                checkout_path: checkout_path.clone(),
                worktree_path: canonical.clone(),
                branch: branch.clone(),
                created_at,
                tasks: Vec::new(),
                legacy_issues: Vec::new(),
                sessions: Vec::new(),
            });
        if created_at >= record.created_at {
            record.created_at = created_at;
            record.branch = branch;
            record.checkout_path = checkout_path;
        }
        if !session.trim().is_empty() && !record.sessions.iter().any(|s| s == session.trim()) {
            record.sessions.push(session.trim().to_owned());
        }
        lease_ids.insert(lease_id, key);
    }
    drop(rows);
    drop(statement);
    let scopes = if table_exists(connection, "worktree_lease_scopes")
        .map_err(|error| WorktreeError::new("storage", error))?
    {
        let sql = if has_task_id {
            "SELECT lease_id, provider, project, external_id, task_id FROM worktree_lease_scopes"
        } else {
            "SELECT lease_id, provider, project, external_id, NULL FROM worktree_lease_scopes"
        };
        let mut statement = connection.prepare(sql).map_err(|error| {
            WorktreeError::new("storage", format!("prepare legacy scope read: {error}"))
        })?;
        let mut rows = statement.query([]).map_err(|error| {
            WorktreeError::new("storage", format!("legacy scope read: {error}"))
        })?;
        let mut map: BTreeMap<String, (String, String, u64, Option<i64>)> = BTreeMap::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| WorktreeError::new("storage", format!("legacy scope row: {error}")))?
        {
            map.insert(
                row.get(0).map_err(row_error)?,
                (
                    row.get(1).map_err(row_error)?,
                    row.get(2).map_err(row_error)?,
                    positive(row.get::<_, i64>(3).map_err(row_error)?),
                    row.get(4).map_err(row_error)?,
                ),
            );
        }
        map
    } else {
        BTreeMap::new()
    };
    // Attach each legacy row's association to its directory. The fetched row
    // values are re-read here because the directory map no longer keeps the
    // per-row issue; a second narrow pass over the table keeps that simple.
    let mut statement = connection
        .prepare(
            "SELECT lease_id, issue FROM worktree_leases ORDER BY created_at ASC, lease_id ASC",
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("prepare legacy issue read: {error}"))
        })?;
    let mut rows = statement
        .query([])
        .map_err(|error| WorktreeError::new("storage", format!("legacy issue read: {error}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|error| WorktreeError::new("storage", format!("legacy issue row: {error}")))?
    {
        let lease_id: String = row.get(0).map_err(row_error)?;
        let issue = positive(row.get::<_, i64>(1).map_err(row_error)?);
        let Some(key) = lease_ids.get(&lease_id) else {
            continue;
        };
        let Some(record) = directories.get_mut(key) else {
            continue;
        };
        match scopes.get(&lease_id) {
            Some((provider, project, external_id, Some(task_id))) => {
                let Some((binding_provider, instance, binding_project, binding_external)) =
                    task_bindings.get(task_id)
                else {
                    return Err(WorktreeError::new(
                        "storage",
                        format!(
                            "legacy task {task_id} has no durable binding; the store cannot be read safely"
                        ),
                    ));
                };
                if binding_provider != provider
                    || binding_project != project
                    || binding_external != &external_id.to_string()
                    || *external_id != issue
                    || instance.trim().is_empty()
                {
                    return Err(WorktreeError::new(
                        "storage",
                        format!(
                            "legacy task {task_id} disagrees with its recorded scope and issue; the store cannot be read safely"
                        ),
                    ));
                }
                record.tasks.push(DirectoryTask {
                    task_id: *task_id,
                    issue,
                    provider: Some(provider.clone()),
                    instance: Some(instance.clone()),
                    project: Some(project.clone()),
                    external_id: Some(external_id.to_string()),
                });
            }
            Some((provider, project, external_id, None)) => {
                record.legacy_issues.push(DirectoryLegacyIssue {
                    issue,
                    provider: provider.clone(),
                    project: project.clone(),
                    external_id: *external_id,
                });
            }
            None => record.legacy_issues.push(DirectoryLegacyIssue {
                issue,
                provider: String::new(),
                project: String::new(),
                external_id: 0,
            }),
        }
    }
    let mut records: Vec<DirectoryRecord> = directories.into_values().collect();
    for record in &mut records {
        record.tasks.sort_by_key(|task| task.task_id);
        record.tasks.dedup();
        record.legacy_issues.sort_by(|left, right| {
            (left.issue, &left.provider, &left.project, left.external_id).cmp(&(
                right.issue,
                &right.provider,
                &right.project,
                right.external_id,
            ))
        });
        record.legacy_issues.dedup();
        record.sessions.sort();
        record.sessions.dedup();
    }
    Ok(records)
}

fn positive(value: i64) -> u64 {
    value.max(0) as u64
}

fn row_error(error: rusqlite::Error) -> WorktreeError {
    WorktreeError::new("storage", format!("directory row: {error}"))
}

/// Persist one directory and its first association in one immediate
/// transaction. A duplicate physical path under the same repository is a
/// conflict, never silently merged.
pub fn insert_directory(storage: &Storage, new: &NewDirectory<'_>) -> Result<(), WorktreeError> {
    validate_new(new)?;
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin directory insert: {error}")))?;
    transaction
        .execute(
            "INSERT INTO worktree_directories \
                (directory_id, repo_identity, checkout_path, worktree_path, branch, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                new.directory_id,
                new.repo_identity,
                new.checkout_path,
                new.worktree_path,
                new.branch,
                new.created_at
            ],
        )
        .map_err(|error| WorktreeError::new("storage", format!("insert directory: {error}")))?;
    insert_associations(&transaction, new)?;
    transaction
        .commit()
        .map_err(|error| WorktreeError::new("storage", format!("commit directory: {error}")))
}

fn insert_associations(
    connection: &rusqlite::Connection,
    new: &NewDirectory<'_>,
) -> Result<(), WorktreeError> {
    for association in new.associations {
        match association {
            NewAssociation::Task {
                task_id,
                issue,
                provider,
                project,
                external_id,
            } => {
                let binding = crate::task_identity::binding_for_task_id_on(connection, *task_id)
                    .map_err(|error| WorktreeError::new("storage", error))?
                    .ok_or_else(|| {
                        WorktreeError::new(
                            "storage",
                            "the directory references an unknown durable task",
                        )
                    })?;
                let key = binding.key();
                if key.provider() != provider
                    || key.project() != project
                    || key.external_number() != Some(*external_id)
                    || key.external_number() != Some(*issue)
                {
                    return Err(WorktreeError::new(
                        "storage",
                        "the directory association does not match its durable task",
                    ));
                }
                let repo_key = verified_repo_key(new.repo_identity).ok_or_else(|| {
                    WorktreeError::new(
                        "storage",
                        "a durable task directory requires a verified repository key",
                    )
                })?;
                if !crate::task_identity::task_repo_membership_exists_on(
                    connection, &repo_key, *task_id,
                )
                .map_err(|error| WorktreeError::new("storage", error))?
                {
                    return Err(WorktreeError::new(
                        "storage",
                        "the durable task is not a member of this repository",
                    ));
                }
                connection
                    .execute(
                        "INSERT OR IGNORE INTO worktree_directory_tasks \
                            (directory_id, task_id, issue, created_at) VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![new.directory_id, task_id, *issue as i64, new.created_at],
                    )
                    .map_err(|error| {
                        WorktreeError::new("storage", format!("insert task association: {error}"))
                    })?;
            }
            NewAssociation::Legacy {
                issue,
                provider,
                project,
                external_id,
            } => insert_legacy_association(
                connection,
                new.directory_id,
                *issue,
                provider,
                project,
                *external_id,
                new.created_at,
            )?,
            NewAssociation::Unscoped { issue } => insert_legacy_association(
                connection,
                new.directory_id,
                *issue,
                "",
                "",
                0,
                new.created_at,
            )?,
        }
    }
    if !new.session.trim().is_empty() {
        connection
            .execute(
                "INSERT OR IGNORE INTO worktree_directory_sessions \
                    (directory_id, session, created_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![new.directory_id, new.session.trim(), new.created_at],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("insert directory session: {error}"))
            })?;
    }
    Ok(())
}

fn insert_legacy_association(
    connection: &rusqlite::Connection,
    directory_id: &str,
    issue: u64,
    provider: &str,
    project: &str,
    external_id: u64,
    created_at: i64,
) -> Result<(), WorktreeError> {
    connection
        .execute(
            "INSERT OR IGNORE INTO worktree_directory_legacy_issues \
                (directory_id, issue, provider, project, external_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                directory_id,
                issue as i64,
                provider,
                project,
                external_id as i64,
                created_at
            ],
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("insert legacy association: {error}"))
        })
        .map(|_| ())
}

/// Attach an issue and session to an existing directory in one short
/// transaction. Used by the idempotent acquire path.
pub fn attach_association(
    storage: &Storage,
    directory_id: &str,
    repo_identity: &str,
    created_at: i64,
    session: &str,
    association: &NewAssociation,
) -> Result<(), WorktreeError> {
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin directory attach: {error}")))?;
    let new = NewDirectory {
        directory_id,
        repo_identity,
        checkout_path: "",
        worktree_path: "",
        branch: "",
        created_at,
        session,
        associations: std::slice::from_ref(association),
    };
    // insert_associations only reads the association, the session and the
    // verified repository key; the path fields are inert here.
    insert_associations(&transaction, &new)?;
    transaction
        .commit()
        .map_err(|error| WorktreeError::new("storage", format!("commit directory attach: {error}")))
}

/// Delete one directory's registry evidence after its physical directory was
/// removed. Directory-owned associations and sessions are removed transactionally.
pub fn remove_directory(
    storage: &Storage,
    repo_identity: &str,
    directory_id: &str,
) -> Result<u64, WorktreeError> {
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin directory removal: {error}")))?;
    for table in [
        "worktree_directory_tasks",
        "worktree_directory_legacy_issues",
        "worktree_directory_sessions",
    ] {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE directory_id IN (SELECT directory_id FROM worktree_directories WHERE repo_identity = ?1 AND directory_id = ?2)"),
            rusqlite::params![repo_identity, directory_id],
        ).map_err(|error| WorktreeError::new("storage", format!("delete directory associations: {error}")))?;
    }
    let removed = transaction
        .execute(
            "DELETE FROM worktree_directories WHERE repo_identity = ?1 AND directory_id = ?2",
            rusqlite::params![repo_identity, directory_id],
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("delete directory record: {error}"))
        })?;
    transaction.commit().map_err(|error| {
        WorktreeError::new("storage", format!("commit directory removal: {error}"))
    })?;
    Ok(removed as u64)
}

pub fn detach_legacy_associations(
    storage: &Storage,
    repo_identity: &str,
    directory_id: &str,
    checkout_path: &Path,
    expected_issues: &[u64],
) -> Result<Vec<u64>, WorktreeError> {
    if expected_issues.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "detaching legacy associations requires at least one expected issue",
        ));
    }
    let mut expected = expected_issues.to_vec();
    expected.sort_unstable();
    if expected
        .iter()
        .any(|issue| *issue == 0 || *issue > i64::MAX as u64)
        || expected.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(WorktreeError::new(
            "argument",
            "expected issues must be unique positive integers within range",
        ));
    }
    let checkout = super::canonical_or_self(checkout_path);
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin legacy detach: {error}")))?;
    let recorded_path: Option<String> = transaction
        .query_row(
            "SELECT worktree_path FROM worktree_directories \
             WHERE repo_identity = ?1 AND directory_id = ?2",
            rusqlite::params![repo_identity, directory_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| WorktreeError::new("storage", format!("read directory: {error}")))?;
    let Some(recorded_path) = recorded_path else {
        return Err(WorktreeError::new(
            "conflict",
            "the directory id does not match the verified current main checkout",
        ));
    };
    if super::canonical_or_self(Path::new(&recorded_path)) != checkout {
        return Err(WorktreeError::new(
            "conflict",
            "the directory id does not match the verified current main checkout",
        ));
    }
    let mut actual: Vec<u64> = {
        let mut statement = transaction
            .prepare(
                "SELECT issue FROM worktree_directory_legacy_issues \
                 WHERE directory_id = ?1 AND provider = '' AND project = '' \
                   AND external_id = 0 ORDER BY issue",
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("prepare legacy issue read: {error}"))
            })?;
        let rows = statement
            .query_map(rusqlite::params![directory_id], |row| row.get::<_, i64>(0))
            .map_err(|error| {
                WorktreeError::new("storage", format!("read legacy issues: {error}"))
            })?;
        let mut issues = Vec::new();
        for row in rows {
            let issue = row
                .map_err(|error| WorktreeError::new("storage", format!("legacy issue: {error}")))?;
            issues.push(positive(issue));
        }
        issues
    };
    actual.sort_unstable();
    actual.dedup();
    if actual != expected {
        return Err(WorktreeError::new(
            "conflict",
            format!(
                "expected bare legacy issues {:?} do not match the current registry set {:?}",
                expected, actual
            ),
        ));
    }
    for issue in &actual {
        let removed = transaction
            .execute(
                "DELETE FROM worktree_directory_legacy_issues \
                 WHERE directory_id = ?1 AND issue = ?2 \
                   AND provider = '' AND project = '' AND external_id = 0",
                rusqlite::params![directory_id, *issue as i64],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("delete legacy association: {error}"))
            })?;
        if removed != 1 {
            return Err(WorktreeError::new(
                "conflict",
                "the registry changed while detaching legacy associations",
            ));
        }
    }
    transaction
        .commit()
        .map_err(|error| WorktreeError::new("storage", format!("commit legacy detach: {error}")))?;
    Ok(actual)
}

pub struct DirectoryRelocation<'a> {
    pub record: &'a DirectoryRecord,
    pub new_directory_id: &'a str,
}

pub fn relocate_directory_records(
    storage: &Storage,
    old_identity: &str,
    new_identity: &str,
    new_checkout_path: &str,
    moves: &[DirectoryRelocation<'_>],
) -> Result<(), WorktreeError> {
    if moves.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "relocating registry metadata requires at least one directory",
        ));
    }
    if old_identity.trim().is_empty()
        || new_identity.trim().is_empty()
        || new_checkout_path.trim().is_empty()
    {
        return Err(WorktreeError::new(
            "argument",
            "relocation requires old and new repository identities and a destination checkout path",
        ));
    }
    if old_identity == new_identity {
        return Err(WorktreeError::new(
            "conflict",
            "the old and new repository identities must differ",
        ));
    }
    let mut old_ids = std::collections::BTreeSet::new();
    let mut new_ids = std::collections::BTreeSet::new();
    let mut paths = std::collections::BTreeSet::new();
    for relocation in moves {
        let record = relocation.record;
        if record.repo_identity != old_identity
            || record.directory_id.trim().is_empty()
            || record.worktree_path.trim().is_empty()
            || relocation.new_directory_id.trim().is_empty()
        {
            return Err(WorktreeError::new(
                "conflict",
                "a relocation entry does not match the source repository identity",
            ));
        }
        if record.directory_id == relocation.new_directory_id {
            return Err(WorktreeError::new(
                "conflict",
                "the deterministic relocated directory id must differ from the old id",
            ));
        }
        if stable_directory_id(new_identity, &record.worktree_path) != relocation.new_directory_id {
            return Err(WorktreeError::new(
                "conflict",
                "the relocated directory id is not deterministic for the destination identity",
            ));
        }
        if !old_ids.insert(record.directory_id.as_str())
            || !new_ids.insert(relocation.new_directory_id)
            || !paths.insert(record.worktree_path.as_str())
        {
            return Err(WorktreeError::new(
                "conflict",
                "relocation entries must have unique old ids, new ids and paths",
            ));
        }
    }
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin relocation: {error}")))?;
    for relocation in moves {
        verify_relocation_source(
            &transaction,
            old_identity,
            new_identity,
            relocation.record,
            relocation.new_directory_id,
        )?;
        verify_relocation_collision(
            &transaction,
            relocation.record,
            new_identity,
            relocation.new_directory_id,
        )?;
    }
    for relocation in moves {
        let record = relocation.record;
        let new_id = relocation.new_directory_id;
        transaction
            .execute(
                "INSERT INTO worktree_directories \
                    (directory_id, repo_identity, checkout_path, worktree_path, branch, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    new_id,
                    new_identity,
                    new_checkout_path,
                    record.worktree_path,
                    record.branch,
                    record.created_at
                ],
            )
            .map_err(|error| WorktreeError::new("storage", format!("insert relocated directory: {error}")))?;
        let copied_tasks = transaction
            .execute(
                "INSERT INTO worktree_directory_tasks \
                    (directory_id, task_id, issue, created_at) \
                 SELECT ?1, task_id, issue, created_at \
                   FROM worktree_directory_tasks WHERE directory_id = ?2",
                rusqlite::params![new_id, record.directory_id],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("copy task associations: {error}"))
            })?;
        let copied_legacy = transaction
            .execute(
                "INSERT INTO worktree_directory_legacy_issues \
                    (directory_id, issue, provider, project, external_id, created_at) \
                 SELECT ?1, issue, provider, project, external_id, created_at \
                   FROM worktree_directory_legacy_issues WHERE directory_id = ?2",
                rusqlite::params![new_id, record.directory_id],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("copy legacy associations: {error}"))
            })?;
        let copied_sessions = transaction
            .execute(
                "INSERT INTO worktree_directory_sessions (directory_id, session, created_at) \
                 SELECT ?1, session, created_at \
                   FROM worktree_directory_sessions WHERE directory_id = ?2",
                rusqlite::params![new_id, record.directory_id],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("copy directory sessions: {error}"))
            })?;
        if copied_tasks != record.tasks.len()
            || copied_legacy != record.legacy_issues.len()
            || copied_sessions != record.sessions.len()
        {
            return Err(WorktreeError::new(
                "conflict",
                "directory associations changed before relocation could copy them",
            ));
        }
        for table in [
            "worktree_directory_tasks",
            "worktree_directory_legacy_issues",
            "worktree_directory_sessions",
        ] {
            transaction
                .execute(
                    &format!("DELETE FROM {table} WHERE directory_id = ?1"),
                    rusqlite::params![record.directory_id],
                )
                .map_err(|error| {
                    WorktreeError::new("storage", format!("delete old associations: {error}"))
                })?;
        }
        let removed = transaction
            .execute(
                "DELETE FROM worktree_directories \
                  WHERE directory_id = ?1 AND repo_identity = ?2 AND worktree_path = ?3",
                rusqlite::params![record.directory_id, old_identity, record.worktree_path],
            )
            .map_err(|error| {
                WorktreeError::new("storage", format!("delete old directory: {error}"))
            })?;
        if removed != 1 {
            return Err(WorktreeError::new(
                "conflict",
                "the directory changed before its relocation row could be replaced",
            ));
        }
    }
    transaction
        .commit()
        .map_err(|error| WorktreeError::new("storage", format!("commit relocation: {error}")))?;
    Ok(())
}

fn verify_relocation_source(
    transaction: &rusqlite::Transaction<'_>,
    old_identity: &str,
    new_identity: &str,
    expected: &DirectoryRecord,
    new_directory_id: &str,
) -> Result<(), WorktreeError> {
    let row: Option<(String, String, String, String, i64)> = transaction
        .query_row(
            "SELECT repo_identity, checkout_path, worktree_path, branch, created_at \
               FROM worktree_directories WHERE directory_id = ?1",
            rusqlite::params![expected.directory_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|error| {
            WorktreeError::new("storage", format!("read relocation source: {error}"))
        })?;
    let Some((repo_identity, checkout_path, worktree_path, branch, created_at)) = row else {
        return Err(WorktreeError::new(
            "conflict",
            "a selected directory registration no longer exists",
        ));
    };
    if repo_identity != old_identity
        || checkout_path != expected.checkout_path
        || worktree_path != expected.worktree_path
        || branch != expected.branch
        || created_at != expected.created_at
    {
        return Err(WorktreeError::new(
            "conflict",
            "a selected directory registration changed before the relocation transaction",
        ));
    }
    if stable_directory_id(new_identity, &worktree_path) != new_directory_id
        || new_directory_id == expected.directory_id
    {
        return Err(WorktreeError::new(
            "conflict",
            "the deterministic relocated directory id no longer matches the transaction source",
        ));
    }
    let mut task_statement = transaction
        .prepare(
            "SELECT task_id, issue FROM worktree_directory_tasks \
              WHERE directory_id = ?1 ORDER BY task_id, issue",
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("read task associations: {error}"))
        })?;
    let actual_tasks: Vec<(i64, u64)> = task_statement
        .query_map(rusqlite::params![expected.directory_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                i64::max(row.get::<_, i64>(1)?, 0) as u64,
            ))
        })
        .map_err(|error| WorktreeError::new("storage", format!("read task associations: {error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            WorktreeError::new("storage", format!("decode task associations: {error}"))
        })?;
    let mut expected_tasks: Vec<(i64, u64)> = expected
        .tasks
        .iter()
        .map(|task| (task.task_id, task.issue))
        .collect();
    expected_tasks.sort_unstable();
    if actual_tasks != expected_tasks {
        return Err(WorktreeError::new(
            "conflict",
            "durable task associations changed before the relocation transaction",
        ));
    }
    let mut legacy_statement = transaction
        .prepare(
            "SELECT issue, provider, project, external_id \
               FROM worktree_directory_legacy_issues \
              WHERE directory_id = ?1 ORDER BY issue, provider, project, external_id",
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("read legacy associations: {error}"))
        })?;
    let actual_legacy: Vec<(u64, String, String, u64)> = legacy_statement
        .query_map(rusqlite::params![expected.directory_id], |row| {
            Ok((
                i64::max(row.get::<_, i64>(0)?, 0) as u64,
                row.get(1)?,
                row.get(2)?,
                i64::max(row.get::<_, i64>(3)?, 0) as u64,
            ))
        })
        .map_err(|error| {
            WorktreeError::new("storage", format!("read legacy associations: {error}"))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            WorktreeError::new("storage", format!("decode legacy associations: {error}"))
        })?;
    let mut expected_legacy: Vec<(u64, String, String, u64)> = expected
        .legacy_issues
        .iter()
        .map(|issue| {
            (
                issue.issue,
                issue.provider.clone(),
                issue.project.clone(),
                issue.external_id,
            )
        })
        .collect();
    expected_legacy.sort();
    if actual_legacy != expected_legacy {
        return Err(WorktreeError::new(
            "conflict",
            "legacy associations changed before the relocation transaction",
        ));
    }
    let mut session_statement = transaction
        .prepare(
            "SELECT session FROM worktree_directory_sessions \
              WHERE directory_id = ?1 ORDER BY session",
        )
        .map_err(|error| {
            WorktreeError::new("storage", format!("read directory sessions: {error}"))
        })?;
    let actual_sessions: Vec<String> = session_statement
        .query_map(rusqlite::params![expected.directory_id], |row| row.get(0))
        .map_err(|error| {
            WorktreeError::new("storage", format!("read directory sessions: {error}"))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            WorktreeError::new("storage", format!("decode directory sessions: {error}"))
        })?;
    let mut expected_sessions = expected.sessions.clone();
    expected_sessions.sort();
    if actual_sessions != expected_sessions {
        return Err(WorktreeError::new(
            "conflict",
            "directory sessions changed before the relocation transaction",
        ));
    }
    Ok(())
}

fn verify_relocation_collision(
    transaction: &rusqlite::Transaction<'_>,
    expected: &DirectoryRecord,
    new_identity: &str,
    new_directory_id: &str,
) -> Result<(), WorktreeError> {
    let mut statement = transaction
        .prepare("SELECT directory_id, repo_identity, worktree_path FROM worktree_directories")
        .map_err(|error| {
            WorktreeError::new("storage", format!("read relocation collisions: {error}"))
        })?;
    let rows: Vec<(String, String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(|error| {
            WorktreeError::new("storage", format!("read relocation collisions: {error}"))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            WorktreeError::new("storage", format!("decode relocation collisions: {error}"))
        })?;
    for (directory_id, repo_identity, worktree_path) in rows {
        if directory_id == expected.directory_id {
            continue;
        }
        if directory_id == new_directory_id {
            return Err(WorktreeError::new(
                "conflict",
                "the deterministic relocated directory id collides with an existing registration",
            ));
        }
        if repo_identity == new_identity && worktree_path == expected.worktree_path {
            return Err(WorktreeError::new(
                "conflict",
                "the destination repository already registers this worktree path",
            ));
        }
        if super::canonical_or_self(Path::new(&worktree_path)) == Path::new(&expected.worktree_path)
        {
            return Err(WorktreeError::new(
                "conflict",
                "the registered worktree path collides with another directory registration",
            ));
        }
    }
    Ok(())
}

/// Every recorded repository identity, in deterministic order.
pub fn repo_identities(storage: &Storage) -> Result<Vec<String>, WorktreeError> {
    let mut identities = Vec::new();
    if registry_present(&storage.connection)? {
        identities.extend(scan_identities(
            storage,
            "worktree_directories",
            "prepare repo scan",
        )?);
    }
    if table_exists(&storage.connection, "worktree_leases")
        .map_err(|error| WorktreeError::new("storage", error))?
    {
        identities.extend(scan_identities(
            storage,
            "worktree_leases",
            "prepare legacy repo scan",
        )?);
    }
    identities.sort();
    identities.dedup();
    Ok(identities)
}

fn scan_identities(
    storage: &Storage,
    table: &str,
    what: &str,
) -> Result<Vec<String>, WorktreeError> {
    let sql = format!("SELECT DISTINCT repo_identity FROM {table} ORDER BY repo_identity");
    let mut statement = storage
        .connection
        .prepare(&sql)
        .map_err(|error| WorktreeError::new("storage", format!("{what}: {error}")))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| WorktreeError::new("storage", format!("repo scan: {error}")))?;
    let mut identities = Vec::new();
    for row in rows {
        identities.push(
            row.map_err(|error| WorktreeError::new("storage", format!("repo row: {error}")))?,
        );
    }
    Ok(identities)
}

pub fn records_for_issue(
    storage: &Storage,
    identity: Option<&str>,
    issue: u64,
) -> Result<Vec<DirectoryRecord>, WorktreeError> {
    let mut records = load_records(storage, identity)?;
    records.retain(|record| record.has_issue(issue));
    Ok(records)
}

pub(crate) fn pi_record(storage: &Storage, identity: &str, cwd: &Path) -> Option<DirectoryRecord> {
    let connection = &storage.connection;
    if !registry_present(connection).ok()?
        || (storage.table_exists("worktree_leases").ok()?
            && read_legacy(connection, Some(identity))
                .ok()?
                .iter()
                .any(|record| record.canonical_path() == cwd))
    {
        return None;
    }
    let mut records = read_registry(connection, Some(identity))
        .ok()?
        .into_iter()
        .filter(|record| record.canonical_path() == cwd);
    let record = records.next()?;
    (records.next().is_none()
        && record.worktree_path == cwd.to_str()?
        && record.repo_identity == identity
        && record.directory_id == stable_directory_id(identity, &record.worktree_path)
        && record.legacy_issues.is_empty())
    .then_some(record)
}

pub fn record_for_path(
    storage: &Storage,
    identity: &str,
    path: &Path,
) -> Result<Option<DirectoryRecord>, WorktreeError> {
    let canonical = super::canonical_or_self(path);
    Ok(load_records(storage, Some(identity))?
        .into_iter()
        .find(|record| record.canonical_path() == canonical))
}

pub fn record_for_issue_session(
    storage: &Storage,
    identity: &str,
    issue: u64,
    session: &str,
) -> Result<Option<DirectoryRecord>, WorktreeError> {
    Ok(load_records(storage, Some(identity))?
        .into_iter()
        .rev()
        .find(|record| record.has_issue(issue) && record.has_session(session)))
}

pub fn page_records(
    storage: &Storage,
    identity: Option<&str>,
    issue: Option<u64>,
    request: PageRequest,
) -> Result<(Vec<DirectoryRecord>, usize), WorktreeError> {
    let mut records = load_records(storage, identity)?;
    if let Some(issue) = issue {
        records.retain(|record| record.has_issue(issue));
    }
    let total = records.len();
    let rows = records
        .into_iter()
        .skip(request.offset())
        .take(request.limit())
        .collect();
    Ok((rows, total))
}

fn validate_new(new: &NewDirectory<'_>) -> Result<(), WorktreeError> {
    if new.directory_id.trim().is_empty()
        || new.repo_identity.trim().is_empty()
        || new.worktree_path.trim().is_empty()
    {
        return Err(WorktreeError::new(
            "argument",
            "a directory needs an id, repository identity and path",
        ));
    }
    if new.associations.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "a directory needs at least one task or issue association",
        ));
    }
    if new
        .associations
        .iter()
        .any(|association| association.issue() == 0)
    {
        return Err(WorktreeError::new(
            "argument",
            "directory associations need a positive issue number",
        ));
    }
    Ok(())
}

pub(crate) fn verified_repo_key(identity: &str) -> Option<String> {
    super::scope::verified_repo_key_for_identity(identity)
}

pub struct ForgejoDirectoryRebind<'a> {
    pub record: &'a DirectoryRecord,
    pub new_keys: &'a BTreeMap<i64, crate::task_identity::TaskKey>,
}

pub fn rebind_forgejo_directory_tasks<F>(
    storage: &Storage,
    repo_identity: &str,
    repo_key: &str,
    now: i64,
    rebinds: &[ForgejoDirectoryRebind<'_>],
    verify_before_write: F,
) -> Result<(), WorktreeError>
where
    F: FnOnce() -> Result<(), WorktreeError>,
{
    if rebinds.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "rebinding Forgejo task associations requires at least one directory",
        ));
    }
    if repo_identity.trim().is_empty() || repo_key.trim().is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "rebinding Forgejo task associations requires a repository identity and membership key",
        ));
    }
    let mut directory_ids = std::collections::BTreeSet::new();
    for rebind in rebinds {
        let record = rebind.record;
        if record.repo_identity != repo_identity || record.directory_id.trim().is_empty() {
            return Err(WorktreeError::new(
                "conflict",
                "a Forgejo task rebind entry does not match the current repository identity",
            ));
        }
        if !directory_ids.insert(record.directory_id.as_str()) {
            return Err(WorktreeError::new(
                "conflict",
                "Forgejo task rebind entries must have unique directory IDs",
            ));
        }
        if !record.legacy_issues.is_empty() || record.tasks.is_empty() {
            return Err(WorktreeError::new(
                "conflict",
                "a Forgejo task rebind requires durable task associations without legacy associations",
            ));
        }
        if rebind.new_keys.len() != record.tasks.len() {
            return Err(WorktreeError::new(
                "conflict",
                "a Forgejo task rebind must map every selected durable task exactly once",
            ));
        }
        for task in &record.tasks {
            if task.task_id <= 0 || !rebind.new_keys.contains_key(&task.task_id) {
                return Err(WorktreeError::new(
                    "conflict",
                    "a Forgejo task rebind is missing a selected durable task mapping",
                ));
            }
        }
    }
    let transaction = rusqlite::Transaction::new_unchecked(
        &storage.connection,
        rusqlite::TransactionBehavior::Immediate,
    )
    .map_err(|error| WorktreeError::new("storage", format!("begin task rebind: {error}")))?;
    let current = read_registry(&transaction, Some(repo_identity))?;
    for rebind in rebinds {
        let expected = rebind.record;
        let Some(actual) = current
            .iter()
            .find(|record| record.directory_id == expected.directory_id)
        else {
            return Err(WorktreeError::new(
                "conflict",
                "a selected directory registration no longer exists",
            ));
        };
        if actual != expected {
            return Err(WorktreeError::new(
                "conflict",
                "a selected directory registration or its associations changed before the Forgejo task rebind transaction",
            ));
        }
    }
    verify_before_write()?;
    for rebind in rebinds {
        let record = rebind.record;
        for task in &record.tasks {
            let old_binding =
                crate::task_identity::binding_for_task_id_on(&transaction, task.task_id)
                    .map_err(|error| WorktreeError::new("storage", error))?
                    .ok_or_else(|| {
                        WorktreeError::new(
                            "conflict",
                            "a selected directory task binding no longer exists",
                        )
                    })?;
            let old_key = old_binding.key();
            if task.provider.as_deref() != Some(old_key.provider())
                || task.instance.as_deref() != Some(old_key.instance())
                || task.project.as_deref() != Some(old_key.project())
                || task.external_id.as_deref() != Some(old_key.external_id())
                || old_key.external_number() != Some(task.issue)
            {
                return Err(WorktreeError::new(
                    "conflict",
                    "a selected directory task association does not match its durable binding",
                ));
            }
            let new_key = rebind.new_keys.get(&task.task_id).ok_or_else(|| {
                WorktreeError::new(
                    "conflict",
                    "a selected durable task mapping disappeared before the rebind",
                )
            })?;
            if new_key == old_key {
                return Err(WorktreeError::new(
                    "conflict",
                    "a Forgejo task rebind target must differ from the old binding",
                ));
            }
            let new_binding = crate::task_identity::ensure_binding_with(&transaction, new_key, now)
                .map_err(|error| WorktreeError::new("storage", error))?;
            if new_binding.key() != new_key {
                return Err(WorktreeError::new(
                    "storage",
                    "the rebound durable task binding is not canonical",
                ));
            }
            crate::task_identity::add_repo_membership_with(
                &transaction,
                repo_key,
                new_binding.task_id(),
                now,
            )
            .map_err(|error| WorktreeError::new("storage", error))?;
            let updated = transaction
                .execute(
                    "UPDATE worktree_directory_tasks SET task_id = ?1 \
                      WHERE directory_id = ?2 AND task_id = ?3 AND issue = ?4",
                    rusqlite::params![
                        new_binding.task_id(),
                        record.directory_id,
                        task.task_id,
                        task.issue as i64
                    ],
                )
                .map_err(|error| {
                    WorktreeError::new("storage", format!("update task association: {error}"))
                })?;
            if updated != 1 {
                return Err(WorktreeError::new(
                    "conflict",
                    "a selected directory task association changed before it could be rebound",
                ));
            }
        }
    }
    transaction
        .commit()
        .map_err(|error| WorktreeError::new("storage", format!("commit task rebind: {error}")))?;
    Ok(())
}
