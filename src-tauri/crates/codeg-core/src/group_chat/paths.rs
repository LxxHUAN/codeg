//! Validated creation of paths shared by conversations and group rooms.
use std::{fs::{self, Metadata}, io::ErrorKind, path::{Component,Path,PathBuf}};
#[cfg(windows)]
use std::fs::File;
use crate::db::error::DbError;
pub fn missing<T>(result: Result<T, impl Into<DbError>>) -> Result<Option<T>, DbError> {
    match result.map_err(Into::into) {
        Ok(value) => Ok(Some(value)),
        Err(DbError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn validate_absolute_path(path: &Path) -> Result<(), DbError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(DbError::Validation(
            "Wiki paths must be absolute and contain no '..'".into(),
        ));
    }
    #[cfg(windows)]
    for component in path.components() {
        use std::path::Prefix;
        match component {
            Component::Prefix(prefix)
                if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)) =>
            {
                return Err(DbError::Validation(
                    "Expected a filesystem path for the Wiki".into(),
                ));
            }
            Component::Normal(name) if name.to_string_lossy().contains(':') => {
                return Err(DbError::Validation(
                    "Expected a directory path for the Wiki".into(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn is_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // Directory junctions are reparse points even when is_symlink() is false.
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn checked_entry(path: &Path) -> Result<(PathBuf, Metadata), DbError> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) {
        return Err(DbError::Validation(
            "Symbolic links are not allowed here".into(),
        ));
    }
    Ok((path.canonicalize()?, meta))
}

pub fn check_canonical_directory(path: &Path) -> Result<(), DbError> {
    let (resolved, meta) = checked_entry(path)?;
    if resolved != path {
        return Err(DbError::Validation(
            "Path no longer matches its canonical location".into(),
        ));
    }
    if !meta.is_dir() {
        return Err(DbError::Validation("Expected a directory".into()));
    }
    Ok(())
}

pub fn checked_child_entry(path: &Path) -> Result<(PathBuf, Metadata), DbError> {
    let (resolved, meta) = checked_entry(path)?;
    if resolved.parent() != path.parent() {
        return Err(DbError::Validation(
            "Path escapes its parent directory".into(),
        ));
    }
    Ok((resolved, meta))
}

pub struct DirectoryGuard {
    #[cfg(windows)]
    _ancestors: Vec<File>,
}

pub fn guard_directory(path: &Path) -> Result<DirectoryGuard, DbError> {
    validate_absolute_path(path)?;
    #[cfg(windows)]
    let ancestors = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        };

        // Prevent a directory from being moved or replaced while using its path.
        let mut paths: Vec<_> = path.ancestors().take_while(|p| p.is_absolute()).collect();
        let mut handles = Vec::with_capacity(paths.len());
        while let Some(ancestor) = paths.pop() {
            let handle = File::options()
                .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(ancestor)?;
            let meta = handle.metadata()?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(DbError::Validation("Expected a real directory".into()));
            }
            handles.push(handle);
        }
        handles
    };
    check_canonical_directory(path)?;
    Ok(DirectoryGuard {
        #[cfg(windows)]
        _ancestors: ancestors,
    })
}

// `root` is an expected canonical directory, and `relative` is confined to it.
pub fn checked_child(
    root: &Path,
    relative: &Path,
    create_dirs: bool,
) -> Result<(PathBuf, Metadata), DbError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(DbError::Validation("Expected a child path".into()));
    }
    check_canonical_directory(root)?;
    let mut path = root.to_path_buf();
    let mut metadata = None;
    let mut components = relative.iter().peekable();
    while let Some(component) = components.next() {
        let child = path.join(component);
        let (resolved, meta) = if create_dirs {
            let _parent = guard_directory(&path)?;
            match missing(checked_child_entry(&child))? {
                Some(meta) => meta,
                None => {
                    match fs::create_dir(&child) {
                        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                    checked_child_entry(&child)?
                }
            }
        } else {
            checked_child_entry(&child)?
        };
        if (create_dirs || components.peek().is_some()) && !meta.is_dir() {
            return Err(DbError::Validation("Expected a directory".into()));
        }
        path = resolved;
        metadata = Some(meta);
    }
    let meta = metadata.ok_or_else(|| DbError::Validation("Expected a child path".into()))?;
    Ok((path, meta))
}

pub fn checked_dir(root: &Path, relative: &Path, create: bool) -> Result<PathBuf, DbError> {
    let (path, meta) = checked_child(root, relative, create)?;
    if !meta.is_dir() {
        return Err(DbError::Validation("Expected a directory".into()));
    }
    Ok(path)
}
