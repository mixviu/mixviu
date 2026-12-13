// SPDX-License-Identifier: MIT OR Apache-2.0
//! The local Unix write grant.
use std::path::Path;

/// Root, the primary hostd gid, or a named member may write. Read the local
/// files afresh on every call; no NSS or libc lookups. Missing files/group
/// or malformed records fail closed. uid 0 needs no account files.
pub fn authorised(root: &Path, uid: u32, gid: u32) -> bool {
    if uid == 0 {
        return true;
    }
    let (Ok(groups), Ok(passwd)) = (
        std::fs::read_to_string(root.join("etc/group")),
        std::fs::read_to_string(root.join("etc/passwd")),
    ) else {
        return false;
    };
    let mut grant = None;
    for line in groups.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split(':').collect();
        if fields.len() != 4 || fields[0].is_empty() {
            return false;
        }
        let Ok(group_gid) = fields[2].parse::<u32>() else {
            return false;
        };
        if fields[0] == "hostd" {
            if grant.is_some() {
                return false;
            }
            grant = Some((group_gid, fields[3]));
        }
    }
    let mut account = None;
    for line in passwd.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split(':').collect();
        if fields.len() != 7 || fields[0].is_empty() || fields[3].parse::<u32>().is_err() {
            return false;
        }
        let Ok(account_uid) = fields[2].parse::<u32>() else {
            return false;
        };
        if account_uid == uid {
            if account.is_some() {
                return false;
            }
            account = Some(fields[0]);
        }
    }
    grant.is_some_and(|(group_gid, members)| {
        gid == group_gid
            || account.is_some_and(|name| members.split(',').any(|member| member == name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_files_grant_and_revoke_without_caching() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(authorised(root, 0, 0));
        assert!(!authorised(root, 1000, 1000));
        std::fs::create_dir(root.join("etc")).unwrap();
        std::fs::write(root.join("etc/passwd"), "user:x:1000:1000::/:/bin/false\n").unwrap();
        std::fs::write(root.join("etc/group"), "hostd:x:123:user\n").unwrap();
        assert!(authorised(root, 1001, 123));
        assert!(authorised(root, 1000, 1000));
        assert!(!authorised(root, 1001, 1000));
        for group in [
            "other:x:123:user\n",
            "hostd:x:bad:user\n",
            "hostd:x:123\n",
            "hostd:x:123:user\nbad\n",
        ] {
            std::fs::write(root.join("etc/group"), group).unwrap();
            assert!(!authorised(root, 1000, 123));
        }
        std::fs::write(root.join("etc/group"), "hostd:x:123:user\n").unwrap();
        for passwd in ["user:x:bad:1000::/:/bin/false\n", "user:x:1000\n"] {
            std::fs::write(root.join("etc/passwd"), passwd).unwrap();
            assert!(!authorised(root, 1000, 123));
        }
        std::fs::remove_file(root.join("etc/passwd")).unwrap();
        assert!(!authorised(root, 1000, 123));
    }
}
