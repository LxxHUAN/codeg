use sea_orm::{DatabaseTransaction, QuerySelect};

use super::*;
use crate::db::{
    entities::folder,
    service::conversation_service::{relocation_target, RelocateTargetPolicy},
};

pub(super) struct ProjectTarget {
    pub(super) path: PathBuf,
    folder: Option<folder::Model>,
    web_registration_root: Option<PathBuf>,
}

impl ProjectTarget {
    pub(super) async fn resolve(
        conn: &DatabaseConnection,
        data_dir: &Path,
        folder_id: Option<i32>,
        path: Option<&str>,
        web: bool,
    ) -> Result<Option<Self>, AppCommandError> {
        let path = path
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from);
        let (folder, candidates) = if let Some(id) = folder_id {
            let folder = folder::Entity::find_by_id(id)
                .one(conn)
                .await
                .map_err(DbError::from)?
                .ok_or_else(|| {
                    AppCommandError::not_found(format!("Project folder {id} does not exist"))
                })?;
            validate_folder(&folder).map_err(command_error)?;
            (Some(folder), Vec::new())
        } else if path.is_some() {
            // Path-only selection can also name a registered folder through
            // a case variant or symlink. Apply its kind/deletion policy before
            // creating a second row for the same filesystem directory.
            let candidates = folder::Entity::find()
                .all(conn)
                .await
                .map_err(DbError::from)?;
            (None, candidates)
        } else {
            return Ok(None);
        };
        let roots = if web {
            registered_project_roots(conn).await?
        } else {
            Vec::new()
        };
        let data_dir = data_dir.to_owned();
        run_blocking(move || {
            let supplied = path.as_deref().map(canonical_workspace).transpose()?;
            let (path, folder) = if let Some(folder) = folder {
                let path = canonical_workspace(Path::new(&folder.path))?;
                if supplied.is_some_and(|supplied| supplied != path) {
                    return Err(DbError::Validation(
                        "Workspace path does not match the registered project folder".into(),
                    ));
                }
                (path, Some(folder))
            } else {
                let Some(path) = supplied else {
                    return Ok(None);
                };
                let folder = folder_matching_path(candidates, &path)?;
                (path, folder)
            };
            if is_internal_project_dir(&data_dir, &path)? {
                return Err(DbError::Validation(
                    "Project folder must be outside Codeg's internal chat directories".into(),
                ));
            }
            let web_registration_root = roots.into_iter().find(|root| {
                normalized_existing_prefix(root).is_ok_and(|root| path.starts_with(root))
            });
            Ok(Some(Self {
                path,
                folder,
                web_registration_root,
            }))
        })
        .await
    }

    pub(super) fn folder_id(&self) -> Option<i32> {
        self.folder.as_ref().map(|folder| folder.id)
    }

    /// Recheck existing folders and Web roots after the caller takes SQLite's writer lock.
    pub(super) async fn register(
        &self,
        txn: &DatabaseTransaction,
        web: bool,
    ) -> Result<i32, AppCommandError> {
        if let Some(expected) = &self.folder {
            let target =
                relocation_target(txn, expected.id, RelocateTargetPolicy::AnyRegular).await?;
            if target.is_some_and(|row| row.path == expected.path) {
                return Ok(expected.id);
            }
            return Err(AppCommandError::invalid_input(
                "The target project folder changed",
            ));
        }
        let path = wire_path(&self.path).map_err(command_error)?;
        if let Some(row) = folder::Entity::find()
            .filter(folder::Column::Path.eq(&path))
            .filter(folder::Column::DeletedAt.is_null())
            .one(txn)
            .await
            .map_err(DbError::from)?
        {
            validate_folder(&row).map_err(command_error)?;
            return Ok(row.id);
        }
        if web {
            let roots = registered_project_roots(txn).await?;
            if !self
                .web_registration_root
                .as_ref()
                .is_some_and(|authorized| roots.contains(authorized))
            {
                return Err(AppCommandError::permission_denied(
                    "Project directory is outside registered project workspaces",
                ));
            }
        }
        // The existing background registration path always inserts closed.
        Ok(folder_service::ensure_folder_for_path(txn, &path).await?.id)
    }
}

fn folder_matching_path(
    candidates: Vec<folder::Model>,
    path: &Path,
) -> Result<Option<folder::Model>, DbError> {
    let mut matches = None;
    for row in candidates.into_iter().filter(|row| {
        canonical_workspace(Path::new(&row.path)).is_ok_and(|registered| registered == path)
    }) {
        validate_folder(&row)?;
        if matches
            .as_ref()
            .is_none_or(|previous: &folder::Model| row.id < previous.id)
        {
            matches = Some(row);
        }
    }
    Ok(matches)
}

fn validate_folder(folder: &folder::Model) -> Result<(), DbError> {
    if RelocateTargetPolicy::AnyRegular.allows(folder) {
        Ok(())
    } else {
        Err(DbError::Validation(
            "Target must be a live regular project folder".into(),
        ))
    }
}

pub(super) fn is_internal_project_dir(data_dir: &Path, path: &Path) -> Result<bool, DbError> {
    for name in ["group-chats", "chat-sessions"] {
        if path.starts_with(normalized_existing_prefix(&data_dir.join(name))?) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn registered_project_roots(
    conn: &impl ConnectionTrait,
) -> Result<Vec<PathBuf>, AppCommandError> {
    let mut roots = folder::Entity::find()
        .filter(folder::Column::DeletedAt.is_null())
        .filter(folder::Column::Kind.eq(folder::FolderKind::Regular))
        .select_only()
        .column(folder::Column::Path)
        .into_tuple::<String>()
        .all(conn)
        .await
        .map_err(DbError::from)?
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Only legacy room sources can use the internal chat directories.
pub(super) async fn authorize_web_projects(
    roots: &[PathBuf],
    paths: Vec<PathBuf>,
    legacy_data_dir: Option<&Path>,
) -> Result<(), AppCommandError> {
    let roots = roots.to_vec();
    let legacy_data_dir = legacy_data_dir.map(Path::to_owned);
    let allowed = run_blocking(move || {
        let roots: Vec<_> = roots
            .iter()
            .filter_map(|root| normalized_existing_prefix(root).ok())
            .collect();
        for path in paths {
            let path = canonical_workspace(&path)?;
            if roots.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            if let Some(data_dir) = &legacy_data_dir {
                if is_internal_project_dir(data_dir, &path)? {
                    continue;
                }
            }
            return Ok(false);
        }
        Ok(true)
    })
    .await?;
    if allowed {
        Ok(())
    } else {
        Err(AppCommandError::permission_denied(
            "Project directory is outside registered project workspaces",
        ))
    }
}
