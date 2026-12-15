use super::{Failure, INPUT, Result};
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceKey {
    pub device: u64,
    pub inode: u64,
}

pub fn local(name: &str) -> Option<PathBuf> {
    if name.contains('\0') || name.starts_with("//") {
        return None;
    }
    if Path::new(name).is_absolute() {
        return safe(Path::new(name)).then(|| name.into());
    }
    let (scheme, address) = name.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") || address.starts_with("////") || address.contains('\\')
    {
        return None;
    }
    let url = url::Url::parse(name).ok()?;
    if url.scheme() != "file"
        || url.host_str().is_some_and(|host| host != "localhost")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let lexical = name.to_ascii_lowercase().replace("%2e", ".");
    if lexical.split('/').any(|part| part == "..") {
        return None;
    }
    let path = url.to_file_path().ok()?;
    safe(&path).then_some(path)
}
pub fn safe(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_bytes().starts_with(b"//")
        && !path.components().any(|c| matches!(c, Component::ParentDir))
}
pub fn name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}
pub fn relative(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && value.split('/').all(name)
}

fn pin(path: &Path) -> Result<File> {
    if !safe(path) {
        return Err(Failure::Local);
    }
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| Failure::Local)?;
    if !handle.metadata().is_ok_and(|m| m.is_file()) {
        return Err(Failure::Local);
    }
    Ok(handle)
}
pub fn regular(path: &Path) -> bool {
    pin(path).is_ok()
}

pub fn read(path: &Path, max: usize) -> Result<(Vec<u8>, SourceKey)> {
    // O_PATH validates the inode without opening a device or waiting on a
    // FIFO. Reopen that pinned regular inode, not the sender's path.
    let pinned = pin(path)?;
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
        .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
        .map_err(|_| Failure::Local)?;
    let metadata = handle.metadata().map_err(|_| Failure::Local)?;
    if !metadata.is_file() {
        return Err(Failure::Local);
    }
    let limit = max.min(INPUT);
    if metadata.len() == 0 || metadata.len() > limit as u64 {
        return Err(Failure::Limit);
    }
    let mut handle = handle;
    let mut buffer = vec![0; metadata.len() as usize];
    handle.read_exact(&mut buffer).map_err(|_| Failure::Local)?;
    if handle.read(&mut [0]).map_err(|_| Failure::Local)? != 0 {
        return Err(Failure::Limit);
    }
    Ok((
        buffer,
        SourceKey {
            device: metadata.dev(),
            inode: metadata.ino(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_paths_sizes_and_opened_inode_must_be_usable() {
        assert!(local("file://localhost/tmp/synthetic.wav").is_some());
        for path in [
            "https://example.invalid/a.png",
            "file://elsewhere/tmp/a.png",
            "file:////remote/path",
            "/tmp/../other",
            "file:///tmp/%2e%2e/a",
            "data:image/png;base64,AAAA",
            "relative/image.png",
        ] {
            assert!(local(path).is_none(), "{path}");
        }
        assert!(read(Path::new("/dev/zero"), INPUT).is_err());
        let folder =
            std::env::temp_dir().join(format!("grelot-files-probe-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let fifo = folder.join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(read(&fifo, INPUT).is_err());
        let file = folder.join("fixture");
        let handle = File::create(&file).unwrap();
        handle.set_len(INPUT as u64).unwrap();
        assert_eq!(read(&file, INPUT).unwrap().0.len(), INPUT);
        handle.set_len((INPUT + 1) as u64).unwrap();
        assert_eq!(read(&file, INPUT).err(), Some(Failure::Limit));
        std::fs::remove_dir_all(folder).unwrap();
        println!("M06 local regular input limit={INPUT}; exact limit accepted, +1 rejected");
    }
}
