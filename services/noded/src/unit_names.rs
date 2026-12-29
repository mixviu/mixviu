// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Fixed Bus names for per-instance system services.
use std::os::fd::OwnedFd;
use std::sync::Arc;

use bus::native_session::TransportIdentity;
use bus::unit_peer::{system_instance, unified_cgroup, verify_peer_unit};

const BOUND: [&str; 2] = ["secret", "portald-secrets"];

#[derive(Clone, Default)]
pub(super) struct UnitNames {
    instance: Option<Arc<str>>,
    #[cfg(test)]
    pub(super) peer_cgroup_fixture: Option<&'static str>,
}

impl UnitNames {
    pub(super) fn detect() -> std::io::Result<Self> {
        // Don't silently disable binding on a failed read at startup.
        let text = std::fs::read_to_string("/proc/self/cgroup")?;
        Ok(Self::from_cgroups(&text))
    }

    pub(super) fn from_cgroups(text: &str) -> Self {
        let instance = system_instance(text, Some("noded")).map(Arc::from);
        if instance.is_none()
            && text.split('\n').any(|line| {
                !line.starts_with("0::")
                    && line.splitn(3, ':').nth(2).is_some_and(|path| {
                        path.split('/').any(|unit| {
                            unit.strip_prefix("noded@")
                                .and_then(|unit| unit.strip_suffix(".service"))
                                .is_some_and(|instance| !instance.is_empty())
                        })
                    })
            })
        {
            let reason = match unified_cgroup(text) {
                None => "cgroup v1 has no unified entry",
                Some("/") => "hybrid cgroup layout puts noded at the unified root",
                Some(_) => "hybrid cgroup layout has no matching unified noded unit",
            };
            tracing::warn!(
                reason,
                "secret and portald-secrets are unprotected by unit binding"
            );
        }
        Self {
            instance,
            #[cfg(test)]
            peer_cgroup_fixture: None,
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(instance: &str) -> Self {
        Self {
            instance: Some(Arc::from(instance)),
            ..Self::default()
        }
    }

    pub(super) fn active(&self) -> bool {
        self.instance.is_some()
    }

    pub(super) fn required_instance(&self, name: &str) -> Option<&str> {
        self.instance.as_deref().filter(|_| BOUND.contains(&name))
    }

    pub(super) fn refuses(
        &self,
        name: &str,
        transport: Option<&TransportIdentity>,
        pidfd: Option<&OwnedFd>,
    ) -> bool {
        let Some(instance) = self.required_instance(name) else {
            return false;
        };
        let (Some(TransportIdentity::LocalUnix { peer_pid, .. }), Some(pidfd)) = (transport, pidfd)
        else {
            return true;
        };
        #[cfg(test)]
        if let Some(path) = self.peer_cgroup_fixture {
            return bus::unit_peer::verify_peer_cgroup(
                Ok(format!("0::{path}")),
                pidfd,
                name,
                instance,
            )
            .is_err();
        }
        verify_peer_unit(*peer_pid, pidfd, name, instance).is_err()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_two_names_on_an_instanced_system_broker() {
        let names = UnitNames::default();
        assert!(!names.active());
        for name in BOUND {
            assert!(!names.refuses(name, None, None));
        }
        let names = UnitNames::for_test("5");
        for name in BOUND {
            assert!(names.refuses(name, None, None));
        }
        for name in ["portald", "prefs", "secret-other"] {
            assert!(!names.refuses(name, None, None));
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
        let mut stream = stream.into_std().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.write_all(b"x").unwrap();
        assert!(connector.wait().unwrap().success());
        stream.write_all(b"x").unwrap();
        let mut name = [0; 6];
        stream.read_exact(&mut name).unwrap();
        assert_eq!(&name, b"secret");
        let error =
            bus::unit_peer::verify_peer_unit(connector.id(), fd, "secret", "5").unwrap_err();
        assert_eq!(error.to_string(), "original Unix peer has exited");
        let names = UnitNames::for_test("5");
        assert!(!names.refuses("portald", peer.transport.as_ref(), Some(fd)));
        assert!(names.refuses("secret", peer.transport.as_ref(), Some(fd)));
    }
}
