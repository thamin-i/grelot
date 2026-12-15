use std::{
    fs::{self, DirBuilder, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path},
};

const DENIED: io::ErrorKind = io::ErrorKind::PermissionDenied;

#[allow(unsafe_code)]
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions and takes no pointers.
    unsafe { libc::geteuid() }
}

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn ensure(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(DENIED.into()) }
}

fn safe_file(meta: &Metadata) -> bool {
    meta.is_file() && meta.uid() == uid() && meta.mode() & 0o7777 == 0o600 && meta.nlink() == 1
}

pub(super) fn check_sidecars(path: &Path) -> io::Result<()> {
    for name in [
        "pending.sqlite3-journal",
        "pending.sqlite3-wal",
        "pending.sqlite3-shm",
    ] {
        if let Some(meta) = metadata(&path.with_file_name(name))? {
            ensure(name.ends_with("-journal") && safe_file(&meta))?;
        }
    }
    Ok(())
}

pub(super) fn prepare(path: &Path, create: bool) -> io::Result<bool> {
    let dir = path.parent().ok_or(DENIED)?;
    ensure(
        dir.is_absolute()
            && dir
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
    )?;
    for ancestor in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = match metadata(ancestor)? {
            Some(meta) => meta,
            None if create => {
                match DirBuilder::new().mode(0o700).create(ancestor) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
                fs::symlink_metadata(ancestor)?
            }
            None => return Ok(false),
        };
        let mode = meta.mode();
        ensure(
            meta.is_dir()
                && if ancestor == dir {
                    meta.uid() == uid() && mode & 0o7777 == 0o700
                } else {
                    (meta.uid() == 0 || meta.uid() == uid())
                        && (mode & 0o022 == 0 || mode & 0o1000 != 0)
                },
        )?;
    }
    check_sidecars(path)?;
    if let Some(meta) = metadata(path)? {
        ensure(safe_file(&meta))?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let opened = file.metadata()?;
        ensure(safe_file(&opened) && (meta.dev(), meta.ino()) == (opened.dev(), opened.ino()))?;
        if opened.len() > 0 {
            let mut header = [0; 100];
            file.read_exact(&mut header)?;
            // Reject WAL-format and future schemas before SQLite can recover or modify them.
            ensure(
                header.starts_with(b"SQLite format 3\0")
                    && header[18..20] == [1, 1]
                    && u32::from_be_bytes(header[60..64].try_into().unwrap()) <= 1,
            )?;
        }
    } else if create {
        // An orphaned journal has no known database to recover.
        ensure(metadata(&path.with_file_name("pending.sqlite3-journal"))?.is_none())?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        ensure(safe_file(&file.metadata()?))?;
    } else {
        ensure(metadata(&path.with_file_name("pending.sqlite3-journal"))?.is_none())?;
        return Ok(false);
    }
    Ok(true)
}
