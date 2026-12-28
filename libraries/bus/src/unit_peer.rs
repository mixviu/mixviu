// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Identity of a live Unix peer in an instanced system service on Linux.
use std::{
    io::{self, ErrorKind},
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
};

/// Read the caller's own system service instance from procfs. Passing a
/// service name also requires that specific template.
pub fn current_instance(service: Option<&str>) -> io::Result<Option<String>> {
    let text = std::fs::read_to_string("/proc/self/cgroup")?;
    Ok(instance(&text, service).map(str::to_owned))
}

fn instance<'a>(text: &'a str, service: Option<&str>) -> Option<&'a str> {
    let path = text.split('\n').find_map(|line| line.strip_prefix("0::"))?;
    let (slice, unit) = path
        .strip_prefix("/system.slice/system-")?
        .split_once('/')?;
    let (name, instance) = unit.strip_suffix(".service")?.split_once('@')?;
    // Systemd escapes '-' again in the per-template slice. Compare the
    // entire path, including the template's slice, excluding child cgroups.
    (!name.is_empty()
        && !instance.is_empty()
        && !instance.contains('/')
        && !unit.contains(char::is_whitespace)
        && service.is_none_or(|service| service == name)
        && slice.strip_suffix(".slice")? == name.replace('-', r"\x2d"))
    .then_some(instance)
}

/// Capture the kernel's original peer. On the client side this is the task
/// that called listen, even if another process now accepts connections.
pub fn peer_pidfd(socket: &impl AsFd) -> io::Result<OwnedFd> {
    const SO_PEERPIDFD: libc::c_int = 77;
    let mut fd: libc::c_int = -1;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the borrowed socket stays open and fd has len writable bytes.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            SO_PEERPIDFD,
            (&raw mut fd).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if fd < 0 {
        return Err(io::Error::other(
            "SO_PEERPIDFD returned an invalid descriptor",
        ));
    }
    // SAFETY: successful SO_PEERPIDFD transfers a fresh descriptor to us.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if len as usize != size_of::<libc::c_int>() {
        return Err(io::Error::other("SO_PEERPIDFD returned an invalid length"));
    }
    Ok(fd)
}

/// Verify the whole cgroup path of the original peer. The pidfd must come
/// from that socket, never from opening a numeric PID.
pub fn verify_peer_unit(
    pid: u32,
    pidfd: &OwnedFd,
    service: &str,
    required: &str,
) -> io::Result<()> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup"));
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, borrowed descriptor and zero timeout.
    // Check after the read. A recycled PID may have the right path, but
    // only a poll timeout shows the original peer is still alive.
    match unsafe { libc::poll(&mut poll, 1, 0) } {
        0 => {}
        -1 => return Err(io::Error::last_os_error()),
        _ => return Err(io::Error::other("original Unix peer has exited")),
    }
    if instance(&text?, Some(service)) != Some(required) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "peer cgroup does not match",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_exact_system_template_paths() {
        for (name, path) in [
            ("noded", "/system.slice/system-noded.slice/noded@5.service"),
            (
                "secret",
                "/system.slice/system-secret.slice/secret@5.service",
            ),
            (
                "portald-secrets",
                r"/system.slice/system-portald\x2dsecrets.slice/portald-secrets@5.service",
            ),
        ] {
            let text = format!("1:cpu:/legacy\n0::{path}\n");
            assert_eq!(instance(&text, Some(name)), Some("5"));
            assert_eq!(instance(&text, None), Some("5"));
            assert_eq!(instance(&text, Some("other")), None);
            assert_ne!(instance(&text, Some(name)), Some("6"));
            for text in [
                format!("1:cpu:{path}\n"),
                format!("0::/user.slice{path}\n"),
                format!("0::{path}/child\n"),
                format!("0::{path} \n"),
                format!("0::{}\n", path.replace("@5", "@")),
                format!("0::{}\n", path.replace("@5", "")),
                format!("0::{}\n", path.replace("system-", "other-")),
            ] {
                assert_eq!(instance(&text, None), None, "{text}");
            }
        }
        let path = "0::/system.slice/system-portald-secrets.slice/portald-secrets@5.service\n";
        assert_eq!(instance(path, None), None);
        let path = r"0::/system.slice/system-noded.slice/noded@desk\x2d5.service";
        assert_eq!(instance(path, Some("noded")), Some(r"desk\x2d5"));
    }
}
