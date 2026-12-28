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
    Ok(system_instance(&text, service).map(str::to_owned))
}

/// The path in the unified hierarchy of /proc/<pid>/cgroup.
pub fn unified_cgroup(text: &str) -> Option<&str> {
    text.split('\n').find_map(|line| line.strip_prefix("0::"))
}

/// The instance of an exact system template unit in a cgroup listing.
pub fn system_instance<'a>(text: &'a str, service: Option<&str>) -> Option<&'a str> {
    let path = unified_cgroup(text)?;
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
    verify_peer_cgroup(
        std::fs::read_to_string(format!("/proc/{pid}/cgroup")),
        pidfd,
        service,
        required,
    )
}

/// Verify a cgroup listing read for the original peer's PID.
pub fn verify_peer_cgroup(
    text: io::Result<String>,
    pidfd: &OwnedFd,
    service: &str,
    required: &str,
) -> io::Result<()> {
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Check after the read. A recycled PID may have the right path, but
    // only a poll timeout shows the original peer is still alive.
    poll_liveness(|| {
        // SAFETY: one valid pollfd, borrowed descriptor and zero timeout.
        match unsafe { libc::poll(&mut poll, 1, 0) } {
            -1 => Err(io::Error::last_os_error()),
            ready => Ok(ready == 0),
        }
    })?;
    if system_instance(&text?, Some(service)) != Some(required) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "peer cgroup does not match",
        ));
    }
    Ok(())
}

fn poll_liveness(mut poll: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    loop {
        match poll() {
            Ok(true) => return Ok(()),
            Ok(false) => return Err(io::Error::other("original Unix peer has exited")),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pidfd_poll_retries_only_interrupts() {
        for result in [
            Ok(true),
            Ok(false),
            Err(io::Error::from_raw_os_error(libc::EIO)),
        ] {
            let expected = matches!(result, Ok(true));
            let mut results = [
                Err(io::Error::from_raw_os_error(libc::EINTR)),
                Err(io::Error::from_raw_os_error(libc::EINTR)),
                result,
            ]
            .into_iter();
            assert_eq!(poll_liveness(|| results.next().unwrap()).is_ok(), expected);
            assert!(results.next().is_none());
        }
    }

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
            assert_eq!(system_instance(&text, Some(name)), Some("5"));
            assert_eq!(system_instance(&text, None), Some("5"));
            assert_eq!(system_instance(&text, Some("other")), None);
            assert_ne!(system_instance(&text, Some(name)), Some("6"));
            for text in [
                format!("1:cpu:{path}\n"),
                format!("0::/user.slice{path}\n"),
                format!("0::{path}/child\n"),
                format!("0::{path} \n"),
                format!("0::{}\n", path.replace("@5", "@")),
                format!("0::{}\n", path.replace("@5", "")),
                format!("0::{}\n", path.replace("system-", "other-")),
            ] {
                assert_eq!(system_instance(&text, None), None, "{text}");
            }
        }
        let path = "0::/system.slice/system-portald-secrets.slice/portald-secrets@5.service\n";
        assert_eq!(system_instance(path, None), None);
        let path = r"0::/system.slice/system-noded.slice/noded@desk\x2d5.service";
        assert_eq!(system_instance(path, Some("noded")), Some(r"desk\x2d5"));
    }
}
