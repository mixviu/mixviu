// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::mailstore::files::ChatFile;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};

mod http;

/// A clock that tests move, and one place at which to stop as a crash would.
#[derive(Default)]
pub(crate) struct Testing {
    later: AtomicI64,
    stop: Mutex<Option<String>>,
    /// The stops that were made.
    pub stopped: Mutex<Vec<String>>,
    /// How many looks the worker has taken in.
    pub looked: AtomicI64,
    /// What may wait for a disk or a lock, and the thread it ran on.
    pub slow: Mutex<Vec<(&'static str, std::thread::ThreadId)>>,
    /// Pretend that the disk has this much free space.
    pub free: Mutex<Option<u64>>,
    /// Each removal of a staging file takes this much longer.
    pub removal: Mutex<Duration>,
    /// Pretend that a new staging file can't have its permissions.
    pub no_mode: AtomicBool,
    /// Pretend that the disk is full after this many bytes of an upload.
    pub full_after: Mutex<Option<u64>>,
}

impl Testing {
    pub fn later(&self) -> i64 {
        self.later.load(Ordering::Relaxed)
    }

    pub fn pass(&self, time: Duration) {
        self.later.fetch_add(millis(time), Ordering::Relaxed);
    }

    pub fn looked(&self, more: usize) {
        self.looked.fetch_add(more as i64, Ordering::Relaxed);
    }

    pub fn slow(&self, name: &'static str) {
        let thread = std::thread::current().id();
        self.slow.lock().unwrap().push((name, thread));
        if name == "remove_file" {
            let longer = *self.removal.lock().unwrap();
            std::thread::sleep(longer);
        }
    }

    /// Stop there once, or with None no more.
    pub fn stop_at(&self, point: Option<&str>) {
        *self.stop.lock().unwrap() = point.map(str::to_owned);
    }

    pub fn point(&self, name: &str) {
        let mut stop = self.stop.lock().unwrap();
        if stop.as_deref() == Some(name) {
            self.stopped.lock().unwrap().extend(stop.take());
            drop(stop);
            panic!("stopped at {name}");
        }
    }
}

/// blobd as maild sees it: real files, pins by owner, shares and a sweep.
pub(crate) struct Stand {
    root: tempfile::TempDir,
    pub state: Mutex<State>,
    /// A put waits while a test holds this.
    pub gate: tokio::sync::Mutex<()>,
}

pub(crate) struct State {
    pub pins: BTreeSet<(String, String)>,
    pub down: bool,
    /// Go down after this many more calls.
    pub calls_left: Option<usize>,
    /// Do this command, then lose the answer.
    pub lose: Option<&'static str>,
    /// Leave this command waiting in blobd, without an answer.
    pub delay: Option<&'static str>,
    pub block_pin: Option<String>,
    pub share: u64,
    pub total: u64,
    pub lane: String,
    pub calls: Vec<String>,
}

impl Stand {
    pub fn new() -> Arc<Self> {
        Self::at(tempfile::tempdir().unwrap())
    }

    pub fn at(root: tempfile::TempDir) -> Arc<Self> {
        Arc::new(Self {
            root,
            gate: Default::default(),
            state: Mutex::new(State {
                pins: BTreeSet::new(),
                down: false,
                calls_left: None,
                lose: None,
                delay: None,
                block_pin: None,
                share: 1 << 40,
                total: 1 << 40,
                lane: String::new(),
                calls: Vec::new(),
            }),
        })
    }

    pub fn path(&self, hash: &str) -> PathBuf {
        mds::blob::blob_path(self.root.path(), &mds::blob::from_hex(hash).unwrap())
    }

    /// Bytes that are there without anyone's pin, as another service's are.
    pub fn plant(&self, bytes: &[u8]) -> String {
        let source = self.root.path().join("source");
        std::fs::write(&source, bytes).unwrap();
        let (hash, _) =
            mds::blob::put_path(self.root.path(), &source, mds::blob::PutMode::Copy).unwrap();
        std::fs::remove_file(source).unwrap();
        mds::blob::hex(&hash)
    }

    pub fn pins(&self, owner: &str) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let of_owner = state.pins.iter().filter(|(name, _)| name == owner);
        of_owner.map(|(_, hash)| hash.clone()).collect()
    }

    fn size(&self, hash: &str) -> Option<u64> {
        std::fs::metadata(self.path(hash))
            .ok()
            .map(|file| file.len())
    }

    fn used(&self, state: &State, owner: Option<&str>) -> u64 {
        let counted = state
            .pins
            .iter()
            .filter(|(name, _)| owner.is_none_or(|o| o == name));
        counted.map(|(_, hash)| self.size(hash).unwrap_or(0)).sum()
    }

    fn pin(&self, state: &mut State, owner: &str, hash: &str) -> Result<bool, CallError> {
        let size = self
            .size(hash)
            .ok_or_else(|| CallError::Refused("blob is not here".into()))?;
        let key = (owner.to_owned(), hash.to_owned());
        if state.pins.contains(&key) {
            return Ok(false);
        }
        if self.used(state, Some(owner)) + size > state.share
            || self.used(state, None) + size > state.total
        {
            return Err(CallError::Refused("quota".into()));
        }
        Ok(state.pins.insert(key))
    }

    fn answer(&self, command: &str, args: &Value) -> Result<Value, CallError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(command.into());
        match &mut state.calls_left {
            Some(0) => {
                state.calls_left = None;
                state.down = true;
            }
            Some(left) => *left -= 1,
            None => {}
        }
        if state.down {
            return Err(CallError::Failed("blobd is down".into()));
        }
        if state.delay == Some(command) {
            state.delay = None;
            return Err(CallError::Failed("no answer yet".into()));
        }
        let owner = args["owner"].as_str().unwrap_or_default();
        let hash = args["blob"].as_str().map_or("", |id| &id[3..]);
        let answer = match command {
            "blob.put" => {
                assert_eq!(args["mode"], "reflink");
                assert!(args.get("name").is_none() && args.get("mime").is_none());
                let source = PathBuf::from(args["path"].as_str().unwrap());
                let staged = std::fs::metadata(&source).unwrap();
                assert_eq!(staged.permissions().mode() & 0o777, 0o640);
                let size = staged.len();
                if self.used(&state, Some(owner)) + size > state.share {
                    return Err(CallError::Refused("quota".into()));
                }
                let (hash, size) =
                    mds::blob::put_path(self.root.path(), &source, mds::blob::PutMode::Reflink)
                        .map_err(|err| CallError::Refused(err.to_string()))?;
                let hash = mds::blob::hex(&hash);
                self.pin(&mut state, owner, &hash)?;
                json!({"blob": blob_id(&hash), "size": size})
            }
            "blob.pin" => json!({"pinned": self.pin(&mut state, owner, hash)?}),
            "blob.unpin" => {
                json!({"pinned": state.pins.remove(&(owner.to_owned(), hash.to_owned()))})
            }
            "blob.stat" => {
                let pins: Vec<_> = state.pins.iter().filter(|(_, held)| held == hash).collect();
                json!({
                    "present": self.size(hash).is_some(), "size": self.size(hash),
                    "pins": pins.iter().map(|(name, _)| name).collect::<Vec<_>>(),
                })
            }
            "blob.path" => {
                self.size(hash)
                    .ok_or_else(|| CallError::Refused("blob is not here".into()))?;
                json!({"path": self.path(hash)})
            }
            "blob.quota" => json!({
                "owners": {owner: {"used": self.used(&state, Some(owner)), "limit": state.share, "reserved": 0}},
                "total": {"used": self.used(&state, None), "limit": state.total, "reserved": 0},
            }),
            "blob.gc" => {
                let kept: BTreeSet<_> = state.pins.iter().map(|(_, hash)| hash.clone()).collect();
                for hash in self.stored() {
                    if !kept.contains(&hash) {
                        std::fs::remove_file(self.path(&hash)).unwrap();
                    }
                }
                json!({"skipped": {"young": 0}})
            }
            "blob.props.get" => json!({"bind": state.lane}),
            other => panic!("unexpected {other}"),
        };
        if state.lose == Some(command) {
            state.lose = None;
            return Err(CallError::Failed("the answer was lost".into()));
        }
        Ok(answer)
    }

    /// Every blob on disk.
    pub fn stored(&self) -> Vec<String> {
        fn walk(directory: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), found);
                } else if name.len() == 64 {
                    found.push(name);
                }
            }
        }
        let mut found = Vec::new();
        walk(self.root.path(), &mut found);
        found.sort();
        found
    }
}

impl Blobd for Stand {
    fn call<'a>(&'a self, command: &'a str, args: Value, _wait: Duration) -> Answer<'a> {
        Box::pin(async move {
            let blocked = command == "blob.pin"
                && self
                    .state
                    .lock()
                    .unwrap()
                    .block_pin
                    .take_if(|owner| args["owner"] == owner.as_str())
                    .is_some();
            if command == "blob.put" || blocked {
                drop(self.gate.lock().await);
            }
            self.answer(command, &args)
        })
    }
}

impl Files {
    /// All that the worker would do now. Where the worker itself is busy with
    /// an account this waits for it, and then looks again: its answer may be
    /// from before the test moved the clock.
    pub(crate) async fn tidy(self: &Arc<Self>) {
        for set in self.mds.list_sets().unwrap() {
            let lane = self.lane(&set).write_owned().await;
            self.give_back(set, lane).await;
        }
        let _ = self.sweep().await;
    }

    /// A download of a longer file than fits ahead of its reader.
    pub(crate) async fn download(
        self: &Arc<Self>,
        set: SetId,
        hash: &str,
    ) -> Option<Pin<Box<impl tokio_stream::Stream<Item = std::io::Result<Vec<u8>>> + use<>>>> {
        let reading = self.reading(set, hash);
        let (_, size) = reading.find().await.unwrap()?;
        Some(Box::pin(reading.open(size).await.unwrap().stream(0, size)))
    }

    /// How many uploads are in progress, and what they may still write.
    fn coming(&self) -> (usize, u128) {
        let arriving = self.arriving();
        let uploads = arriving.owners.values().map(|(uploads, _)| uploads);
        (uploads.sum(), arriving.to_write)
    }
}

/// One account's files, without the rest of maild.
struct Bench {
    files: Arc<Files>,
    worker: Option<Worker>,
    stand: Arc<Stand>,
    set: SetId,
    owner: String,
    _root: tempfile::TempDir,
}

impl Bench {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mds = Arc::new(SqliteCasMds::open(root.path().join("mds")).unwrap());
        let set = SetId(uuid::Uuid::new_v4());
        mds.create_set(&set).unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE accounts(id INTEGER PRIMARY KEY AUTOINCREMENT, chat_key TEXT);
             INSERT INTO accounts(chat_key) VALUES('key');",
        )
        .unwrap();
        crate::db::account::migrate_chat_keys(&mut db).unwrap();
        let stand = Stand::new();
        let stage = root.path().join("stage");
        let (files, worker) = Files::new(mds, Arc::new(Mutex::new(db)), stand.clone(), stage);
        files.clear_stage().unwrap();
        Self {
            files,
            worker: Some(worker),
            stand,
            set,
            owner: owner("key"),
            _root: root,
        }
    }

    async fn hold(&self, hash: &str) -> Result<Taken, FileError> {
        let lane = self.files.lane(&self.set).read_owned().await;
        self.files
            .hold(
                lane,
                self.set,
                self.owner.clone(),
                vec![hash.into()],
                CALL_WAIT,
            )
            .await
    }

    async fn send(
        &self,
        size: u64,
        body: impl tokio_stream::Stream<Item = Result<Vec<u8>, String>>,
    ) -> Result<(ChatFile, i64), FileError> {
        let (name, kind) = ("a.txt".into(), "text/plain".into());
        let body = Box::pin(body);
        self.files
            .upload(self.set, self.owner.clone(), name, kind, size, body)
            .await
    }

    /// No staged file, no upload and no pin.
    fn assert_nothing_kept(&self) {
        assert_eq!(std::fs::read_dir(&self.files.stage).unwrap().count(), 0);
        let now = self.files.now();
        assert!(
            table::needed(&self.files.mds, &self.set, now)
                .unwrap()
                .is_empty()
        );
        assert!(self.stand.pins(&self.owner).is_empty());
    }

    /// Start maild's part again, at the same time of day.
    fn restart(&mut self) {
        let later = self.files.testing.later();
        let (files, worker) = Files::new(
            self.files.mds.clone(),
            self.files.db.clone(),
            self.stand.clone(),
            self.files.stage.clone(),
        );
        files.testing.pass(Duration::from_millis(later as u64));
        (self.files, self.worker) = (files, Some(worker));
    }

    /// A file that is pinned for an upload, and the upload has run out.
    async fn expired(&self) {
        let hash = self.stand.plant(b"bytes");
        let mut taken = self.hold(&hash).await.unwrap();
        taken.pin(&hash, 5).await.unwrap();
        self.upload(&hash, self.files.now() + millis(DAY));
        taken.finish().await;
        self.files.testing.pass(DAY);
    }

    fn upload(&self, hash: &str, expires_at: i64) {
        let file = ChatFile {
            hash: hash.into(),
            name: "a.txt".into(),
            kind: "text/plain".into(),
            size: 5,
        };
        table::add_upload(&self.files.mds, &self.set, &file, expires_at).unwrap();
    }

    fn held(&self) -> i64 {
        self.files
            .mds
            .with_set_read(&self.set, |db| {
                Ok(db
                    .query_row("SELECT COUNT(*) FROM mail_file_pins", [], |r| r.get(0))
                    .unwrap())
            })
            .unwrap()
    }
}

const DAY: Duration = Duration::from_secs(86_400);

#[tokio::test]
async fn an_upload_keeps_its_pin_until_it_expires() {
    let b = Bench::new();
    let hash = b.stand.plant(b"bytes");
    let mut taken = b.hold(&hash).await.unwrap();
    taken.pin(&hash, 5).await.unwrap();
    // The check cannot run between the pin and the row that needs it.
    let (dropped, next) = b.files.release(b.set).await;
    assert!(!dropped && next.is_some());
    assert_eq!(b.stand.pins(&b.owner), std::slice::from_ref(&hash));
    b.upload(&hash, b.files.now() + millis(DAY));
    taken.finish().await;

    let (dropped, next) = b.files.release(b.set).await;
    assert!(!dropped);
    assert!(next.unwrap() > b.files.now());
    b.files.testing.pass(DAY);
    let (dropped, next) = b.files.release(b.set).await;
    assert!(dropped);
    assert_eq!(next, None);
    assert_eq!(b.held(), 0);
    assert!(b.stand.pins(&b.owner).is_empty());
    b.files.sweep().await.unwrap();
    assert!(b.stand.stored().is_empty());
}

/// The worker has judged an account when the clock moves on. Its pin stays a
/// little longer, and the next look gives it back.
#[tokio::test]
async fn a_busy_account_is_looked_at_again() {
    let b = Bench::new();
    let hash = b.stand.plant(b"bytes");
    let mut taken = b.hold(&hash).await.unwrap();
    taken.pin(&hash, 5).await.unwrap();
    b.upload(&hash, b.files.now() + millis(DAY));
    taken.finish().await;

    let worker = b.files.lane(&b.set).write_owned().await;
    b.files.testing.pass(DAY);
    let (dropped, next) = b.files.release(b.set).await;
    assert!(!dropped);
    assert!(next.unwrap() <= b.files.now() + millis(BUSY_RETRY));
    assert_eq!(b.stand.pins(&b.owner), [hash]);
    let tidy = tokio::spawn({
        let files = b.files.clone();
        async move { files.tidy().await }
    });
    tokio::task::yield_now().await;
    assert!(!tidy.is_finished());
    drop(worker);
    tidy.await.unwrap();
    assert!(b.stand.pins(&b.owner).is_empty());
}

/// Two accounts that shared a lane when there were 64 for all.
#[tokio::test]
async fn accounts_do_not_wait_for_each_other() {
    let b = Bench::new();
    b.expired().await;
    let other = SetId(uuid::Uuid::from_u128(b.set.0.as_u128() ^ (1 << 100)));
    let sending = b.files.lane(&other).read_owned().await;
    assert!(b.files.release(b.set).await.0);
    assert!(b.stand.pins(&b.owner).is_empty());
    drop(sending);

    let _giving_back = b.files.lane(&other).write_owned().await;
    let hash = "0".repeat(64);
    let held = tokio::time::timeout(Duration::from_secs(10), b.hold(&hash)).await;
    let _taken = held.unwrap().unwrap();
    // Only the lanes that someone has are kept, and the last one asked for.
    for _ in 0..1000 {
        b.files.lane(&SetId(uuid::Uuid::new_v4()));
    }
    assert_eq!(b.files.lanes.lock().unwrap().len(), 3);
    assert!(b.files.lane(&b.set).try_write().is_err());
    assert!(b.files.lane(&other).try_read().is_err());
}

#[tokio::test]
async fn a_pin_left_by_a_stop_is_given_back() {
    for stop in ["held", "pinned", "unpinned"] {
        let b = Bench::new();
        let hash = b.stand.plant(b"bytes");
        b.files.testing.stop_at(Some(stop));
        let stopped = {
            let (files, set, owner, hash) = (b.files.clone(), b.set, b.owner.clone(), hash.clone());
            tokio::spawn(async move {
                let lane = files.lane(&set).read_owned().await;
                let mut taken = files
                    .hold(lane, set, owner, vec![hash.clone()], CALL_WAIT)
                    .await
                    .unwrap();
                taken.pin(&hash, 5).await.unwrap();
                files.point("pinned");
                taken.finish().await;
                files.release(set).await;
            })
            .await
        };
        assert!(stopped.unwrap_err().is_panic(), "{stop}");
        assert_eq!(b.held(), 1, "{stop}");
        // A call from before the stop could still be running in blobd.
        b.files.testing.pass(CALL_WAIT + LATE_CALL);
        b.files.release(b.set).await;
        assert_eq!(b.held(), 0, "{stop}");
        assert!(b.stand.pins(&b.owner).is_empty(), "{stop}");
    }
}

async fn within_ten_seconds(done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// Down to the bytes, wherever a give-back stopped.
#[tokio::test]
async fn a_start_brings_back_the_space_after_a_stop() {
    let mut b = Bench::new();
    b.expired().await;
    b.files.testing.stop_at(Some("unpinned"));
    let stopped = b.worker.take().unwrap().spawn().await;
    assert!(stopped.unwrap_err().is_panic());
    assert!(b.stand.pins(&b.owner).is_empty());
    assert_eq!((b.held(), b.stand.stored().len()), (1, 1));
    b.restart();
    let worker = b.worker.take().unwrap().spawn();
    within_ten_seconds(|| b.stand.stored().is_empty()).await;
    assert_eq!(b.held(), 0);
    worker.abort();

    // The row went too, but the sweep never came.
    let mut b = Bench::new();
    b.expired().await;
    b.files.release(b.set).await;
    assert_eq!((b.held(), b.stand.stored().len()), (0, 1));
    b.restart();
    let worker = b.worker.take().unwrap().spawn();
    within_ten_seconds(|| b.stand.stored().is_empty()).await;
    worker.abort();
}

#[tokio::test]
async fn a_lost_answer_to_an_unpin_brings_back_the_space() {
    let mut b = Bench::new();
    let worker = b.worker.take().unwrap().spawn();
    // The sweep at the start is over.
    let swept = || {
        b.stand
            .state
            .lock()
            .unwrap()
            .calls
            .contains(&"blob.gc".into())
    };
    within_ten_seconds(swept).await;
    b.stand.state.lock().unwrap().lose = Some("blob.unpin");
    b.expired().await;
    b.files.look(b.set);
    within_ten_seconds(|| b.stand.state.lock().unwrap().lose.is_none()).await;
    b.files.look(b.set);
    within_ten_seconds(|| b.stand.stored().is_empty()).await;
    assert_eq!(b.held(), 0);
    worker.abort();
}

#[tokio::test]
async fn a_lost_answer_is_looked_up_and_an_unknown_one_waits() {
    let b = Bench::new();
    let hash = b.stand.plant(b"bytes");
    b.stand.state.lock().unwrap().lose = Some("blob.pin");
    let mut taken = b.hold(&hash).await.unwrap();
    taken.pin(&hash, 5).await.unwrap();
    drop(taken);

    let mut taken = b.hold(&hash).await.unwrap();
    b.stand.state.lock().unwrap().down = true;
    assert!(matches!(
        taken.pin(&hash, 5).await,
        Err(FileError::Unavailable)
    ));
    taken.finish().await;
    b.stand.state.lock().unwrap().down = false;
    // Judging it now could miss a pin that blobd is only about to take.
    assert!(!b.files.release(b.set).await.0);
    assert_eq!(b.held(), 1);
    b.files.testing.pass(CALL_WAIT + LATE_CALL);
    // And a blobd that is away keeps the note for another time.
    b.stand.state.lock().unwrap().down = true;
    let (dropped, next) = b.files.release(b.set).await;
    assert!(!dropped && next.is_some());
    assert_eq!(b.held(), 1);
    b.stand.state.lock().unwrap().down = false;
    assert!(b.files.release(b.set).await.0);
    assert_eq!(b.held(), 0);
}

#[tokio::test]
async fn one_holder_does_not_end_anothers_hold() {
    let b = Bench::new();
    let hash = b.stand.plant(b"bytes");
    let mut first = b.hold(&hash).await.unwrap();
    let mut second = b.hold(&hash).await.unwrap();
    // The second pin is still on its way when the first send has failed.
    b.stand.state.lock().unwrap().delay = Some("blob.pin");
    assert!(second.pin(&hash, 5).await.is_err());
    second.finish().await;
    first.pin(&hash, 5).await.unwrap();
    first.finish().await;
    let (forgot, next) = b.files.release(b.set).await;
    assert!(!forgot && next.is_some());
    assert_eq!(b.held(), 1);
    b.files.testing.pass(CALL_WAIT + LATE_CALL);
    assert!(b.files.release(b.set).await.0);
    assert_eq!(b.held(), 0);

    // A holder that crashed counts until its own time, and then never again.
    let crashed = b.hold(&hash).await.unwrap();
    let mut good = b.hold(&hash).await.unwrap();
    drop(crashed);
    good.pin(&hash, 5).await.unwrap();
    b.upload(&hash, b.files.now() + millis(DAY));
    good.finish().await;
    b.files.testing.pass(DAY - Duration::from_secs(1));
    b.files.release(b.set).await;
    let again = b.hold(&hash).await.unwrap();
    b.files.testing.pass(Duration::from_secs(1));
    again.finish().await;
    assert!(b.files.release(b.set).await.0);
    assert_eq!(b.held(), 0);
}

/// The first put has no answer, and by the second the share is used up. The
/// first may still land, so its pin is not judged yet.
#[tokio::test]
async fn a_refused_second_put_does_not_settle_the_first() {
    let b = Bench::new();
    b.stand.state.lock().unwrap().delay = Some("blob.put");
    let stand = b.stand.clone();
    let sent = b.send(
        1000,
        async_stream::stream! {
            stand.state.lock().unwrap().share = 999;
            yield Ok(vec![7; 1000]);
        },
    );
    assert!(matches!(sent.await, Err(FileError::Share)));
    b.files.release(b.set).await;
    assert_eq!(b.held(), 1);
    b.files.testing.pass(Duration::from_secs(300));
    b.files.release(b.set).await;
    assert_eq!(b.held(), 0);
}

fn chunks(sizes: &[usize]) -> impl tokio_stream::Stream<Item = Result<Vec<u8>, String>> {
    tokio_stream::iter(
        sizes
            .iter()
            .map(|size| Ok(vec![7; *size]))
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn a_failed_upload_leaves_no_file_and_no_row() {
    let b = Bench::new();
    for sizes in [[500, 400], [500, 600]] {
        let wrong = b.send(1000, chunks(&sizes)).await;
        assert!(matches!(wrong, Err(FileError::Incomplete)));
        b.assert_nothing_kept();
    }
    *b.files.testing.full_after.lock().unwrap() = Some(600);
    let full = b.send(1000, chunks(&[500, 500])).await;
    assert!(matches!(full, Err(FileError::Space)));
    b.assert_nothing_kept();
    *b.files.testing.full_after.lock().unwrap() = None;

    // The share runs out between the check and blobd's own.
    let stand = b.stand.clone();
    let late = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![7; 500]);
            stand.state.lock().unwrap().share = 999;
            yield Ok(vec![7; 500]);
        },
    );
    assert!(matches!(late.await, Err(FileError::Share)));
    b.assert_nothing_kept();
    b.files.release(b.set).await;
    assert_eq!(b.held(), 0);
    assert_eq!(b.files.coming(), (0, 0));
}

#[tokio::test]
async fn uploads_in_progress_count_against_the_free_space() {
    let b = Bench::new();
    *b.files.testing.free.lock().unwrap() = Some(256 * 1024 * 1024 + 2500);
    let files = &b;
    let first = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![7; 500]);
            let second = files.send(1000, chunks(&[1000])).await;
            assert!(matches!(second, Err(FileError::Space)));
            yield Ok(vec![7; 500]);
        },
    );
    first.await.unwrap();
    b.send(1000, chunks(&[1000])).await.unwrap();

    // What is on the disk already is no longer to come: 1000 of this one, and
    // twice 700 of the next.
    let first = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![7; 1000]);
            files.send(700, chunks(&[700])).await.unwrap();
        },
    );
    first.await.unwrap();
    assert_eq!(b.files.coming(), (0, 0));
}

/// The client goes away after its last byte, while blobd copies the file.
#[tokio::test]
async fn an_upload_keeps_its_space_until_blobd_has_the_file() {
    let b = Bench::new();
    drop(b.hold(&"0".repeat(64)).await.unwrap());
    let gate = b.stand.gate.lock().await;
    let (files, set, owner) = (b.files.clone(), b.set, b.owner.clone());
    let sent = tokio::spawn(async move {
        let (name, kind) = ("a".into(), "text/plain".into());
        files
            .upload(set, owner, name, kind, 1000, chunks(&[1000]))
            .await
    });
    within_ten_seconds(|| b.held() == 2).await;
    sent.abort();
    assert!(sent.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(b.files.coming(), (1, 1000));
    drop(gate);
    within_ten_seconds(|| b.files.coming() == (0, 0)).await;
    assert_eq!(std::fs::read_dir(&b.files.stage).unwrap().count(), 0);
    // The upload is good all the same.
    let needed = || table::needed(&b.files.mds, &b.set, b.files.now()).unwrap();
    within_ten_seconds(|| !needed().is_empty()).await;
    assert_eq!(needed(), b.stand.pins(&b.owner));
}

#[tokio::test]
async fn uploads_in_progress_count_against_the_share() {
    let b = Bench::new();
    b.stand.state.lock().unwrap().share = 2500;
    let files = &b;
    let second = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![2; 500]);
            let third = files.send(1000, chunks(&[1000])).await;
            assert!(matches!(third, Err(FileError::Share)));
            yield Ok(vec![2; 500]);
        },
    );
    let first = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![1; 500]);
            second.await.unwrap();
            yield Ok(vec![1; 500]);
        },
    );
    first.await.unwrap();
    assert_eq!(b.stand.pins(&b.owner).len(), 2);
    assert_eq!(b.files.coming(), (0, 0));
}

#[tokio::test]
async fn an_accepted_upload_has_a_total_time() {
    let b = Bench::new();
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    // No single wait is long.
    let slow = b.send(
        100_000,
        async_stream::stream! {
            loop {
                yield Ok(vec![7]);
                tokio::time::sleep(Duration::from_secs(50)).await;
            }
        },
    );
    assert!(matches!(slow.await, Err(FileError::Slow)));
    let lasted = started.elapsed().as_secs();
    assert!((600..=610).contains(&lasted), "{lasted}");
    b.assert_nothing_kept();
    assert_eq!(b.files.coming(), (0, 0));

    let steady = b.send(
        1000,
        async_stream::stream! {
            for _ in 0..10 {
                yield Ok(vec![7; 100]);
                tokio::time::sleep(Duration::from_secs(50)).await;
            }
        },
    );
    steady.await.unwrap();
    // 5 GiB at 256 KiB a second, and ten minutes.
    assert_eq!(upload::time_for(5 << 30), Duration::from_secs(20_480 + 600));
}

#[tokio::test]
async fn blobd_stops_during_an_upload() {
    let b = Bench::new();
    let stand = b.stand.clone();
    let cut = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![7; 500]);
            stand.state.lock().unwrap().down = true;
            yield Ok(vec![7; 500]);
        },
    );
    assert!(matches!(cut.await, Err(FileError::Unavailable)));
    b.assert_nothing_kept();
    b.stand.state.lock().unwrap().down = false;
    // Only the answer is lost: the upload is good.
    b.stand.state.lock().unwrap().lose = Some("blob.put");
    let (file, _) = b.send(1000, chunks(&[1000])).await.unwrap();
    assert_eq!(b.stand.pins(&b.owner), [file.hash]);
    b.files.testing.pass(DAY);
    b.files.release(b.set).await;
    b.assert_nothing_kept();
    assert_eq!(b.held(), 0);
}

#[tokio::test]
async fn a_lane_that_comes_up_during_an_upload_ends_it() {
    let b = Bench::new();
    let stand = b.stand.clone();
    let sent = b.send(
        1000,
        async_stream::stream! {
            yield Ok(vec![7; 500]);
            stand.state.lock().unwrap().lane = "192.0.2.1:9000".into();
            yield Ok(vec![7; 500]);
        },
    );
    assert!(matches!(sent.await, Err(FileError::Unavailable)));
    b.assert_nothing_kept();
    let calls = b.stand.state.lock().unwrap().calls.clone();
    assert!(!calls.contains(&"blob.put".into()), "{calls:?}");
}

/// This runtime has one thread, which is this one.
#[tokio::test]
async fn a_staging_file_is_never_removed_on_an_async_thread() {
    let b = Bench::new();
    let gone = |uploads: usize| {
        let mut slow = b.files.testing.slow.lock().unwrap().clone();
        slow.retain(|(name, _)| *name == "remove_file");
        assert_eq!(slow.len(), uploads);
        let here = std::thread::current().id();
        assert!(slow.iter().all(|(_, thread)| *thread != here));
        assert_eq!(std::fs::read_dir(&b.files.stage).unwrap().count(), 0);
        assert_eq!(b.files.coming(), (0, 0));
    };
    b.send(1000, chunks(&[1000])).await.unwrap();
    gone(1);
    let short = b.send(1000, chunks(&[500])).await;
    assert!(matches!(short, Err(FileError::Incomplete)));
    gone(2);
    let long = b.send(1000, chunks(&[500, 600])).await;
    assert!(matches!(long, Err(FileError::Incomplete)));
    gone(3);
    let broken = tokio_stream::iter([Ok(vec![7; 500]), Err("broken".to_owned())]);
    let broken = b.send(1000, broken).await;
    assert!(matches!(broken, Err(FileError::Incomplete)));
    gone(4);
    *b.files.testing.full_after.lock().unwrap() = Some(600);
    let full = b.send(1000, chunks(&[500, 500])).await;
    assert!(matches!(full, Err(FileError::Space)));
    gone(5);
    tokio::time::pause();
    let late = async_stream::stream! {
        loop {
            yield Ok(Vec::new());
            tokio::time::sleep(Duration::from_secs(50)).await;
        }
    };
    let late = b.send(1000, late).await;
    assert!(matches!(late, Err(FileError::Slow)));
    gone(6);
}

/// So a retry never meets what is left of its first try.
#[tokio::test]
async fn a_failed_upload_is_answered_after_its_file_is_gone() {
    let b = Bench::new();
    *b.files.testing.removal.lock().unwrap() = Duration::from_millis(200);
    let nothing_left = || {
        assert_eq!(std::fs::read_dir(&b.files.stage).unwrap().count(), 0);
        assert_eq!(b.files.coming(), (0, 0));
    };
    let short = b.send(1000, chunks(&[500])).await;
    assert!(matches!(short, Err(FileError::Incomplete)));
    nothing_left();

    // An account without a store has no table of holds.
    let nobody = SetId(uuid::Uuid::new_v4());
    let (owner, name, kind) = (b.owner.clone(), "a".into(), "text/plain".into());
    let all = chunks(&[1000]);
    let not_held = b.files.upload(nobody, owner, name, kind, 1000, all);
    assert!(matches!(not_held.await, Err(FileError::Other(_))));
    nothing_left();

    b.files.testing.no_mode.store(true, Ordering::Relaxed);
    let no_mode = b.send(1000, chunks(&[1000])).await;
    assert!(matches!(no_mode, Err(FileError::Other(_))));
    nothing_left();
}

/// The client goes away while the one thread for slow work has other work.
#[test]
fn a_cancelled_upload_keeps_its_space_until_its_file_is_gone() {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().max_blocking_threads(1).build();
    runtime.unwrap().block_on(async {
        let b = Bench::new();
        let staged = || std::fs::read_dir(&b.files.stage).unwrap().count();
        let (send, half) = tokio::sync::oneshot::channel();
        let body = async_stream::stream! {
            yield Ok(vec![7; 500]);
            let _ = send.send(());
            std::future::pending::<()>().await;
        };
        let mut upload = Box::pin(b.send(1000, body));
        tokio::select! {
            _ = &mut upload => panic!("it has only half its bytes"),
            half = half => half.unwrap(),
        }
        let (done, is_done) = std::sync::mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || is_done.recv());
        drop(upload);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!((staged(), b.files.coming()), (1, (1, 1500)));
        done.send(()).unwrap();
        busy.await.unwrap().unwrap();
        within_ten_seconds(|| b.files.coming() == (0, 0)).await;
        assert_eq!(staged(), 0);
    });
}

/// This runtime has one thread, which is this one.
#[tokio::test]
async fn nothing_slow_runs_on_the_async_threads() {
    let mut b = Bench::new();
    let worker = b.worker.take().unwrap().spawn();
    b.send(1000, chunks(&[1000])).await.unwrap();
    let ran = |name| {
        let slow = b.files.testing.slow.lock().unwrap();
        slow.iter().any(|(ran, _)| *ran == name)
    };
    within_ten_seconds(|| ran("statvfs") && ran("list_sets")).await;
    worker.abort();
    let here = std::thread::current().id();
    let slow = b.files.testing.slow.lock().unwrap().clone();
    assert!(slow.iter().all(|(_, thread)| *thread != here), "{slow:?}");

    // Someone else has the account database for a while.
    let db = b.files.db.clone();
    let (locked, is_locked) = std::sync::mpsc::channel();
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        let _db = db.lock().unwrap();
        locked.send(()).unwrap();
        let _ = is_done.recv_timeout(Duration::from_secs(5));
    });
    is_locked.recv().unwrap();
    let started = std::time::Instant::now();
    let key = tokio::spawn(crate::files::http::chat_key(b.files.db.clone(), 1));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!key.is_finished());
    done.send(()).unwrap();
    assert_eq!(key.await.unwrap().unwrap().as_deref(), Some("key"));
    other.join().unwrap();
}

#[tokio::test]
async fn a_flood_of_looks_does_not_keep_others_waiting() {
    let mut b = Bench::new();
    b.expired().await;
    let busy = SetId(uuid::Uuid::new_v4());
    for _ in 0..100_000 {
        b.files.look(busy);
    }
    b.files.testing.stop_at(Some("unpinned"));
    let stopped = b.worker.take().unwrap().spawn().await;
    assert!(stopped.unwrap_err().is_panic());
    let looked = b.files.testing.looked.load(Ordering::Relaxed);
    assert!(looked < 1000, "{looked}");
}

/// How often this process has the file open.
fn open_files(path: &std::path::Path) -> usize {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter(|entry| {
            let link = std::fs::read_link(entry.as_ref().unwrap().path());
            link.is_ok_and(|link| link == path)
        })
        .count()
}

#[tokio::test]
async fn a_download_that_nobody_reads_ends_and_closes_its_file() {
    use tokio_stream::StreamExt;
    const SIZE: u64 = 4_000_000;
    let b = Bench::new();
    let hash = b.stand.plant(&vec![7; SIZE as usize]);
    let path = b.stand.path(&hash);
    let opened = b.files.reading(b.set, &hash).open(SIZE).await.unwrap();
    tokio::time::pause();
    let mut body = Box::pin(opened.stream(0, SIZE));
    let mut got = body.next().await.unwrap().unwrap().len() as u64;
    // However long the file is, only what was handed over gives it more time:
    // the piece that came, and two that wait.
    let given = open::time_for(3 * 256 * 1024);
    assert_eq!(given, Duration::from_secs(600 + 12));
    tokio::time::sleep(given - Duration::from_secs(1)).await;
    assert_eq!(open_files(&path), 1);
    // Nobody polls the body now.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(open_files(&path), 0);
    let end = loop {
        match body.next().await {
            Some(Ok(piece)) => got += piece.len() as u64,
            end => break end,
        }
    };
    assert!(matches!(end, Some(Err(_))), "{end:?}");
    // Only a few pieces had been read ahead.
    assert!(got <= 1 << 20, "{got}");
}

/// The slowest line that is allowed takes much longer than ten minutes. One
/// at half its speed is cut off once it is ten minutes behind.
#[tokio::test]
async fn a_slow_download_goes_on_while_it_keeps_up() {
    use tokio_stream::StreamExt;
    const SIZE: usize = 50_000_000;
    let b = Bench::new();
    let hash = b.stand.plant(&vec![7; SIZE]);
    tokio::time::pause();
    for (seconds, whole) in [(4, true), (8, false)] {
        let started = tokio::time::Instant::now();
        let opened = b.files.reading(b.set, &hash).open(SIZE as u64).await;
        let mut body = Box::pin(opened.unwrap().stream(0, SIZE as u64));
        let mut got = 0;
        let end = loop {
            match body.next().await {
                Some(Ok(piece)) => got += piece.len(),
                end => break end,
            }
            // 256 KiB in four seconds is the slowest rate.
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        };
        assert_eq!((end.is_none(), got == SIZE), (whole, whole), "{end:?}");
        let lasted = started.elapsed().as_secs();
        let expected = if whole { 750..800 } else { 1200..1260 };
        assert!(expected.contains(&lasted), "{lasted}");
    }
}

#[tokio::test]
async fn a_download_whose_reader_leaves_closes_its_file_at_once() {
    use tokio_stream::StreamExt;
    const SIZE: u64 = 4_000_000;
    let b = Bench::new();
    let hash = b.stand.plant(&vec![7; SIZE as usize]);
    let path = b.stand.path(&hash);
    let opened = b.files.reading(b.set, &hash).open(SIZE).await.unwrap();
    let mut body = Box::pin(opened.stream(0, SIZE));
    body.next().await.unwrap().unwrap();
    assert_eq!(open_files(&path), 1);
    drop(body);
    within_ten_seconds(|| open_files(&path) == 0).await;
}

/// Otherwise its blocks would be on the disk and in nobody's share.
#[tokio::test]
async fn a_file_keeps_its_pin_until_its_last_download_ends() {
    use tokio_stream::StreamExt;
    const SIZE: usize = 4_000_000;
    let mut b = Bench::new();
    let hash = b.stand.plant(&[7; SIZE]);
    let mut taken = b.hold(&hash).await.unwrap();
    taken.pin(&hash, SIZE as u64).await.unwrap();
    let mut file = ChatFile {
        hash: hash.clone(),
        name: "a".into(),
        kind: "text/plain".into(),
        size: SIZE as u64,
    };
    let expires = b.files.now() + millis(DAY);
    table::add_upload(&b.files.mds, &b.set, &file, expires).unwrap();
    // Another file, which nobody reads, goes at once.
    file.hash = b.stand.plant(b"bytes");
    let mut other = b.hold(&file.hash).await.unwrap();
    other.pin(&file.hash, 5).await.unwrap();
    table::add_upload(&b.files.mds, &b.set, &file, expires).unwrap();
    other.finish().await;
    taken.finish().await;

    let first = b.files.download(b.set, &hash).await.unwrap();
    let mut last = b.files.download(b.set, &hash).await.unwrap();
    last.next().await.unwrap().unwrap();
    b.files.testing.pass(DAY);
    let mine = std::slice::from_ref(&hash);
    assert_eq!(b.files.release(b.set).await, (true, None));
    assert_eq!(b.stand.pins(&b.owner), mine);
    // The account has it no longer, so there is no way to begin another.
    assert!(b.files.download(b.set, &hash).await.is_none());

    let worker = b.worker.take().unwrap().spawn();
    let swept = || {
        let state = b.stand.state.lock().unwrap();
        state.calls.iter().any(|call| call == "blob.gc")
    };
    within_ten_seconds(swept).await;
    let path = b.stand.path(&hash);
    drop(first);
    within_ten_seconds(|| open_files(&path) == 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!((b.held(), b.stand.pins(&b.owner).as_slice()), (1, mine));
    drop(last);
    within_ten_seconds(|| b.stand.stored().is_empty()).await;
    assert_eq!(b.held(), 0);
    assert!(b.stand.pins(&b.owner).is_empty());
    assert!(b.files.readers.lock().unwrap().is_empty());
    worker.abort();
}

#[tokio::test]
async fn a_start_empties_the_staging_directory() {
    let b = Bench::new();
    std::fs::write(b.files.stage.join("0123.upload"), "left").unwrap();
    std::fs::write(b.files.stage.join("README"), "not ours").unwrap();
    b.files.clear_stage().unwrap();
    let left: Vec<_> = std::fs::read_dir(&b.files.stage)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["README"]);
}

#[tokio::test]
async fn the_worker_gives_back_the_pins_of_a_removed_account() {
    let mut b = Bench::new();
    let hash = b.stand.plant(b"bytes");
    let mut taken = b.hold(&hash).await.unwrap();
    taken.pin(&hash, 5).await.unwrap();
    b.upload(&hash, b.files.now() + millis(DAY));
    taken.finish().await;
    let worker = b.worker.take().unwrap().spawn();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.stand.pins(&b.owner), std::slice::from_ref(&hash));
    // Nothing is due, so it says nothing to blobd.
    let calls = b.stand.state.lock().unwrap().calls.len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.stand.state.lock().unwrap().calls.len(), calls);

    b.files
        .db
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts", [])
        .unwrap();
    b.files.look_everywhere();
    within_ten_seconds(|| b.stand.stored().is_empty()).await;
    assert_eq!(b.held(), 0);
    worker.abort();
}
