//! Path checks shared by HTTP entry points, Markdown sync and TODO delivery.
use std::path::{Component, Path, PathBuf};

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};

use crate::db::entities::folder;
use crate::db::error::DbError;

pub fn resolved_web_path(path: &Path) -> Result<PathBuf, DbError> {
    if !path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(DbError::Validation("Web path must be absolute and contain no '..'".into()));
    }
    let mut existing = path;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent().ok_or_else(|| DbError::Validation("Invalid web path".into()))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let canonical = existing.canonicalize()?;
    Ok(canonical.join(path.strip_prefix(existing).map_err(|_| DbError::Validation("Invalid web path".into()))?))
}

pub async fn ensure_web_path_allowed(
    db: &impl ConnectionTrait,
    data_dir: &Path,
    path: &Path,
) -> Result<PathBuf, DbError> {
    web_path_validator(db, data_dir).await?(path)
}

pub async fn web_path_validator(
    db: &impl ConnectionTrait,
    data_dir: &Path,
) -> Result<impl Fn(&Path) -> Result<PathBuf, DbError>, DbError> {
    let mut roots = vec![data_dir.to_path_buf()];
    let paths = folder::Entity::find()
        .filter(folder::Column::DeletedAt.is_null())
        .filter(folder::Column::Kind.eq(folder::FolderKind::Regular))
        .select_only().column(folder::Column::Path)
        .into_tuple::<String>().all(db).await?;
    roots.extend(paths.into_iter().map(PathBuf::from));
    Ok(move |path: &Path| {
        let target = resolved_web_path(path)?;
        if roots.iter().any(|root| resolved_web_path(root).is_ok_and(|root| target.starts_with(root))) { return Ok(target); }
        Err(DbError::Validation("Path is outside Codeg data and registered workspaces".into()))
    })
}
