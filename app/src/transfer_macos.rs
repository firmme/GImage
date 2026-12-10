use std::ffi::{CStr, CString, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use anyhow::{Context, Result, ensure};
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{NSFileManager, NSURL};

use super::FileOperationResult;

#[derive(Clone, Debug)]
pub struct RecycleItem(PathBuf);

fn file_url(path: &Path, is_directory: bool) -> Result<Retained<NSURL>> {
    let path = std::path::absolute(path)?;
    let bytes = CString::new(path.as_os_str().as_bytes())?;
    // Foundation copies the NUL-terminated file-system representation.
    Ok(unsafe {
        NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
            NonNull::new_unchecked(bytes.as_ptr().cast_mut()),
            is_directory,
            None,
        )
    })
}

pub fn recycle_for_history(path: PathBuf) -> Result<RecycleItem> {
    autoreleasepool(|_| {
        let url = file_url(&path, path.symlink_metadata()?.is_dir())?;
        let mut trashed = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut trashed))
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let trashed = trashed.context("系统未返回废纸篓路径")?;
        // The file URL owns the NUL-terminated path. Copy it before dropping the URL.
        let bytes = unsafe { CStr::from_ptr(trashed.fileSystemRepresentation().as_ptr()) };
        Ok(RecycleItem(
            OsString::from_vec(bytes.to_bytes().to_vec()).into(),
        ))
    })
}

pub fn restore_recycled(item: &RecycleItem, path: &Path) -> Result<()> {
    move_exact(&item.0, path)
}

pub fn move_exact(from: &Path, to: &Path) -> Result<()> {
    match crate::native::rename_without_replace(from, to) {
        // Some shares reject RENAME_EXCL. Foundation's copy refuses an occupied
        // destination, and the source is removed only after that copy succeeds.
        Err(error) if exclusive_rename_unsupported(&error) => autoreleasepool(|_| {
            let (from, to) = transfer_urls(from, to)?;
            let manager = NSFileManager::defaultManager();
            manager
                .copyItemAtURL_toURL_error(&from, &to)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            manager
                .removeItemAtURL_error(&from)
                .map_err(|error| anyhow::anyhow!("已复制到目标，但无法完整删除源项目：{error}"))
        }),
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => autoreleasepool(|_| {
            let (from, to) = transfer_urls(from, to)?;
            NSFileManager::defaultManager()
                .moveItemAtURL_toURL_error(&from, &to)
                .map_err(|error| anyhow::anyhow!("{error}"))
        }),
        result => Ok(result?),
    }
}

fn exclusive_rename_unsupported(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP))
}

fn transfer_urls(from: &Path, to: &Path) -> Result<(Retained<NSURL>, Retained<NSURL>)> {
    let is_directory = from.symlink_metadata()?.is_dir();
    Ok((file_url(from, is_directory)?, file_url(to, is_directory)?))
}

fn copy_item(from: &Path, to: &Path) -> Result<()> {
    autoreleasepool(|_| {
        let (from, to) = transfer_urls(from, to)?;
        NSFileManager::defaultManager()
            .copyItemAtURL_toURL_error(&from, &to)
            .map_err(|error| anyhow::anyhow!("{error}"))
    })
}

fn copy_exact(from: &Path, to: &Path) -> Result<()> {
    // Stage the copy on the destination volume and publish it without overwriting.
    let stage = tempfile::tempdir_in(to.parent().context("目标目录不可用")?)?;
    let staged = stage.path().join("item");
    copy_item(from, &staged)?;
    match crate::native::rename_without_replace(&staged, to) {
        Err(error) if exclusive_rename_unsupported(&error) => copy_item(&staged, to),
        result => Ok(result?),
    }
}

pub fn file_operation(
    paths: Vec<PathBuf>,
    target: Option<PathBuf>,
    moving: bool,
) -> FileOperationResult {
    let mut result = FileOperationResult::default();
    let run = || -> Result<()> {
        let target = target.as_deref().map(Path::canonicalize).transpose()?;
        let mut seen = std::collections::HashSet::new();
        for path in paths {
            let path = std::path::absolute(path)?;
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(target) = &target {
                if path.symlink_metadata()?.is_dir() {
                    ensure!(
                        !target.starts_with(path.canonicalize()?),
                        "不能将目录放入自身或其子目录。"
                    );
                }
                let name = path.file_name().context("无法获取文件名")?;
                let destination = target.join(name);
                if moving {
                    if path.parent().context("源目录不可用")?.canonicalize()? == *target {
                        continue;
                    }
                    move_exact(&path, &destination)?;
                    result.moves.push((path, destination));
                } else {
                    copy_exact(&path, &destination)?;
                    result.copies.push(destination);
                }
            } else {
                let item = recycle_for_history(path.clone())?;
                result.recycled.push((path, item));
            }
            result.count += 1;
        }
        Ok(())
    };
    if let Err(error) = run() {
        result.error = Some(error.to_string());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root() -> io::Result<tempfile::TempDir> {
        match std::env::var_os("GIMAGE_SMB_TEST_ROOT") {
            Some(root) => tempfile::tempdir_in(root),
            None => tempfile::tempdir(),
        }
    }

    #[test]
    fn copies_and_moves_a_file() -> Result<()> {
        let root = test_root()?;
        let source = root.path().join("示例.png");
        std::fs::write(&source, b"original")?;
        let destination = root.path().join("output");
        std::fs::create_dir(&destination)?;
        let copied = file_operation(vec![source.clone()], Some(destination.clone()), false);
        assert_eq!(copied.count, 1, "{:?}", copied.error);
        assert_eq!(std::fs::read(&source)?, b"original");
        assert_eq!(std::fs::read(&copied.copies[0])?, b"original");
        std::fs::remove_file(&copied.copies[0])?;

        let moved = file_operation(vec![source.clone()], Some(destination), true);
        assert_eq!(moved.count, 1, "{:?}", moved.error);
        assert!(!source.exists());
        assert_eq!(std::fs::read(&moved.moves[0].1)?, b"original");

        move_exact(&moved.moves[0].1, &source)?;
        assert_eq!(std::fs::read(&source)?, b"original");
        assert!(!moved.moves[0].1.exists());
        Ok(())
    }

    #[test]
    fn existing_destination_survives_copy_and_move() -> Result<()> {
        let root = test_root()?;
        let source = root.path().join("image.png");
        let destination = root.path().join("output");
        let existing = destination.join("image.png");
        std::fs::create_dir(&destination)?;
        std::fs::write(&source, b"source")?;
        std::fs::write(&existing, b"existing")?;
        for moving in [false, true] {
            let result = file_operation(vec![source.clone()], Some(destination.clone()), moving);
            assert_eq!(result.count, 0);
            assert!(result.error.is_some());
            assert_eq!(std::fs::read(&source)?, b"source");
            assert_eq!(std::fs::read(&existing)?, b"existing");
            assert_eq!(destination.read_dir()?.count(), 1);
        }
        Ok(())
    }
}
