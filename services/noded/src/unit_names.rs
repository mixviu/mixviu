// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Fixed Bus names for per-instance system services.
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;

use bus::native_session::TransportIdentity;

const BOUND: [&str; 2] = ["secret", "portald-secrets"];

#[derive(Clone, Default)]
pub(super) struct UnitNames {
    instance: Option<Arc<str>>,
    #[cfg(test)]
    pub(super) peer_cgroup_fixture: Option<&'static str>,
}

fn unified(text: &str) -> Option<&str> {
    text.split('\n').find_map(|line| line.strip_prefix("0::"))
}

fn noded_instance(unit: &str) -> Option<&str> {
    unit.strip_prefix("noded@")?
        .strip_suffix(".service")
        .filter(|instance| !instance.is_empty() && !instance.contains('/'))
}

impl UnitNames {
    pub(super) fn detect() -> io::Result<Self> {
        // Don't silently disable binding on a failed read at startup.
        let text = std::fs::read_to_string("/proc/self/cgroup")?;
        Ok(Self::from_cgroups(&text))
    }

    pub(super) fn from_cgroups(text: &str) -> Self {
        let path = unified(text);
        if matches!(path, None | Some("/"))
            && text.split('\n').any(|line| {
                let path = line.splitn(3, ':').nth(2);
                !line.starts_with("0::")
                    && path.is_some_and(|path| {
                        path.split('/').any(|unit| noded_instance(unit).is_some())
                    })
            })
        {
            let reason = if path.is_none() {
                "cgroup v1 has no unified entry"
            } else {
                "hybrid cgroup layout puts noded at the unified root"
            };
            tracing::warn!(
                reason,
                "secret and portald-secrets are unprotected by unit binding"
            );
        }
        Self::from_broker(path)
    }

    pub(super) fn from_broker(path: Option<&str>) -> Self {
        let instance = path
            .and_then(|p| p.strip_prefix("/system.slice/system-noded.slice/"))
            .and_then(noded_instance)
            .map(Arc::from);
        Self {
            instance,
            #[cfg(test)]
            peer_cgroup_fixture: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.instance.is_some()
    }

    pub(super) fn required_instance(&self, name: &str) -> Option<&str> {
        self.instance.as_deref().filter(|_| BOUND.contains(&name))
    }

    fn allows(&self, name: &str, path: Option<&str>, alive: Option<bool>) -> bool {
        let Some(instance) = self.required_instance(name) else {
            return true;
        };
        // systemd escapes '-' again in the per-template slice only. A child
        // cgroup (possibly delegated) isn't the service's own cgroup.
        let slice = name.replace('-', r"\x2d");
        let expected = format!("/system.slice/system-{slice}.slice/{name}@{instance}.service");
        alive == Some(true) && path == Some(expected.as_str())
    }

    pub(super) fn refuses(
        &self,
        name: &str,
        transport: Option<&TransportIdentity>,
        pidfd: Option<&OwnedFd>,
    ) -> bool {
        if self.required_instance(name).is_none() {
            return false;
        }
        let Some(TransportIdentity::LocalUnix { peer_pid, .. }) = transport else {
            return true;
        };
        let text = std::fs::read_to_string(format!("/proc/{peer_pid}/cgroup")).ok();
        let path = text.as_deref().and_then(unified);
        #[cfg(test)]
        let path = self.peer_cgroup_fixture.or(path);
        // Check AFTER the read. If the PID was recycled, the original peer's
        // pidfd will already report exit, even if a child kept the socket.
        let alive = pidfd.map(still_alive);
        !self.allows(name, path, alive)
    }
}

fn still_alive(pidfd: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    poll_liveness(|| {
        // SAFETY: one valid pollfd, a borrowed descriptor and zero timeout.
        match unsafe { libc::poll(&mut poll, 1, 0) } {
            -1 => Err(io::Error::last_os_error()),
            ready => Ok(ready == 0),
        }
    })
}

fn poll_liveness(mut poll: impl FnMut() -> io::Result<bool>) -> bool {
    loop {
        match poll() {
            Ok(alive) => return alive,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROKER: &str = "/system.slice/system-noded.slice/noded@5.service";
    const STORE: &str = "/system.slice/system-secret.slice/secret@5.service";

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
            assert_eq!(poll_liveness(|| results.next().unwrap()), expected);
            assert!(results.next().is_none());
        }
    }

    #[test]
    fn exact_system_unit_and_live_connector_required() {
        let names = UnitNames::from_broker(Some(BROKER));
        assert!(names.active());
        assert!(names.allows("secret", Some(STORE), Some(true)));
        for path in [
            "/system.slice/system-secret.slice/secret@6.service",
            "/user.slice/user-1000.slice/user@1000.service/app.slice/secret@5.service",
            "/user.slice/system.slice/system-secret.slice/secret@5.service",
            "/system.slice/system-secret.slice/secret@5.service/child",
            "/system.slice/system-secret.slice/secret@5.service ",
        ] {
            assert!(!names.allows("secret", Some(path), Some(true)), "{path}");
        }
        assert!(!names.allows("secret", None, Some(true)));
        assert!(!names.allows("secret", Some(STORE), Some(false)));
        assert!(!names.allows("secret", Some(STORE), None));
        assert_eq!(
            unified(&format!("1:cpu:/legacy\n0::{STORE}\n")),
            Some(STORE)
        );
        assert_eq!(unified("1:cpu:/legacy\n"), None);
    }

    #[test]
    fn portald_secrets_escapes_only_the_slice() {
        let names = UnitNames::from_broker(Some(BROKER));
        let path = r"/system.slice/system-portald\x2dsecrets.slice/portald-secrets@5.service";
        assert!(names.allows("portald-secrets", Some(path), Some(true)));
        let wrong = "/system.slice/system-portald-secrets.slice/portald-secrets@5.service";
        assert!(!names.allows("portald-secrets", Some(wrong), Some(true)));
        assert!(!names.allows("portald-secrets", Some(STORE), Some(true)));
        assert!(!names.allows("secret", Some(path), Some(true)));
    }

    #[test]
    fn only_two_names_on_an_instanced_system_broker() {
        for path in [
            None,
            Some("/system.slice/noded.service"),
            Some("/system.slice/system-noded.slice/noded@.service"),
            Some("/user.slice/system-noded.slice/noded@5.service"),
        ] {
            let names = UnitNames::from_broker(path);
            assert!(!names.active());
            for name in BOUND {
                assert!(names.allows(name, None, None));
            }
        }
        let names = UnitNames::from_broker(Some(BROKER));
        for name in ["portald", "prefs", "secret-other"] {
            assert!(names.allows(name, None, None));
        }
    }

    // Re-exec the test binary so the connector can leave a real connected
    // socket to a child without forking inside a multithreaded test runner.
    #[tokio::test]
    async fn inherited_socket_loses_its_connector() {
        use std::io::{Read, Write};
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        let test = format!(
            "{}::inherited_socket_loses_its_connector",
            module_path!().split_once("::").unwrap().1
        );
        let mut helper = Command::new(std::env::current_exe().unwrap());
        helper.args(["--exact", &test]).stdout(Stdio::null());
        let timeout = Duration::from_secs(10);
        const ROLE: &str = "NODED_TEST_CONNECTOR";
        match std::env::var_os(ROLE) {
            Some(role) if role == "child" => {
                let socket = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
                let mut stream = UnixStream::from(socket);
                stream.set_read_timeout(Some(timeout)).unwrap();
                stream.read_exact(&mut [0]).unwrap();
                stream.write_all(b"secret").unwrap();
                return;
            }
            Some(path) => {
                let mut stream = UnixStream::connect(path).unwrap();
                stream.set_read_timeout(Some(timeout)).unwrap();
                stream.read_exact(&mut [0]).unwrap();
                #[expect(
                    clippy::zombie_processes,
                    reason = "the connector must exit first, leaving init to reap the child"
                )]
                let _child = helper
                    .env(ROLE, "child")
                    .stdin(OwnedFd::from(stream))
                    .spawn()
                    .unwrap();
                return;
            }
            None => {}
        }
        let path = std::env::temp_dir().join(format!("noded-{:016x}.sock", rand::random::<u64>()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut connector = helper.env(ROLE, &path).spawn().unwrap();
        let (stream, _) = tokio::time::timeout(timeout, listener.accept())
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let peer = crate::native_ingress::UnixPeer::at_accept(&stream);
        assert!(matches!(
            peer.transport,
            Some(TransportIdentity::LocalUnix { peer_pid, .. }) if peer_pid == connector.id()
        ));
        let fd = peer.pidfd.as_deref().unwrap();
        assert!(still_alive(fd));
        let mut stream = stream.into_std().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.write_all(b"x").unwrap();
        assert!(connector.wait().unwrap().success());
        stream.write_all(b"x").unwrap();
        let mut name = [0; 6];
        stream.read_exact(&mut name).unwrap();
        assert_eq!(&name, b"secret");
        // Even if the PID now reads as the right service, the pidfd is dead.
        let names = UnitNames::from_broker(Some(BROKER));
        assert!(!names.refuses("portald", peer.transport.as_ref(), Some(fd)));
        assert!(names.refuses("secret", peer.transport.as_ref(), Some(fd)));
        assert!(!names.allows("secret", Some(STORE), Some(still_alive(fd))));
    }
}
