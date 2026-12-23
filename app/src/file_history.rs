use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::folder_watch::FolderChanges;
use crate::transfer::{self, FileOperationResult, RecycleItem};
use crate::util::file_name_of;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Direction {
    Undo,
    Redo,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Undo => "撤销",
            Self::Redo => "重做",
        }
    }
}

#[derive(Clone, Debug)]
enum Change {
    Move {
        from: PathBuf,
        to: PathBuf,
        identity: Option<FileIdentity>,
    },
    Copy {
        path: PathBuf,
        recycled: Option<RecycleItem>,
        identity: Option<FileIdentity>,
    },
    Delete {
        path: PathBuf,
        recycled: Option<RecycleItem>,
        identity: Option<FileIdentity>,
    },
    CreateDirectory {
        path: PathBuf,
        identity: Option<FileIdentity>,
    },
}

impl Change {
    fn path(&self) -> &Path {
        match self {
            Self::Move { to, .. } => to,
            Self::Copy { path, .. }
            | Self::Delete { path, .. }
            | Self::CreateDirectory { path, .. } => path,
        }
    }

    fn apply(
        &mut self,
        direction: Direction,
        result: &mut FileOperationResult,
        changes: &mut FolderChanges,
    ) -> anyhow::Result<()> {
        changes.merge(FolderChanges::path(self.path().to_owned()));
        match self {
            Self::Move { from, to, identity } => {
                changes.merge(FolderChanges::path(from.clone()));
                let (source, destination) = match direction {
                    Direction::Undo => (to, from),
                    Direction::Redo => (from, to),
                };
                verify_identity(source, *identity)?;
                transfer::move_exact(source, destination)?;
                *identity = file_identity(destination);
                result.moves.push((source.clone(), destination.clone()));
            }
            Self::Copy {
                path,
                recycled,
                identity,
            }
            | Self::Delete {
                path,
                recycled,
                identity,
            } => {
                if let Some(item) = recycled {
                    transfer::restore_recycled(item, path)?;
                    *recycled = None;
                    *identity = file_identity(path);
                } else {
                    verify_identity(path, *identity)?;
                    *recycled = Some(transfer::recycle_for_history(path.clone())?);
                }
            }
            Self::CreateDirectory { path, identity } => match direction {
                Direction::Undo => {
                    verify_identity(path, *identity)?;
                    std::fs::remove_dir(path)?;
                }
                Direction::Redo => {
                    std::fs::create_dir(&path)?;
                    *identity = file_identity(path);
                }
            },
        }
        result.count += 1;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileIdentity {
    #[cfg(windows)]
    Windows {
        volume: u32,
        index: u64,
    },
    #[cfg(unix)]
    Unix {
        dev: u64,
        ino: u64,
    },
    Created(SystemTime),
}

pub(crate) fn file_identity(path: &Path) -> Option<FileIdentity> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        };

        if let Ok(file) = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0 {
                let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
                if index != 0 {
                    return Some(FileIdentity::Windows {
                        volume: info.dwVolumeSerialNumber,
                        index,
                    });
                }
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = path.symlink_metadata() {
            return Some(FileIdentity::Unix {
                dev: meta.dev(),
                ino: meta.ino(),
            });
        }
    }
    path.symlink_metadata()
        .and_then(|meta| meta.created())
        .ok()
        .map(FileIdentity::Created)
}

fn verify_identity(path: &Path, expected: Option<FileIdentity>) -> anyhow::Result<()> {
    if let Some(expected) = expected {
        anyhow::ensure!(file_identity(path) == Some(expected), "项目已被移除或替换");
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    action: &'static str,
    changes: Vec<Change>,
}

impl Entry {
    pub fn transfer(action: &'static str, result: &FileOperationResult) -> Self {
        let changes = result.created_dirs.iter().map(|path| Change::CreateDirectory {
                path: path.clone(), identity: file_identity(path),
            })
            .chain(result.moves.iter().map(|(from, to)| Change::Move {
                from: from.clone(),
                to: to.clone(),
                identity: file_identity(to),
            }))
            .chain(result.copies.iter().map(|path| Change::Copy {
                path: path.clone(),
                recycled: None,
                identity: file_identity(path),
            }))
            .chain(result.recycled.iter().map(|(path, item)| Change::Delete {
                path: path.clone(),
                recycled: Some(item.clone()),
                identity: None,
            }))
            .collect();
        Self { action, changes }
    }

    pub fn created(path: PathBuf) -> Self {
        let identity = file_identity(&path);
        Self {
            action: "新建文件夹",
            changes: vec![Change::CreateDirectory { path, identity }],
        }
    }

    pub fn description(&self) -> String {
        match self.changes.as_slice() {
            [] => String::new(),
            [Change::Move { from, to, .. }] if self.action == "重命名" => {
                format!("重命名 {} → {}", file_name_of(from), file_name_of(to))
            }
            [Change::Move { from, to, .. }] => {
                let folder = to.parent().map(file_name_of).unwrap_or_default();
                format!("{} {} 到 {}", self.action, file_name_of(from), folder)
            }
            [change] => format!("{} {}", self.action, file_name_of(change.path())),
            changes => {
                let location = changes[0].path().parent();
                if matches!(self.action, "移动" | "收录" | "复制")
                    && let Some(folder) = location
                    && changes
                        .iter()
                        .all(|change| change.path().parent() == location)
                {
                    format!(
                        "{} {} 个项目到 {}",
                        self.action,
                        changes.len(),
                        file_name_of(folder)
                    )
                } else {
                    format!("{} {} 个项目", self.action, changes.len())
                }
            }
        }
    }

    pub fn replay(
        mut self,
        direction: Direction,
        changes: &mut FolderChanges,
    ) -> (FileOperationResult, Replay) {
        if matches!(direction, Direction::Undo) {
            self.changes.reverse();
        }
        let mut result = FileOperationResult::default();
        for change in &mut self.changes {
            if let Err(error) = change.apply(direction, &mut result, changes) {
                result.error = Some(format!(
                    "{}「{}」失败：{error}",
                    direction.label(),
                    file_name_of(change.path())
                ));
                break;
            }
        }
        let mut remaining = self.changes.split_off(result.count);
        if matches!(direction, Direction::Undo) {
            self.changes.reverse();
            remaining.reverse();
        }
        let remaining = Entry {
            action: self.action,
            changes: remaining,
        };
        let replay = Replay {
            direction,
            completed: self,
            remaining,
        };
        (result, replay)
    }
}

#[derive(Debug)]
pub(crate) struct Replay {
    pub direction: Direction,
    completed: Entry,
    remaining: Entry,
}

impl Replay {
    pub fn is_intake(&self) -> bool { self.completed.action == "收录" }
}

#[derive(Default)]
pub(super) struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
}

const MAX_HISTORY_ENTRIES: usize = 100;

impl History {
    pub fn description(&self, direction: Direction) -> String {
        let stack = match direction {
            Direction::Undo => &self.undo,
            Direction::Redo => &self.redo,
        };
        stack.last().map(Entry::description).unwrap_or_default()
    }

    pub fn record(&mut self, entry: Entry, changed: bool) {
        if changed {
            self.redo.clear();
        }
        if !entry.changes.is_empty() {
            Self::push_bounded(&mut self.undo, entry);
        }
    }

    pub fn restore(&mut self, direction: Direction, entry: Entry) {
        if !entry.changes.is_empty() {
            Self::push_bounded(self.stack(direction), entry);
        }
    }

    fn push_bounded(stack: &mut Vec<Entry>, entry: Entry) {
        if stack.len() >= MAX_HISTORY_ENTRIES {
            let excess = stack.len() + 1 - MAX_HISTORY_ENTRIES;
            stack.drain(0..excess);
        }
        stack.push(entry);
    }

    pub fn take(&mut self, direction: Direction) -> Option<Entry> {
        self.stack(direction).pop()
    }

    pub fn finish(&mut self, replay: Replay) {
        let other = match replay.direction {
            Direction::Undo => Direction::Redo,
            Direction::Redo => Direction::Undo,
        };
        self.restore(replay.direction, replay.remaining);
        self.restore(other, replay.completed);
    }

    fn stack(&mut self, direction: Direction) -> &mut Vec<Entry> {
        match direction {
            Direction::Undo => &mut self.undo,
            Direction::Redo => &mut self.redo,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_undo_checks_for_collisions_and_replays_the_exact_name() {
        let temp = tempfile::tempdir().unwrap();
        let from = temp.path().join("source.png");
        let to = temp.path().join("collision-renamed.png");
        std::fs::write(&to, b"moved").unwrap();
        let result = FileOperationResult {
            count: 1,
            moves: vec![(from.clone(), to.clone())],
            ..Default::default()
        };
        let mut history = History::default();
        history.record(Entry::transfer("移动", &result), true);
        let replay = |history: &mut History, direction| {
            let (result, outcome) = history
                .take(direction)
                .unwrap()
                .replay(direction, &mut FolderChanges::default());
            history.finish(outcome);
            result
        };

        std::fs::write(&from, b"other").unwrap();
        assert!(replay(&mut history, Direction::Undo).error.is_some());
        assert!(history.description(Direction::Redo).is_empty());
        assert_eq!(std::fs::read(&from).unwrap(), b"other");

        std::fs::remove_file(&from).unwrap();
        assert_eq!(replay(&mut history, Direction::Undo).count, 1);
        assert_eq!(std::fs::read(&from).unwrap(), b"moved");
        assert_eq!(replay(&mut history, Direction::Redo).count, 1);
        assert_eq!(std::fs::read(&to).unwrap(), b"moved");
    }
}
