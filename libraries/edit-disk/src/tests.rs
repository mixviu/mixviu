// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
use std::fs;
use std::os::unix::fs::symlink;

const MAX: u64 = 1024 * 1024;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn seed(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = fs::canonicalize(dir).unwrap().join(name);
    fs::write(&path, text).unwrap();
    path
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

fn is_root() -> bool {
    // SAFETY: always succeeds.
    unsafe { libc::geteuid() == 0 }
}

fn set_attribute(path: &Path, name: &str, value: &[u8]) -> bool {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let name = CString::new(name).unwrap();
    // SAFETY: every pointer is live and the length is the value's own.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        ) == 0
    }
}

#[test]
fn replaces_keeping_mode_and_reports_the_new_version() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    let (base, bytes) = read(&path, MAX).unwrap();
    assert_eq!(bytes, b"old");
    let saved = save(&path, b"new text", &Expect::Base(base)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new text");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o751);
    assert_eq!(names(dir.path()), ["a"]);
    // The next save starts from the version just written.
    assert_eq!(read(&path, MAX).unwrap().0, saved.base);
    save(&path, b"again", &Expect::Base(saved.base)).unwrap();
}

/// What `sudo` editing needs. Only root can give a file away, so this proves
/// it where the tests run as root and the refusal below where they do not.
#[test]
fn root_keeps_another_users_owner_group_and_set_id_bits() {
    if !is_root() {
        return;
    }
    let dir = scratch();
    let path = seed(dir.path(), "site.conf", "old");
    std::os::unix::fs::chown(&path, Some(12_345), Some(23_456)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o6750)).unwrap();
    let (base, _) = read(&path, MAX).unwrap();
    save(&path, b"new", &Expect::Base(base)).unwrap();
    let meta = fs::metadata(&path).unwrap();
    assert_eq!((meta.uid(), meta.gid()), (12_345, 23_456));
    assert_eq!(meta.mode() & 0o7777, 0o6750);
}

#[test]
fn extended_attributes_survive() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    if !set_attribute(&path, "user.note", b"keep me") {
        return; // This file system has none.
    }
    let (base, _) = read(&path, MAX).unwrap();
    save(&path, b"new", &Expect::Base(base)).unwrap();
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut value = [0u8; 16];
    // SAFETY: the buffer and its length belong together.
    let n = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"user.note".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    assert_eq!(&value[..n as usize], b"keep me");
}

#[test]
fn a_changed_deleted_or_replaced_file_is_refused_untouched() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    let expect = Expect::Base(base);
    // The same length, so only the content can tell.
    fs::write(&path, "OLD").unwrap();
    assert!(matches!(
        save(&path, b"mine", &expect),
        Err(SaveError::Changed)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"OLD");
    fs::write(&path, "old and longer").unwrap();
    assert!(matches!(
        save(&path, b"mine", &expect),
        Err(SaveError::Changed)
    ));
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        save(&path, b"mine", &expect),
        Err(SaveError::Gone)
    ));
    assert!(names(dir.path()).is_empty());
    save(&path, b"mine", &Expect::Anything).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"mine");
}

#[test]
fn a_touched_file_with_the_same_text_still_saves() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    save(&path, b"new", &Expect::Base(base)).unwrap();
}

#[test]
fn a_write_during_the_save_is_caught_and_no_temporary_file_is_left() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    let raced = save_with(&path, b"mine", &Expect::Base(base), |step| {
        if step != Step::Check {
            return;
        }
        fs::write(&path, "theirs").unwrap();
    });
    assert!(matches!(raced, Err(SaveError::Changed)));
    assert_eq!(fs::read(&path).unwrap(), b"theirs");
    assert_eq!(names(dir.path()), ["a"]);

    let new = path.with_file_name("new");
    let raced = save_with(&new, b"mine", &Expect::Absent, |step| {
        if step != Step::Check {
            return;
        }
        fs::write(&new, "theirs").unwrap();
    });
    assert!(matches!(raced, Err(SaveError::Appeared)));
    assert_eq!(fs::read(&new).unwrap(), b"theirs");
    assert_eq!(names(dir.path()), ["a", "new"]);
}

#[test]
fn a_new_file_is_created_once() {
    let dir = scratch();
    let path = resolve(&dir.path().join("new")).unwrap();
    save(&path, b"one", &Expect::Absent).unwrap();
    assert!(matches!(
        save(&path, b"two", &Expect::Absent),
        Err(SaveError::Appeared)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"one");
}

#[test]
fn links_are_followed_and_a_dangling_one_is_refused() {
    let dir = scratch();
    let real = seed(dir.path(), "real", "old");
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    let target = resolve(&link).unwrap();
    assert_eq!(target, real);
    let (base, _) = read(&target, MAX).unwrap();
    save(&target, b"new", &Expect::Base(base)).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read(&real).unwrap(), b"new");
    fs::remove_file(&real).unwrap();
    assert!(matches!(resolve(&link), Err(SaveError::DanglingLink)));
}

#[test]
fn hard_links_are_refused_then_written_in_place() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "a longer old text");
    let other = dir.path().join("b");
    fs::hard_link(&path, &other).unwrap();
    for text in ["short", "something much longer than it was before"] {
        let (base, _) = read(&path, MAX).unwrap();
        let expect = Expect::Base(base);
        assert!(matches!(
            save(&path, text.as_bytes(), &expect),
            Err(SaveError::NeedsInPlace(InPlace::HardLinks))
        ));
        let saved = save_in_place(&path, text.as_bytes(), &expect).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), text);
        assert_eq!(read(&path, MAX).unwrap().0, saved.base);
    }
    let (base, _) = read(&path, MAX).unwrap();
    fs::write(&path, "theirs").unwrap();
    assert!(matches!(
        save_in_place(&path, b"mine", &Expect::Base(base)),
        Err(SaveError::Changed)
    ));
    assert_eq!(fs::read_to_string(&other).unwrap(), "theirs");
}

#[test]
fn a_read_only_file_is_for_the_caller_to_respect_and_a_folder_is_not_replaced_in() {
    if is_root() {
        return; // Root may write both, as with any editor under sudo.
    }
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    let expect = Expect::Base(base);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(!can_write(&path));
    let saved = save(&path, b"old", &expect).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o444);
    let expect = Expect::Base(saved.base);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(can_write(&path));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let refused = save(&path, b"new", &expect);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        refused,
        Err(SaveError::NeedsInPlace(InPlace::Directory))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"old");
}

#[test]
fn only_regular_files_within_the_limit_are_read() {
    let dir = scratch();
    let pipe = dir.path().join("pipe");
    let name = CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: the name is NUL-terminated and outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for path in [pipe.as_path(), Path::new("/dev/null"), dir.path()] {
        assert!(matches!(read(path, MAX), Err(SaveError::NotRegular(_))));
    }
    assert!(matches!(
        save(&pipe, b"x", &Expect::Anything),
        Err(SaveError::NotRegular(_))
    ));
    let path = seed(dir.path(), "big", "12345");
    assert!(read(&path, 5).is_ok());
    assert!(
        matches!(read(&path, 4), Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::FileTooLarge)
    );
}

#[test]
fn copies_are_private_and_never_replace_one_another() {
    let dir = scratch();
    let path = seed(dir.path(), "a.conf", "original");
    let one = save_copy(&path, b"one").unwrap().path;
    let two = save_copy(&path, b"two").unwrap().path;
    assert_eq!(
        names(dir.path()),
        ["a.conf", "a.conf.save", "a.conf.save.1"]
    );
    assert_eq!(fs::read(&one).unwrap(), b"one");
    assert_eq!(fs::read(&two).unwrap(), b"two");
    assert_eq!(fs::metadata(&one).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn a_new_link_mode_or_file_during_the_save_is_caught() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let race = |by: &dyn Fn()| {
        let (base, _) = read(&path, MAX).unwrap();
        let by = || {
            // The file system's clock moves in steps of a few milliseconds.
            std::thread::sleep(std::time::Duration::from_millis(30));
            by();
        };
        for expect in [Expect::Base(base), Expect::Anything] {
            assert!(matches!(
                save_with(&path, b"mine", &expect, |step| {
                    if step == Step::Check {
                        by();
                    }
                }),
                Err(SaveError::Changed)
            ));
        }
    };
    let mode = std::cell::Cell::new(0o600);
    race(&|| {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode.get())).unwrap();
        mode.set(mode.get() ^ 0o044);
    });
    // The same text in another file, as another editor's save leaves it.
    race(&|| {
        fs::write(dir.path().join("b"), "old").unwrap();
        fs::rename(dir.path().join("b"), &path).unwrap();
    });
    let links = std::cell::Cell::new(0);
    let (base, _) = read(&path, MAX).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let raced = save_with(&path, b"mine", &Expect::Base(base), |step| {
        if step != Step::Check {
            return;
        }
        links.set(links.get() + 1);
        fs::hard_link(&path, dir.path().join("link")).unwrap();
    });
    assert!(matches!(raced, Err(SaveError::Changed)));
    assert_eq!(names(dir.path()), ["a", "link"]);
    assert_eq!(fs::read(&path).unwrap(), b"old");
}

#[test]
fn a_replaced_temporary_file_is_never_taken_for_ours() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let raced = save_with(&path, b"mine", &Expect::Anything, |step| {
        if step != Step::Check {
            return;
        }
        let temp = names(dir.path()).into_iter().find(|n| n != "a").unwrap();
        fs::remove_file(dir.path().join(&temp)).unwrap();
        fs::write(dir.path().join(&temp), "someone else").unwrap();
    });
    assert!(matches!(raced, Err(SaveError::Io(_))));
    assert_eq!(fs::read(&path).unwrap(), b"old");
    let left = names(dir.path()).into_iter().find(|n| n != "a").unwrap();
    let left = fs::read(dir.path().join(left)).unwrap();
    assert_eq!(left, b"someone else", "only our own file is removed");
}

#[test]
fn a_copy_of_the_longest_name_still_has_a_name() {
    let dir = scratch();
    let path = dir.path().join("n".repeat(255));
    let copy = save_copy(&path, b"text").unwrap().path;
    assert_eq!(fs::read(copy).unwrap(), b"text");
}

#[test]
fn a_folder_that_cannot_be_listed_still_saves() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).unwrap();
    let saved = save(&path, b"new", &Expect::Base(base));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    saved.unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new");
}

/// The version reported is the one written, never another program's file that
/// took its place straight after.
#[test]
fn the_saved_version_is_ours_even_when_another_writer_follows() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let (base, _) = read(&path, MAX).unwrap();
    let saved = save_with(&path, b"mine", &Expect::Base(base), |step| {
        if step == Step::Renamed {
            let theirs = dir.path().join("theirs");
            fs::write(&theirs, "their text").unwrap();
            fs::rename(&theirs, &path).unwrap();
        }
    })
    .unwrap();
    assert_eq!(saved.base.stat.size, 4);
    assert_eq!(saved.base.blake3, *blake3::hash(b"mine").as_bytes());
    let now = read(&path, MAX).unwrap().0;
    assert_ne!(saved.base.stat, now.stat);

    // The file vanishing after the rename is still a completed save.
    save_with(&path, b"again", &Expect::Base(now), |step| {
        if step == Step::Renamed {
            fs::remove_file(&path).unwrap();
        }
    })
    .unwrap();
}

#[test]
fn a_path_swapped_after_the_check_is_not_opened() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "held");
    let held = hold(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the name is NUL-terminated and outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    // An open by path would wait for the pipe's writer, or read nothing.
    assert_eq!(read_held(&held, &path, MAX).unwrap().1, b"held");
    assert!(matches!(read(&path, MAX), Err(SaveError::NotRegular(_))));
}

#[test]
fn with_nobody_to_ask_a_hard_linked_file_is_written_over() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let other = path.with_file_name("b");
    let (base, _) = read(&path, MAX).unwrap();
    let (saved, why) = save_or_write_over(&path, b"one", &Expect::Base(base)).unwrap();
    assert_eq!(why, None);
    fs::hard_link(&path, &other).unwrap();
    let (_, why) = save_or_write_over(&path, b"two", &Expect::Base(saved.base)).unwrap();
    assert_eq!(why, Some(InPlace::HardLinks));
    assert_eq!(fs::read(&other).unwrap(), b"two");
    assert_eq!(names(dir.path()), ["a", "b"], "no copy left");
    // One that changed meanwhile is refused here too, and leaves no copy.
    fs::write(&path, "theirs").unwrap();
    assert!(matches!(
        save_or_write_over(&path, b"mine", &Expect::Base(saved.base)),
        Err(SaveError::Changed)
    ));
    assert_eq!(names(dir.path()), ["a", "b"]);
}

/// Writing over a file: what another program does before, during or after the
/// write is never reported as saved.
#[test]
fn a_writer_during_a_write_over_is_never_taken_for_ours() {
    let rewrite = |path: &Path| {
        // The clock of a change moves in steps.
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(path, "their").unwrap();
    };
    let replace = |path: &Path| {
        let new = path.with_file_name("new");
        fs::write(&new, "mine!").unwrap();
        fs::rename(&new, path).unwrap();
    };
    for (at, race) in [
        (Step::Check, &rewrite as &dyn Fn(&Path)),
        (Step::Check, &replace),
        (Step::WrittenOver, &rewrite),
        (Step::WrittenOver, &replace),
        (Step::ReadBack, &rewrite),
        (Step::ReadBack, &replace),
    ] {
        for anything in [false, true] {
            let dir = scratch();
            let path = seed(dir.path(), "a", "older");
            fs::hard_link(&path, dir.path().join("b")).unwrap();
            let base = read(&path, MAX).unwrap().0;
            std::thread::sleep(std::time::Duration::from_millis(30));
            let expect = if anything {
                Expect::Anything
            } else {
                Expect::Base(base)
            };
            let raced = save_in_place_with(&path, b"mine!", &expect, |step| {
                if step == at {
                    race(&path);
                }
            });
            // Before the write nothing happened; after it, anything may have.
            match raced {
                Err(SaveError::Changed) => assert_eq!(at, Step::Check),
                Err(SaveError::Io(_)) => assert_ne!(at, Step::Check),
                other => panic!("{at:?}: {other:?}"),
            }
        }
    }
}

/// A giant file in the way must not be read into memory, to be compared or to
/// be put back.
#[test]
fn a_giant_file_is_not_written_over() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "");
    let big = fs::OpenOptions::new().write(true).open(&path).unwrap();
    big.set_len(1 << 40).unwrap();
    fs::hard_link(&path, dir.path().join("b")).unwrap();
    let mut base = Base::new(Stat::of(&fs::metadata(&path).unwrap()), b"");
    base.stat.size = 1 << 40;
    for refused in [
        save(&path, b"new", &Expect::Base(base)).map(|_| ()),
        save_or_write_over(&path, b"new", &Expect::Base(base)).map(|_| ()),
        save_in_place(&path, b"new", &Expect::Base(base)).map(|_| ()),
        save_in_place(&path, b"new", &Expect::Anything).map(|_| ()),
        save_or_write_over(&path, b"new", &Expect::Anything).map(|_| ()),
    ] {
        let Err(SaveError::Io(e)) = &refused else {
            panic!("{refused:?}");
        };
        assert_eq!(e.kind(), io::ErrorKind::FileTooLarge);
    }
    assert_eq!(fs::metadata(&path).unwrap().len(), 1 << 40);
    assert_eq!(names(dir.path()), ["a", "b"], "no copy left");
}

#[test]
fn a_shortened_copy_name_keeps_whole_characters() {
    let dir = scratch();
    let path = dir.path().join("a".repeat(239) + "é");
    let copy = save_copy(&path, b"text").unwrap().path;
    assert_eq!(
        copy.file_name().unwrap().to_str().unwrap(),
        "a".repeat(239) + ".save"
    );
}

/// After a race the copy may be the only whole text left: it stays, and the
/// error says where it is.
#[test]
fn a_raced_write_over_keeps_the_copy_and_names_it() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    fs::hard_link(&path, dir.path().join("b")).unwrap();
    let base = read(&path, MAX).unwrap().0;
    let raced = save_or_write_over_with(&path, b"new", &Expect::Base(base), |step| {
        if step == Step::WrittenOver {
            fs::write(dir.path().join("b"), "new!").unwrap();
        }
    });
    let Err(SaveError::Io(e)) = raced else {
        panic!("{raced:?}");
    };
    let copy = dir.path().join("a.save");
    assert!(e.to_string().contains(copy.to_str().unwrap()), "{e}");
    assert_eq!(fs::read(&copy).unwrap(), b"new");
}

/// Rewritten, not replaced: still our inode, no longer our bytes.
#[test]
fn a_rewritten_temporary_file_is_not_renamed() {
    let dir = scratch();
    let path = seed(dir.path(), "a", "old");
    let raced = save_with(&path, b"new", &Expect::Anything, |step| {
        if step == Step::Check {
            std::thread::sleep(std::time::Duration::from_millis(30));
            let temp = names(dir.path()).into_iter().find(|n| n != "a").unwrap();
            fs::write(dir.path().join(temp), "bad").unwrap();
        }
    });
    assert!(matches!(raced, Err(SaveError::Io(_))), "{raced:?}");
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(names(dir.path()), ["a"]);
}

/// Run `test` in a directory of an ordinary user, as that user: permissions
/// mean nothing to root, which the build workers test as.
fn as_user(test: impl FnOnce(&Path) + Send) {
    const USER: libc::uid_t = 65534;
    let dir = scratch();
    let root = is_root();
    if root {
        std::os::unix::fs::chown(dir.path(), Some(USER), None).unwrap();
    }
    std::thread::scope(|scope| {
        scope.spawn(|| {
            if root {
                // The bare system call changes this thread alone; libc's own
                // function would change them all.
                // SAFETY: a plain call; the thread ends with the test.
                let rc = unsafe { libc::syscall(libc::SYS_setresuid, -1, USER, -1) };
                assert_eq!(rc, 0);
            }
            test(dir.path());
        });
    });
}

#[test]
fn a_write_only_file_is_saved_only_by_force() {
    as_user(|dir| {
        let path = seed(dir, "a", "old");
        let base = read(&path, MAX).unwrap().0;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
        assert!(read(&path, MAX).is_err(), "permissions count here");
        assert!(save_or_write_over(&path, b"new", &Expect::Base(base)).is_err());
        save_or_write_over(&path, b"new", &Expect::Anything).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o200
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(names(dir), ["a"]);
    });
}

/// It cannot be replaced, and its old bytes could not be put back.
#[test]
fn a_write_only_file_with_two_names_is_refused_without_a_trace() {
    as_user(|dir| {
        let path = seed(dir, "a", "old");
        fs::hard_link(&path, dir.join("b")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
        let refused = save_or_write_over(&path, b"new", &Expect::Anything);
        let Err(SaveError::Io(e)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(!e.to_string().contains(".save"), "{e}");
        assert_eq!(names(dir), ["a", "b"]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
    });
}

#[test]
fn a_missing_folder_is_not_a_file_to_create() {
    let dir = scratch();
    for name in ["new/", "new/."] {
        assert!(resolve(&dir.path().join(name)).is_err(), "{name}");
    }
}

/// Whoever may rename a folder on the way must not choose where a save goes.
#[test]
fn a_folder_swapped_for_a_link_is_not_followed() {
    let dir = scratch();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (sub, victim) = (root.join("sub"), root.join("victim"));
    fs::create_dir(&sub).unwrap();
    fs::create_dir(&victim).unwrap();
    let (new, old) = (sub.join("new"), sub.join("old"));
    fs::write(victim.join("old"), "theirs").unwrap();
    fs::rename(&sub, root.join("aside")).unwrap();
    symlink(&victim, &sub).unwrap();
    for refused in [
        save(&new, b"x", &Expect::Absent).map(|_| ()),
        save(&old, b"x", &Expect::Anything).map(|_| ()),
        save_in_place(&old, b"x", &Expect::Anything).map(|_| ()),
        save_copy(&old, b"x").map(|_| ()),
    ] {
        assert!(matches!(refused, Err(SaveError::Moved)), "{refused:?}");
    }
    assert_eq!(names(&victim), ["old"]);
    assert_eq!(fs::read(victim.join("old")).unwrap(), b"theirs");
}
