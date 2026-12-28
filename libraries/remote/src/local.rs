// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Exact-name local I/O for transfer workers.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::unix::ffi::OsStrExt,
    sync::Arc,
};

use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, CWD, FileType, Mode, OFlags, Stat},
    io::Errno,
};
use serde::Serialize;

use crate::{BytePath, DeleteOutcome, ProviderError, RenameMode, RenameOutcome, Result};

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);
const FILE: OFlags = OFlags::CLOEXEC
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

pub fn io_code(error: io::Error) -> ProviderError {
    error
        .raw_os_error()
        .map(Errno::from_raw_os_error)
        .map_or(ProviderError::Io, errno_code)
}

fn errno_code(error: Errno) -> ProviderError {
    match error {
        Errno::NOENT => ProviderError::NotFound,
        Errno::EXIST => ProviderError::Exists,
        Errno::ACCESS | Errno::PERM | Errno::ROFS => ProviderError::Permission,
        Errno::NOSPC | Errno::DQUOT => ProviderError::NoSpace,
        Errno::NOTEMPTY => ProviderError::NotEmpty,
        Errno::LOOP | Errno::NOTDIR => ProviderError::Unsupported,
        Errno::NAMETOOLONG => ProviderError::PathUnrepresentable,
        _ => ProviderError::Io,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Stamp {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub size: String,
    pub mtime_utc: String,
    pub device: String,
    pub inode: String,
    pub changed: String,
}

impl Stamp {
    fn new(stat: Stat) -> Self {
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => "file",
            FileType::Directory => "directory",
            FileType::Symlink => "symlink",
            _ => "other",
        };
        let time = datetime::DateTime::from_timestamp(stat.st_mtime, stat.st_mtime_nsec as u32);
        Self {
            kind,
            size: stat.st_size.to_string(),
            mtime_utc: time.map_or_else(String::new, |time| time.to_rfc3339()),
            device: stat.st_dev.to_string(),
            inode: stat.st_ino.to_string(),
            changed: format!("{}.{}", stat.st_ctime, stat.st_ctime_nsec),
        }
    }

    pub fn file(file: &File) -> Result<Self> {
        fs::fstat(file).map(Self::new).map_err(errno_code)
    }
}

pub struct Entry {
    parent: Arc<OwnedFd>,
    name: OsString,
}

impl Entry {
    pub fn open(path: &BytePath) -> Result<Self> {
        let (parent, name) = path.as_bytes().rsplit_once_byte().unwrap_or((b"/", b"."));
        let mut fd = fs::openat(CWD, "/", DIR, Mode::empty()).map_err(errno_code)?;
        for segment in parent
            .split(|&byte| byte == b'/')
            .filter(|segment| !segment.is_empty())
        {
            fd = fs::openat(&fd, OsStr::from_bytes(segment), DIR, Mode::empty())
                .map_err(errno_code)?;
        }
        Ok(Self {
            parent: Arc::new(fd),
            name: OsStr::from_bytes(name).into(),
        })
    }

    pub fn sibling(&self, path: &BytePath) -> Result<Self> {
        let (_, name) = path
            .as_bytes()
            .rsplit_once_byte()
            .ok_or(ProviderError::Argument)?;
        Ok(Self {
            parent: Arc::clone(&self.parent),
            name: OsStr::from_bytes(name).into(),
        })
    }

    pub fn stat(&self) -> Result<Stamp> {
        fs::statat(&*self.parent, &self.name, AtFlags::SYMLINK_NOFOLLOW)
            .map(Stamp::new)
            .map_err(errno_code)
    }

    pub fn read(&self) -> Result<File> {
        self.open_file(OFlags::RDONLY)
    }

    pub fn create_partial(&self) -> Result<File> {
        self.open_file(OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)
    }

    pub fn open_partial(&self) -> Result<File> {
        self.open_file(OFlags::RDWR)
    }

    fn open_file(&self, access: OFlags) -> Result<File> {
        let file = File::from(
            fs::openat(
                &*self.parent,
                &self.name,
                FILE | access,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(errno_code)?,
        );
        if Stamp::file(&file)?.kind != "file" {
            return Err(ProviderError::Unsupported);
        }
        Ok(file)
    }

    pub fn sync_parent(&self) -> Result<()> {
        fs::fsync(&*self.parent).map_err(errno_code)
    }

    pub fn mkdir(&self) -> Result<()> {
        match fs::mkdirat(&*self.parent, &self.name, Mode::RWXU) {
            Ok(()) => self.sync_parent(),
            Err(Errno::EXIST) if self.stat()?.kind == "directory" => self.sync_parent(),
            Err(error) => Err(errno_code(error)),
        }
    }

    pub fn visit_names(&self, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let child =
            fs::openat(&*self.parent, &self.name, DIR, Mode::empty()).map_err(errno_code)?;
        for entry in fs::Dir::read_from(&child).map_err(errno_code)? {
            let entry = entry.map_err(errno_code)?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                visit(name)?;
            }
        }
        Ok(())
    }

    pub fn delete(&self, directory: bool) -> Result<DeleteOutcome> {
        if self.name == "." {
            return Err(ProviderError::Permission);
        }
        let flags = if directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match fs::unlinkat(&*self.parent, &self.name, flags) {
            Ok(()) => {
                self.sync_parent()?;
                Ok(DeleteOutcome::Deleted)
            }
            Err(Errno::NOENT) => Ok(DeleteOutcome::NotFound),
            Err(Errno::NOTEMPTY | Errno::EXIST) => Ok(DeleteOutcome::NotEmpty),
            Err(error) => Err(errno_code(error)),
        }
    }

    pub fn publish(&self, target: &Self, mode: RenameMode) -> Result<RenameOutcome> {
        let result = match mode {
            #[cfg(target_os = "linux")]
            RenameMode::NoClobber => fs::renameat_with(
                &*self.parent,
                &self.name,
                &*target.parent,
                &target.name,
                fs::RenameFlags::NOREPLACE,
            ),
            #[cfg(not(target_os = "linux"))]
            RenameMode::NoClobber => return Ok(RenameOutcome::Unsupported),
            RenameMode::AtomicReplace | RenameMode::Plain => {
                fs::renameat(&*self.parent, &self.name, &*target.parent, &target.name)
            }
        };
        match result {
            Ok(()) => Ok(RenameOutcome::Renamed),
            Err(Errno::EXIST) => Ok(RenameOutcome::TargetExists),
            Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => Ok(RenameOutcome::PermissionDenied),
            Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => Ok(RenameOutcome::Unsupported),
            Err(Errno::NOENT) => Ok(RenameOutcome::Unknown),
            Err(error) => Err(errno_code(error)),
        }
    }
}

trait SplitByte {
    fn rsplit_once_byte(&self) -> Option<(&[u8], &[u8])>;
}

impl SplitByte for [u8] {
    fn rsplit_once_byte(&self) -> Option<(&[u8], &[u8])> {
        let split = self.iter().rposition(|&byte| byte == b'/')?;
        let (parent, suffix) = self.split_at(split);
        let name = &suffix[1..];
        (!name.is_empty()).then_some((parent, name))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn mkdir_retry_syncs_an_existing_directory() {
        struct TempDirectory(std::path::PathBuf);
        impl Drop for TempDirectory {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!("remote-mkdir-retry-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let root = TempDirectory(path);
        // A Linux O_PATH descriptor permits mkdirat and statat but refuses fsync.
        let parent = fs::openat(
            CWD,
            &root.0,
            OFlags::PATH | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let entry = Entry {
            parent: Arc::new(parent),
            name: "folder".into(),
        };
        assert_eq!(entry.mkdir(), Err(ProviderError::Io));
        assert!(root.0.join("folder").is_dir());
        assert_eq!(entry.mkdir(), Err(ProviderError::Io));
    }
}
