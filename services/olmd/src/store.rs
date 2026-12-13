// SPDX-License-Identifier: MIT OR Apache-2.0
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub token_file: PathBuf,
    pub passphrase_file: PathBuf,
    #[serde(default = "uid_policy")]
    pub caller: String,
    #[serde(default = "machine_limit")]
    pub max_machines: usize,
}
fn machine_limit() -> usize {
    4
}
fn uid_policy() -> String {
    "uid".into()
}
pub fn state_root() -> Result<PathBuf, &'static str> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .ok_or("STORE")?;
    if !base.is_absolute() {
        return Err("STORE");
    }
    Ok(base.join("mix/matrix/crypto"))
}
pub fn account_dir(root: &Path, user: &str) -> PathBuf {
    root.join(blake3::hash(user.as_bytes()).to_hex().as_str())
}
pub fn machine_dir(root: &Path, user: &str, device: &str) -> PathBuf {
    account_dir(root, user).join(blake3::hash(device.as_bytes()).to_hex().as_str())
}
pub fn machine_lease(
    root: &Path,
    user: &str,
    device: &str,
    uid: u32,
) -> Result<File, &'static str> {
    let parent = account_dir(root, user);
    private_directory(&parent, uid)?;
    lease(&parent, device, uid)
}
pub fn private_directory(path: &Path, uid: u32) -> Result<(), &'static str> {
    // Refuse symlinks in every existing ancestor, including the XDG root.
    let mut component = PathBuf::new();
    for part in path.components() {
        component.push(part);
        if let Ok(meta) = fs::symlink_metadata(&component) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("STORE");
            }
        }
    }
    fs::create_dir_all(path).map_err(|_| "STORE")?;
    let meta = fs::symlink_metadata(path).map_err(|_| "STORE")?;
    if meta.uid() != uid {
        return Err("STORE");
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| "STORE")
}
pub fn secret(config: &Config, store: &Path, uid: u32) -> Result<Zeroizing<String>, &'static str> {
    let parent = config.token_file.parent().ok_or("PASSPHRASE")?;
    if !config.passphrase_file.is_absolute()
        || config.passphrase_file.parent() != Some(parent)
        || config.passphrase_file == config.token_file
    {
        return Err("PASSPHRASE");
    }
    let parent = parent.canonicalize().map_err(|_| "PASSPHRASE")?;
    if parent.starts_with(store.canonicalize().map_err(|_| "STORE")?) {
        return Err("PASSPHRASE");
    }
    let mut file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&config.passphrase_file)
        .map_err(|_| "PASSPHRASE")?;
    let m = file.metadata().map_err(|_| "PASSPHRASE")?;
    if !m.is_file()
        || m.uid() != uid
        || m.mode() & 0o777 != 0o600
        || m.nlink() != 1
        || m.len() > 4096
    {
        return Err("PASSPHRASE");
    }
    let mut pass = Zeroizing::new(String::new());
    file.read_to_string(&mut pass).map_err(|_| "PASSPHRASE")?;
    if pass.trim().len() < 32 {
        return Err("PASSPHRASE");
    }
    // Preserve exact bytes: provisioning emits a hexadecimal passphrase without a newline.
    Ok(pass)
}

pub fn lease(root: &Path, user: &str, uid: u32) -> Result<File, &'static str> {
    let path = account_dir(root, user).with_extension("lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "STORE")?;
    let meta = file.metadata().map_err(|_| "STORE")?;
    if meta.uid() != uid || meta.mode() & 0o777 != 0o600 || meta.nlink() != 1 {
        return Err("STORE");
    }
    use std::os::fd::AsRawFd;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("STORE_BUSY");
    }
    Ok(file)
}
