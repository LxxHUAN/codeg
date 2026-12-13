//! Workspace keys and leases shared by delegated and foreground ACP work.

use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::time::Duration;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};

use crate::acp::execution_identity::ExecutionIdentity;
use crate::app_error::AppCommandError;
use crate::db::entities::delegation_workspace_lease as lease;
use crate::db::{error::DbError, service::app_metadata_service};

use super::ledger::{db_error, DelegationLedger};

pub const PARALLEL_MODE_KEY: &str = "delegation_parallel_mode";
pub const PARALLEL_POLICY_KEY: &str = "delegation.parallel_policy";
pub const PARENT_BUDGET_LIMIT_KEY: &str = "delegation.parent_budget_limit";
const DEFAULT_PARENT_BUDGET: u32 = 8;
pub const PRE_HANDOFF: &str = r#""pre_handoff""#;
// Durable uncertainty between arming the spawn and capturing its process ID.
pub const LAUNCHING: &str = r#""launching""#;
pub(super) const DELEGATION: &str = "delegation";
pub(super) const FOREGROUND: &str = "foreground";

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ParallelMode {
    #[default]
    Auto,
    Serial,
    Parallel,
}

impl ParallelMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Serial => "serial",
            Self::Parallel => "parallel",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ParallelPolicy {
    pub mode: ParallelMode,
    #[serde(alias = "max_parallel")]
    pub max_parallel: u32,
    #[serde(alias = "allow_same_agent")]
    pub allow_same_agent: bool,
}

impl Default for ParallelPolicy {
    fn default() -> Self {
        Self {
            mode: ParallelMode::Auto,
            max_parallel: 2,
            allow_same_agent: false,
        }
    }
}

pub(super) struct AdmissionPolicy {
    pub max_parallel: u32,
    pub allow_same_agent: bool,
    pub budget_limit: u32,
    requested: ParallelMode,
    effective: ParallelMode,
    reason: Option<&'static str>,
}

impl AdmissionPolicy {
    pub async fn load(tx: &impl ConnectionTrait) -> Result<Self, AppCommandError> {
        let policy: ParallelPolicy = app_metadata_service::get_value_conn(tx, PARALLEL_POLICY_KEY)
            .await?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let enabled = app_metadata_service::get_value_conn(tx, PARALLEL_MODE_KEY)
            .await?
            .as_deref()
            == Some("true");
        let budget_limit = app_metadata_service::get_value_conn(tx, PARENT_BUDGET_LIMIT_KEY)
            .await?
            .and_then(|raw| raw.parse::<u32>().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(DEFAULT_PARENT_BUDGET);
        let (effective, reason) = match policy.mode {
            ParallelMode::Serial => (ParallelMode::Serial, None),
            _ if !enabled => (ParallelMode::Serial, Some("parallel_rollout_disabled")),
            _ if policy.max_parallel <= 1 => (ParallelMode::Serial, Some("max_parallel_is_one")),
            mode => (mode, None),
        };
        Ok(Self {
            requested: policy.mode,
            effective,
            reason,
            max_parallel: if effective == ParallelMode::Serial {
                1
            } else {
                policy.max_parallel
            },
            allow_same_agent: policy.allow_same_agent,
            budget_limit,
        })
    }

    pub fn receipt(&self, access: WorkspaceAccess, task_id: &str) -> DispatchReceipt {
        let (requested_mode, effective_mode, reason) = match access {
            WorkspaceAccess::AdvisoryReadOnly => {
                ("read", "write", Some("sandbox_not_enforced_fail_closed"))
            }
            WorkspaceAccess::EnforcedReadOnly => ("read", "read", None),
            _ => (
                self.requested.as_str(),
                self.effective.as_str(),
                self.reason,
            ),
        };
        DispatchReceipt {
            task_id: task_id.to_owned(),
            requested_mode: requested_mode.into(),
            effective_mode: effective_mode.into(),
            reason: reason.map(str::to_owned),
            retryable: false,
        }
    }
}

pub async fn timeline_capacity(tx: &impl ConnectionTrait) -> Result<u32, AppCommandError> {
    Ok(AdmissionPolicy::load(tx).await?.max_parallel)
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct DispatchReceipt {
    pub task_id: String,
    pub requested_mode: String,
    pub effective_mode: String,
    pub reason: Option<String>,
    pub retryable: bool,
}

impl DispatchReceipt {
    pub fn log_downgrade(&self, workspace_key: &str) {
        if let Some(reason) = &self.reason {
            tracing::info!(target: "codeg_lib::acp::delegation::workspace_lease",
                task_id = %self.task_id,
                %workspace_key,
                requested_mode = %self.requested_mode,
                effective_mode = %self.effective_mode,
                %reason,
                "Delegation admission applied a downgrade"
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkspaceAccess {
    Writable,
    AdvisoryReadOnly,
    EnforcedReadOnly,
}

impl WorkspaceAccess {
    // Only a runtime verifier may attest to enforcement across shell,
    // subprocesses, MCP and descendants. All current adapters pass false.
    pub fn classify(declared_read_only: bool, enforced_by_runtime: bool) -> Self {
        match (declared_read_only, enforced_by_runtime) {
            (true, true) => Self::EnforcedReadOnly,
            (true, false) => Self::AdvisoryReadOnly,
            _ => Self::Writable,
        }
    }

    fn mode(self) -> &'static str {
        match self {
            Self::EnforcedReadOnly => "read",
            _ => "write",
        }
    }
}

#[derive(Debug)]
pub(super) struct Workspace {
    pub path: PathBuf,
    keys: Vec<WorkspaceKey>,
}

#[derive(Debug)]
struct WorkspaceKey {
    path: String,
    resource: ResourceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ResourceKind {
    Checkout,
    GitCommonDir,
    Wiki,
}

impl ResourceKind {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Checkout => ("checkout", "use_isolated_worktree"),
            Self::GitCommonDir => ("git_common_dir", "use_isolated_clone_or_queue"),
            Self::Wiki => ("wiki", "wait_for_release"),
        }
    }
}

impl Workspace {
    pub async fn resolve(path: PathBuf, wiki: Option<PathBuf>) -> Result<Self, AppCommandError> {
        tokio::task::spawn_blocking(move || Self::resolve_blocking(path, wiki))
            .await
            .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
    }

    fn resolve_blocking(path: PathBuf, wiki: Option<PathBuf>) -> Result<Self, AppCommandError> {
        let path = canonical_directory(&path)?;
        let mut keys = vec![WorkspaceKey {
            path: key(&path)?,
            resource: ResourceKind::Checkout,
        }];
        // A linked worktree can write refs and objects outside its checkout.
        // Walk ancestors too, so opening a subdirectory cannot bypass this.
        for root in path.ancestors() {
            if let Some(metadata) = crate::git_repo::workspace_git_metadata(root)? {
                keys.push(WorkspaceKey {
                    path: key(&metadata)?,
                    resource: ResourceKind::GitCommonDir,
                });
                break;
            }
        }
        if let Some(wiki) = wiki {
            keys.push(WorkspaceKey {
                path: key(&canonical_directory(&wiki)?)?,
                resource: ResourceKind::Wiki,
            });
        }
        Ok(Self { path, keys })
    }

    pub fn key(&self) -> &str {
        &self.keys[0].path
    }

    pub fn lease_keys(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().enumerate().filter_map(|(index, key)| {
            let path = key.path.as_str();
            let covered = self.keys[..index]
                .iter()
                .any(|earlier| earlier.path == path || is_within(&earlier.path, path));
            (!covered).then_some(path)
        })
    }

    fn conflict_resource(&self, held: &str) -> Option<ResourceKind> {
        let checkout = self.key();
        if held == checkout || is_within(held, checkout) {
            return Some(ResourceKind::Checkout);
        }
        let inside_checkout = is_within(checkout, held);
        // A main checkout covers its own metadata. If the holder only overlaps
        // that subtree, report Git contention even when the main checkout is
        // the requester. Apply the same rule to a Wiki inside its checkout.
        self.keys[1..]
            .iter()
            .find(|key| {
                key.path == held
                    || is_within(&key.path, held)
                    || (!inside_checkout && is_within(held, &key.path))
            })
            .map(|key| key.resource)
            .or(inside_checkout.then_some(ResourceKind::Checkout))
    }

    pub async fn overlaps(
        &self,
        conn: &impl ConnectionTrait,
    ) -> Result<Vec<lease::Model>, sea_orm::DbErr> {
        // On the BINARY SQLite collation, '/' (0x2f) and '0' (0x30)
        // bound the range of every descendant. Escape-free for literal paths.
        let mut candidates = Condition::any();
        for key in self.lease_keys() {
            let stem = key.trim_end_matches('/');
            let ancestors = std::iter::once(key)
                .chain(
                    key.match_indices('/')
                        .filter(|(at, _)| *at > 0)
                        .map(|(at, _)| &key[..at]),
                )
                .chain(std::iter::once("/"));
            candidates = candidates
                .add(lease::Column::WorkspaceKey.is_in(ancestors))
                .add(
                    Condition::all()
                        .add(lease::Column::WorkspaceKey.gte(format!("{stem}/")))
                        .add(lease::Column::WorkspaceKey.lt(format!("{stem}0"))),
                );
        }
        lease::Entity::find()
            .filter(lease::Column::ReleasedAt.is_null())
            .filter(candidates)
            .all(conn)
            .await
    }

    pub async fn admit(
        &self,
        tx: &DatabaseTransaction,
        access: WorkspaceAccess,
        allow_parent_foreground: Option<(&str, &str)>,
    ) -> Result<(), AppCommandError> {
        let mode = access.mode();
        let conflict = self
            .overlaps(tx)
            .await
            .map_err(db_error)?
            .into_iter()
            .filter(|row| mode == "write" || row.mode == "write")
            .filter_map(|row| {
                if allow_parent_foreground.is_some_and(|(owner, expected_holder_id)| {
                    row.holder_kind == FOREGROUND
                        && row.owner_instance == owner
                        && row.holder_id == expected_holder_id
                }) {
                    tracing::debug!(target: "codeg_lib::acp::delegation::workspace_lease",
                        holder_id = %row.holder_id,
                        workspace_key = %row.workspace_key,
                        "Delegation shares its own parent's foreground workspace lease"
                    );
                    return None;
                }
                self.conflict_resource(&row.workspace_key)
                    .map(|kind| (kind, row))
            })
            .min_by_key(|(kind, row)| (*kind, row.lease_id));
        if let Some((kind, row)) = conflict {
            return Err(self.conflict(
                kind,
                Some(&row.workspace_key),
                mode,
                &row.holder_kind,
                &row.holder_id,
                &row.mode,
            ));
        }
        Ok(())
    }

    pub fn unleased_task_conflict(
        &self,
        workspace: Option<&Self>,
        access: WorkspaceAccess,
        task_id: &str,
    ) -> Option<AppCommandError> {
        let (kind, held) = if let Some(workspace) = workspace {
            workspace
                .lease_keys()
                .filter_map(|held| self.conflict_resource(held).map(|kind| (kind, Some(held))))
                .min()?
        } else {
            // An unresolved legacy writer may still be using the requested checkout.
            (ResourceKind::Checkout, None)
        };
        Some(self.conflict(kind, held, access.mode(), DELEGATION, task_id, "write"))
    }

    fn conflict(
        &self,
        kind: ResourceKind,
        held: Option<&str>,
        mode: &str,
        holder_kind: &str,
        holder_id: &str,
        holder_mode: &str,
    ) -> AppCommandError {
        let (conflict_resource, suggestion) = kind.labels();
        let suggestion = held.map_or("wait_for_release", |_| suggestion);
        tracing::warn!(target: "codeg_lib::acp::delegation::workspace_lease",
            workspace_key = %self.key(),
            conflicting_workspace_key = ?held,
            requested_lease_mode = mode,
            %holder_mode,
            %holder_kind,
            %holder_id,
            %conflict_resource,
            "Workspace lease conflict"
        );
        DbError::WorkspaceLeaseConflict(serde_json::json!({
            "workspace_key": self.key(),
            "conflicting_workspace_key": held,
            "conflict_resource": conflict_resource,
            "lease_mode": mode,
            "holder_kind": holder_kind,
            "holder_id": holder_id,
            "holder_task_id": (holder_kind == DELEGATION).then_some(holder_id),
            "holder_mode": holder_mode,
            "suggestion": suggestion,
        }))
        .into()
    }

    pub async fn insert(
        &self,
        tx: &DatabaseTransaction,
        holder: &LeaseHolder<'_>,
        access: WorkspaceAccess,
        now: &str,
    ) -> Result<(), sea_orm::DbErr> {
        for key in self.lease_keys() {
            let row = lease::ActiveModel {
                workspace_key: Set(key.to_owned()),
                lease_group_id: Set(Some(holder.group_id.to_owned())),
                holder_kind: Set(holder.kind.to_owned()),
                holder_id: Set(holder.id.to_owned()),
                holder_task_id: Set((holder.kind == DELEGATION).then(|| holder.id.to_owned())),
                mode: Set(access.mode().to_owned()),
                owner_instance: Set(holder.owner.to_owned()),
                process_identity_json: Set(holder.process_identity_json.map(str::to_owned)),
                heartbeat_at: Set(now.to_owned()),
                created_at: Set(now.to_owned()),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            // The generated primary key is the monotonic fence, including
            // across release and reacquisition of the same workspace.
            lease::Entity::update_many()
                .col_expr(
                    lease::Column::Fence,
                    sea_orm::sea_query::Expr::value(row.lease_id),
                )
                .filter(lease::Column::LeaseId.eq(row.lease_id))
                .exec(tx)
                .await?;
        }
        Ok(())
    }
}

pub fn foreground_holder_id(conversation: Option<i32>, conn_id: &str, turn: u64) -> String {
    match conversation {
        Some(id) => format!("conv:{id}:{conn_id}:turn:{turn}"),
        None => format!("conn:{conn_id}:turn:{turn}"),
    }
}

pub(super) fn parent_foreground_holder_id(conversation_id: i32, turn_key: &str) -> Option<String> {
    let (conn_id, turn) = turn_key.rsplit_once(":turn:")?;
    let turn_number: u64 = turn.parse().ok()?;
    (!conn_id.is_empty() && turn_number.to_string() == turn)
        .then(|| foreground_holder_id(Some(conversation_id), conn_id, turn_number))
}

pub(super) struct LeaseHolder<'a> {
    pub kind: &'static str,
    pub id: &'a str,
    pub group_id: &'a str,
    pub owner: &'a str,
    pub process_identity_json: Option<&'a str>,
}

/// Ownership follows the queued ACP command, including a canceled turn whose
/// reply is still draining. A dropped in-flight command waits for driver exit.
pub struct ForegroundLease {
    ledger: Arc<DelegationLedger>,
    holder_id: String,
    group_id: Option<String>,
    pid: Arc<AtomicU32>,
    identified: bool,
    handed_off: bool,
    retain_if_unconfirmed: bool,
}

impl ForegroundLease {
    pub(super) fn new(
        ledger: Arc<DelegationLedger>,
        holder_id: String,
        group_id: String,
        pid: Arc<AtomicU32>,
        identified: bool,
    ) -> Self {
        Self {
            ledger,
            holder_id,
            group_id: Some(group_id),
            pid,
            identified,
            handed_off: false,
            retain_if_unconfirmed: false,
        }
    }

    pub fn group_id(&self) -> Option<&str> {
        self.group_id.as_deref()
    }

    pub fn set_pid(&mut self, pid: Arc<AtomicU32>) {
        self.pid = pid;
    }

    fn active_rows(&self, group: &str) -> sea_orm::UpdateMany<lease::Entity> {
        lease::Entity::update_many()
            .filter(lease::Column::LeaseGroupId.eq(group))
            .filter(lease::Column::HolderKind.eq(FOREGROUND))
            .filter(lease::Column::OwnerInstance.eq(&self.ledger.owner_id))
            .filter(lease::Column::ReleasedAt.is_null())
    }

    pub async fn bind_conversation(
        &mut self,
        conversation_id: i32,
        conn_id: &str,
        turn: u64,
    ) -> Result<(), AppCommandError> {
        let Some(group) = self.group_id() else {
            return Ok(());
        };
        let holder_id = foreground_holder_id(Some(conversation_id), conn_id, turn);
        if holder_id != self.holder_id {
            self.active_rows(group)
                .col_expr(
                    lease::Column::HolderId,
                    sea_orm::sea_query::Expr::value(&holder_id),
                )
                .exec(&self.ledger.conn)
                .await
                .map_err(db_error)?;
            self.holder_id = holder_id;
        }
        Ok(())
    }

    /// Persist the process identity or the handoff uncertainty before ACP can
    /// receive the request. PRE_HANDOFF remains reclaimable until this point.
    pub async fn identify(&mut self) -> Result<(), AppCommandError> {
        let Some(group) = self.group_id.as_deref().filter(|_| !self.identified) else {
            return Ok(());
        };
        let pid = self.pid.load(Ordering::Acquire);
        let identity = if pid == 0 {
            None
        } else {
            tokio::task::spawn_blocking(move || ExecutionIdentity::capture(pid))
                .await
                .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))??
        };
        let encoded = identity.map_or_else(
            || LAUNCHING.to_owned(),
            |id| serde_json::json!(id).to_string(),
        );
        self.active_rows(group)
            .col_expr(
                lease::Column::ProcessIdentityJson,
                sea_orm::sea_query::Expr::value(encoded),
            )
            .exec(&self.ledger.conn)
            .await
            .map_err(db_error)?;
        self.identified = identity.is_some();
        Ok(())
    }

    pub fn handed_off(&mut self) {
        self.handed_off = true;
    }

    pub fn retain_if_unconfirmed(&mut self) {
        self.retain_if_unconfirmed = true;
    }

    pub async fn finish(&mut self) {
        self.handed_off = false;
        if let Some(group) = &self.group_id {
            match self
                .ledger
                .release_foreground(group, &self.ledger.owner_id)
                .await
            {
                Ok(()) => self.group_id = None,
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::acp::delegation::workspace_lease", %error, "Foreground workspace lease release will retry")
                }
            }
        }
    }
}

impl Drop for ForegroundLease {
    fn drop(&mut self) {
        if self.handed_off && (!self.identified || self.retain_if_unconfirmed) {
            tracing::warn!(target: "codeg_lib::acp::delegation::workspace_lease", holder_id = %self.holder_id, "Retaining a foreground workspace lease without execution release proof");
            return;
        }
        let (Some(group_id), Ok(runtime)) =
            (self.group_id.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let ledger = self.ledger.clone();
        let pid = self.pid.clone();
        let handed_off = self.handed_off;
        runtime.spawn(async move {
            if handed_off {
                while pid.load(Ordering::Acquire) != 0 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            loop {
                match ledger.release_foreground(&group_id, &ledger.owner_id).await {
                    Ok(()) => break,
                    Err(error) => {
                        tracing::warn!(target: "codeg_lib::acp::delegation::workspace_lease", %error, %group_id, "Foreground workspace lease release failed");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
    }
}

pub(super) async fn begin_write(
    conn: &DatabaseConnection,
) -> Result<DatabaseTransaction, AppCommandError> {
    let tx = conn.begin().await.map_err(db_error)?;
    // Acquire the SQLite writer before checking any reservation predicate.
    // The no-op UPDATE avoids a WAL read-to-write upgrade race.
    tx.execute_unprepared("UPDATE delegation_workspace_lease SET fence = fence WHERE lease_id = 0")
        .await
        .map_err(db_error)?;
    Ok(tx)
}

fn canonical_directory(path: &Path) -> Result<PathBuf, AppCommandError> {
    let resolved = path.canonicalize().map_err(|error| {
        AppCommandError::invalid_input("The workspace must be an existing directory")
            .with_detail(error.to_string())
    })?;
    if !resolved.is_dir() {
        return Err(AppCommandError::invalid_input(
            "The workspace must be a directory",
        ));
    }
    Ok(resolved)
}

fn key(path: &Path) -> Result<String, AppCommandError> {
    #[cfg(windows)]
    let plain = crate::paths::simplify_verbatim_path(path);
    #[cfg(windows)]
    let path = plain.as_path();
    let value = path.to_str().ok_or_else(|| {
        AppCommandError::invalid_input("The canonical workspace path is not valid Unicode")
    })?;
    #[cfg(windows)]
    return Ok(windows_key(value));
    #[cfg(not(windows))]
    Ok(value.to_owned())
}

#[cfg(windows)]
fn windows_key(value: &str) -> String {
    value
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

fn is_within(parent: &str, path: &str) -> bool {
    path.strip_prefix(parent.trim_end_matches('/'))
        .is_some_and(|suffix| suffix.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_lease_requires_a_complete_parent_turn_key_for_the_exemption() {
        assert_eq!(
            parent_foreground_holder_id(12, "conn:with:colons:turn:1").as_deref(),
            Some("conv:12:conn:with:colons:turn:1")
        );
        for turn_key in ["parent", ":turn:1", "conn:turn:", "conn:turn:01"] {
            assert_eq!(parent_foreground_holder_id(12, turn_key), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn workspace_lease_windows_keys_normalize_unc_and_drive_aliases() {
        assert_eq!(
            key(Path::new(r"\\?\uNc\Srv\Share\REPO\")).unwrap(),
            "//srv/share/repo"
        );
        assert_eq!(key(Path::new(r"\\?\D:\REPO\Sub")).unwrap(), "d:/repo/sub");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn workspace_lease_canonicalizes_a_windows_junction() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("real");
        let alias = root.path().join("junction");
        std::fs::create_dir(&path).unwrap();
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&alias)
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        let original = Workspace::resolve(path, None).await.unwrap();
        assert_eq!(
            Workspace::resolve(alias, None).await.unwrap().key(),
            original.key()
        );
    }

    #[tokio::test]
    async fn workspace_lease_canonicalizes_link_aliases() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("Repo");
        std::fs::create_dir(&path).unwrap();
        #[cfg(windows)]
        let alias = root.path().join("REPO");
        #[cfg(unix)]
        let alias = {
            let alias = root.path().join("Alias");
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            alias
        };
        let original = Workspace::resolve(path, None).await.unwrap();
        assert_eq!(
            Workspace::resolve(alias, None).await.unwrap().key(),
            original.key()
        );
    }
}
