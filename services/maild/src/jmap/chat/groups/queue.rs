// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::Ordering::Relaxed;
use tokio::sync::{Notify, mpsc, oneshot};

pub(super) type Route = (i32, String, String);
// None is a nudge: look again, but keep the delay. Otherwise sweeps would
// hold a route in its own task, and refused sends would reset its delay.
type Done = Option<oneshot::Sender<()>>;
const SWEEP_SECONDS: u64 = 300;

impl Queues {
    pub(super) fn membership(&self, id: &str) -> &std::sync::RwLock<()> {
        let stripe = blake3::hash(id.as_bytes()).as_bytes()[0] as usize;
        &self.membership[stripe % self.membership.len()]
    }

    pub(super) fn lane(&self, account: i32) -> std::sync::MutexGuard<'_, ()> {
        self.lanes[account as usize % self.lanes.len()]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::jmap::chat) fn handover(&self, account: i32) -> &std::sync::RwLock<()> {
        &self.delivery[account as usize % self.delivery.len()]
    }
}

#[derive(Default)]
pub(crate) struct Queues {
    pub(crate) account_removed: Notify,
    pub(crate) peers: peer::Peers,
    pub(crate) settings: crate::props::chat_neighbours::Settings,
    lanes: [Mutex<()>; 32],
    // Readers file concurrently. Discard takes the writer before checking
    // receipts and cancelling rows, so no copy can land behind its answer.
    delivery: [std::sync::RwLock<()>; 32],
    membership: [std::sync::RwLock<()>; 32],
    #[cfg(test)]
    pause: Mutex<Option<Pause>>,
    #[cfg(test)]
    pub(crate) passes: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) timers: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) fail_policy: std::sync::atomic::AtomicBool,
    retrying: Mutex<HashMap<(i32, String), Arc<Notify>>>,
    // A handoff during a pass can be behind its cursor. Remember it
    // until the sweep decides whether to sleep again or exit.
    sweeping: Mutex<HashMap<i32, bool>>,
    active: Mutex<HashMap<Route, mpsc::UnboundedSender<Done>>>,
}

#[cfg(test)]
struct Pause {
    point: &'static str,
    account: i32,
    reached: oneshot::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl Queues {
    pub(crate) fn pause_at(
        &self,
        point: &'static str,
        account: i32,
    ) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, wait) = oneshot::channel();
        let (go, resume) = std::sync::mpsc::channel();
        *self.pause.lock().unwrap() = Some(Pause {
            point,
            account,
            reached,
            resume,
        });
        (wait, go)
    }

    pub(super) fn checkpoint(&self, point: &str, account: i32) {
        let pause = self
            .pause
            .lock()
            .unwrap()
            .take_if(|p| p.account == account && p.point == point);
        if let Some(p) = pause {
            let _ = p.reached.send(());
            p.resume.recv_timeout(Duration::from_secs(15)).unwrap();
        }
    }
}

pub(crate) fn resume(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    pending: Vec<(i32, String)>,
) {
    let mut accounts = HashMap::<_, Vec<_>>::new();
    for (account, id) in pending {
        accounts.entry(account).or_default().push(id);
    }
    for (account, chats) in accounts {
        let home = Home {
            db: db.conn.clone(),
            store: store.clone(),
            domains: domains.clone(),
        };
        home.start_sweep(account, Some(chats));
    }
}

struct Parcel {
    chat: Chat,
    seq: i64,
    actor: Person,
    sent: String,
    revision: i64,
    event: Option<Change>,
    parent: Option<String>,
    hash: Option<String>,
    files: Vec<ChatFile>,
}

enum Outcome {
    Filed,
    Later,
    Dropped,
    Gone,
    ChatDisabled,
}

impl Parcel {
    fn excluded(&self, list: &List, key: &str) -> Option<Outcome> {
        let rev = self.revision;
        if list.revision < rev {
            return Some(Outcome::Later);
        }
        let receiver = list
            .seats
            .iter()
            .any(|s| s.key == key && s.joined <= rev && s.left.is_none_or(|l| l == rev));
        let sender = list
            .seats
            .iter()
            .any(|s| s.key == self.actor.key && s.joined <= rev && s.left.is_none_or(|l| l >= rev));
        (!receiver || !sender).then_some(Outcome::Dropped)
    }
}

impl Home {
    pub(super) fn refresh_routes(&self) {
        let routes: Vec<_> = self
            .store
            .groups
            .active
            .lock()
            .unwrap()
            .keys()
            .filter(|r| r.2.contains('@'))
            .cloned()
            .collect();
        for route in routes {
            self.signal(route, None);
        }
    }

    // Keep registration and successful removal in the sender lane with
    // the scan, so a later failure cannot lose its wake as a retry exits.
    pub(super) fn routes_in_lane(&self, account: i32, id: &str) -> Result<Vec<String>> {
        self.complete(account, id)?;
        let keys = self.store.read_chat(account,|db|db.prepare_cached(
            "SELECT DISTINCT member_key FROM mail_chat_copies WHERE chat_id=?1 AND state='waiting'")
            .map_err(sql)?.query_map([id],|r|r.get(0)).map_err(sql)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sql))?;
        let queues = &self.store.groups;
        if let Some(cancel) = queues
            .retrying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(account, id.to_owned()))
        {
            cancel.notify_one();
            #[cfg(test)]
            queues.timers.fetch_sub(1, Relaxed);
        }
        Ok(keys)
    }

    pub(super) fn wake(&self, account: i32, id: &str) {
        let id = id.to_owned();
        // Finish the list before starting the delivery deadline. This is
        // already on a blocking thread which survives a client disconnect.
        let lane = self.store.groups.lane(account);
        match self.routes_in_lane(account, &id) {
            Ok(keys) => {
                drop(lane);
                let waits: Vec<_> = keys
                    .into_iter()
                    .map(|key| self.start((account, id.clone(), key)))
                    .collect();
                tokio::runtime::Handle::current().block_on(async {
                    let _ = tokio::time::timeout(Duration::from_secs(1), async {
                        for wait in waits {
                            let _ = wait.await;
                        }
                    })
                    .await;
                });
            }
            Err(error) => {
                let chat = (account, id);
                let mut retrying = self
                    .store
                    .groups
                    .retrying
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let std::collections::hash_map::Entry::Vacant(slot) = retrying.entry(chat.clone())
                else {
                    return;
                };
                let cancel = Arc::new(Notify::new());
                slot.insert(cancel.clone());
                let home = self.clone();
                tracing::warn!(%error, "group change will be retried");
                #[cfg(test)]
                home.store
                    .groups
                    .timers
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::spawn(home.retry(chat, cancel));
            }
        }
    }

    async fn retry(self, chat: (i32, String), cancel: Arc<Notify>) {
        let mut delay = 1;
        loop {
            tokio::select! {
                () = cancel.notified() => return,
                () = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
            let (job, key) = (self.clone(), chat.clone());
            let token = cancel.clone();
            let scan = tokio::task::spawn_blocking(move || {
                let _lane = job.store.groups.lane(key.0);
                if !job
                    .store
                    .groups
                    .retrying
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &token))
                {
                    return Ok(Vec::new());
                }
                job.routes_in_lane(key.0, &key.1)
            });
            match scan.await {
                Ok(Ok(keys)) => {
                    for key in keys {
                        drop(self.start((chat.0, chat.1.clone(), key)));
                    }
                    return;
                }
                error => tracing::warn!(?error, "group change will be retried"),
            }
            delay = (2 * delay).min(300);
        }
    }

    pub(super) fn start(&self, route: Route) -> oneshot::Receiver<()> {
        let (done, wait) = oneshot::channel();
        self.signal(route, Some(done));
        wait
    }

    pub(super) fn signal(&self, route: Route, done: Done) {
        let mut active = self
            .store
            .groups
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sender = active.entry(route.clone()).or_insert_with(|| {
            let (sender, rx) = mpsc::unbounded_channel();
            let home = self.clone();
            tokio::spawn(async move { home.run(route, rx).await });
            sender
        });
        let _ = sender.send(done);
    }

    fn start_sweep(&self, account: i32, initial: Option<Vec<String>>) {
        let mut sweeping = self
            .store
            .groups
            .sweeping
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if sweeping.insert(account, true).is_none() {
            tokio::spawn(self.clone().sweep(account, initial));
        }
    }

    // Its last timer may outlive the last waiting copy: one read, once.
    async fn sweep(self, account: i32, mut initial: Option<Vec<String>>) {
        let queues = &self.store.groups;
        loop {
            if initial.is_none() {
                #[cfg(test)]
                queues.timers.fetch_add(1, Relaxed);
                tokio::time::sleep(Duration::from_secs(SWEEP_SECONDS)).await;
                #[cfg(test)]
                queues.timers.fetch_sub(1, Relaxed);
            }
            queues
                .sweeping
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(account, false);
            let home = self.clone();
            let chats = initial.take();
            let pass = tokio::task::spawn_blocking(move || home.sweep_pass(account, chats)).await;
            match pass {
                Ok(Ok(false)) => {
                    let mut sweeping = queues
                        .sweeping
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if !sweeping[&account] {
                        sweeping.remove(&account);
                        return;
                    }
                }
                Ok(Ok(true)) => {}
                error => tracing::warn!(?error, "group sweep will be retried"),
            }
        }
    }

    fn sweep_pass(&self, account: i32, initial: Option<Vec<String>>) -> Result<bool> {
        let chats = match initial {
            Some(chats) => chats,
            None => self.store.read_chat(account, |db| {
                db.prepare_cached(
                    "SELECT DISTINCT i.chat_id FROM mail_chat_line_info i
                     JOIN mail_chat_lines l USING(chat_id,seq)
                     WHERE l.mine=1 AND l.state='waiting' AND json_extract(i.sender,'$.account')=?1",
                )
                .map_err(sql)?
                .query_map([account], |r| r.get(0))
                .map_err(sql)?
                .collect::<rusqlite::Result<Vec<String>>>()
                .map_err(sql)
            })?,
        };
        let mut waiting = false;
        for id in chats {
            self.finish_proposals(account, &id);
            let _ = self.withdraw_pending(account, &id);
            let lane = self.store.groups.lane(account);
            let result = self.routes_in_lane(account, &id);
            drop(lane);
            match result {
                Ok(keys) => {
                    for key in keys {
                        waiting |= self.sweep_route((account, id.clone(), key));
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "group change will be retried");
                    waiting = true;
                }
            }
        }
        Ok(waiting)
    }

    fn sweep_route(&self, route: Route) -> bool {
        if route.2.contains('@') {
            self.signal(route, None);
            return false;
        }
        let active = &self.store.groups.active;
        let rx = {
            let mut routes = active.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(task) = routes.get(&route) {
                // It may have seen an empty queue already and be about to end.
                let _ = task.send(None);
                return false;
            }
            let (sender, rx) = mpsc::unbounded_channel();
            routes.insert(route.clone(), sender);
            rx
        };
        let (waiting, _) = self.drain(&route).unwrap_or_else(|error| {
            tracing::warn!(%error, "group delivery will be retried");
            (true, false)
        });
        let mut routes = active.lock().unwrap_or_else(PoisonError::into_inner);
        if rx.is_empty() {
            routes.remove(&route);
            waiting
        } else {
            // A send arrived during the drain. Give it its own immediate try.
            let home = self.clone();
            tokio::spawn(async move { home.run(route, rx).await });
            false
        }
    }

    async fn run(&self, route: Route, mut rx: mpsc::UnboundedReceiver<Done>) {
        let mut delay = 1;
        let mut callers = Vec::new();
        loop {
            while let Ok(done) = rx.try_recv() {
                if done.is_some() {
                    delay = 1;
                }
                callers.extend(done);
            }
            let (home, key) = (self.clone(), route.clone());
            let permit = if let Some((_, domain)) = route.2.split_once('@') {
                Some(
                    home.peer_slot(domain.split('.').next().unwrap_or_default())
                        .await,
                )
            } else {
                None
            };
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let waiting = home.drain(&key);
                #[cfg(test)]
                home.store.groups.checkpoint("drained", key.0);
                waiting
            })
            .await;
            let (waiting, arrived) = match result {
                Ok(Ok(pass)) => pass,
                error => {
                    tracing::warn!(?error, "group delivery will be retried");
                    (true, false)
                }
            };
            for done in callers.drain(..) {
                let _ = done.send(());
            }
            if !waiting || (delay >= SWEEP_SECONDS && !route.2.contains('@')) {
                let mut active = self
                    .store
                    .groups
                    .active
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if rx.is_empty() {
                    active.remove(&route);
                    if waiting {
                        self.start_sweep(route.0, None);
                    }
                    return;
                }
                continue;
            }
            // Lines that arrived show the way is open. Ask again at once, not
            // after a wait that doubled while nothing came.
            if arrived {
                delay = 1;
            }
            #[cfg(test)]
            self.store
                .groups
                .timers
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::select! {
                Some(done)=rx.recv()=>{
                    if done.is_some() {
                        delay=1;
                    }
                    callers.extend(done);
                }
                ()=tokio::time::sleep(Duration::from_secs(delay))=>delay=(delay*2).min(SWEEP_SECONDS)
            }
            #[cfg(test)]
            self.store
                .groups
                .timers
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn oldest(&self, (account, id, key): &Route) -> Result<Option<Parcel>> {
        #[cfg(test)]
        self.store
            .groups
            .passes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.store.read_chat(*account,|db|{
            let mut stmt=db.prepare_cached(
                "SELECT c.topic,q.seq,i.sender,i.sent_id,i.revision,i.event,p.parent_id,b.blob_hash,c.peer_key
                 FROM mail_chat_copies q JOIN mail_chats c USING(chat_id)
                 JOIN mail_chat_line_info i USING(chat_id,seq)
                 JOIN mail_chat_lines l USING(chat_id,seq)
                 LEFT JOIN mail_chat_links p USING(chat_id) LEFT JOIN item b ON b.id=l.item_id
                 WHERE q.chat_id=?1 AND q.member_key=?2 AND q.state='waiting' ORDER BY q.seq LIMIT 1").map_err(sql)?;
            let mut rows=stmt.query(params![id,key]).map_err(sql)?;
            let Some(r)=rows.next().map_err(sql)? else{return Ok(None)};
            let seq=r.get(1).map_err(sql)?;
            Ok(Some(Parcel{
                chat:Chat{id:id.clone(),topic:r.get(0).map_err(sql)?,peer_key:r.get(8).map_err(sql)?,addresses:Default::default()},
                seq,actor:serde_json::from_str(&r.get::<_,String>(2).map_err(sql)?).map_err(sql)?,
                sent:r.get(3).map_err(sql)?,revision:r.get(4).map_err(sql)?,
                event:r.get::<_,Option<String>>(5).map_err(sql)?.as_deref().map(serde_json::from_str).transpose().map_err(sql)?,
                parent:r.get(6).map_err(sql)?,hash:r.get(7).map_err(sql)?,
                files:crate::mailstore::files::of_line(db,id,seq)?,
            }))
        })?)
    }

    /// Passes the waiting lines on in order. Returns whether the route still
    /// waits, and whether a line reached the other end in this pass.
    fn drain(&self, route: &Route) -> Result<(bool, bool)> {
        let (account, id, key) = route;
        if key.contains('@') {
            // True once a line has arrived in this pass; the lines after it are quiet.
            let mut quiet = false;
            while let Some(p) = self.oldest(route)? {
                if self.park(route) {
                    return Ok((false, quiet));
                }
                let (waiting, filed) = if p.chat.peer_key.is_empty() {
                    self.forward_group(
                        *account,
                        key,
                        id,
                        p.seq,
                        &p.actor,
                        &p.sent,
                        p.hash.as_deref(),
                        p.revision,
                        p.event.is_some(),
                    )?
                } else {
                    self.forward(
                        *account,
                        key,
                        &p.chat,
                        p.seq,
                        &p.actor,
                        &p.sent,
                        p.hash.as_deref(),
                        quiet,
                    )?
                };
                if waiting {
                    if p.chat.peer_key.is_empty() && self.park_legacy_route(route) {
                        return Ok((false, quiet));
                    }
                    return Ok((!self.park(route), quiet));
                }
                quiet |= filed;
            }
            return Ok((false, quiet));
        }
        loop {
            let _delivery = self
                .store
                .groups
                .handover(*account)
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(parcel) = self.oldest(route)? else {
                return Ok((false, false));
            };
            let outcome = self.receive(key, &parcel)?;
            checkpoint("receipt");
            let (state, reason) = match outcome {
                Outcome::Filed => (None, None),
                Outcome::Later => return Ok((true, false)),
                Outcome::Dropped => (Some("dropped"), None),
                Outcome::Gone => (Some("gone"), None),
                Outcome::ChatDisabled => (Some("dropped"), Some("chatDisabled")),
            };
            self.store.with_mail_tx(*account,false,&account_id_to_setid(*account),|tx|{
                let db=tx.tx();
                if let Some(state)=state{
                    db.execute("UPDATE mail_chat_copies SET state=?4 WHERE chat_id=?1 AND member_key=?2 AND seq=?3",params![id,key,parcel.seq,state]).map_err(sql)?;
                    if let Some(reason)=reason {
                        db.execute(
                            "INSERT INTO mail_chat_attempts(chat_id,member_key,seq,reason)
                             VALUES(?1,?2,?3,?4)
                             ON CONFLICT(chat_id,member_key,seq) DO UPDATE SET reason=excluded.reason",
                            params![id,key,parcel.seq,reason],
                        ).map_err(sql)?;
                    }
                }else{
                    db.execute("DELETE FROM mail_chat_copies WHERE chat_id=?1 AND member_key=?2 AND seq=?3",params![id,key,parcel.seq]).map_err(sql)?;
                }
                progress(db,id,parcel.seq)
            })?;
            checkpoint("settled");
        }
    }

    fn receipt(&self, account: i32, id: &str, line: &str) -> Result<bool> {
        Ok(self.store.read_chat(account,|db|db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mail_chat_lines WHERE chat_id=?1 AND mine=0 AND line_id=?2)",
            params![id,line],|r|r.get(0)).map_err(sql))?)
    }

    // This boundary knows only the home list, the addressed store and the
    // packet. In particular it never opens the author's mail store.
    fn receive(&self, key: &str, p: &Parcel) -> Result<Outcome> {
        let id = &p.chat.id;
        let line = public_id(&p.actor.key, &p.sent);
        let receiver = {
            let db = self.conn()?;
            let Some(m) = member(&db, "chat_key", key)? else {
                if removed(&db, key)? {
                    return Ok(Outcome::Gone);
                }
                tracing::warn!("unknown group recipient key, check accounts database");
                return Ok(Outcome::Later);
            };
            m
        };
        if self.receipt(receiver.account, id, &line)? {
            return Ok(Outcome::Filed);
        }
        let Some(hash) = p.hash.as_deref() else {
            return Ok(Outcome::Dropped);
        };
        let (sender, list) = {
            let db = self.conn()?;
            if removed(&db, &p.actor.key)? {
                return Ok(Outcome::Dropped);
            }
            (member(&db, "chat_key", &p.actor.key)?, List::read(&db, id)?)
        };
        let (Some(sender), Some(list)) = (sender, list) else {
            tracing::warn!("missing group or author, check accounts database");
            return Ok(Outcome::Later);
        };
        if let Some(outcome) = p.excluded(&list, key) {
            return Ok(outcome);
        }
        if sender.access == ChatAccess::Off {
            return Ok(Outcome::Dropped);
        }
        match tokio::runtime::Handle::current().block_on(mailbox_pair_access(
            &self.db,
            &self.domains,
            &sender,
            &receiver.address,
            Some(&receiver),
        ))? {
            Some(ChatAccess::Off) => return Ok(Outcome::ChatDisabled),
            Some(ChatAccess::Open) => {}
            _ => return Ok(Outcome::Later),
        }
        let blob = mds::blob::from_hex(hash).ok_or_else(|| anyhow!("bad group message hash"))?;
        if receiver.quota > 0 && self.store.mds().blob_size(&blob)? > receiver.quota {
            return Ok(Outcome::Dropped);
        }
        let raw = self.store.mds().get_blob(&blob)?;
        let message = import(blob, &parse(&raw)?, datetime::Utc::now().timestamp_millis());
        let pins = if p.files.is_empty() {
            None
        } else {
            let service = self.store.files().ok_or(FileError::Unavailable)?;
            let set = self.store.account_set(receiver.account)?;
            let handle = tokio::runtime::Handle::current();
            match handle.block_on(service.take(set, files::owner(key), &p.files)) {
                Ok(pins) => Some(pins),
                Err(_) if handle.block_on(service.missing(&p.files)) => {
                    return Ok(Outcome::Dropped);
                }
                Err(e) => return Err(e.into()),
            }
        };
        #[cfg(test)]
        self.store.groups.checkpoint("prepared", receiver.account);
        let result = self.handoff(p, &sender, &receiver, &line, &message);
        if let Some(pins) = pins {
            tokio::runtime::Handle::current().block_on(pins.finish());
        }
        result
    }

    // Keep the list stable through the store commit. Never wait on policy
    // or file services here. Changed accounts need a fresh admission check.
    fn handoff(
        &self,
        p: &Parcel,
        sender: &Member,
        receiver: &Member,
        line: &str,
        message: &EmailImport,
    ) -> Result<Outcome> {
        let id = &p.chat.id;
        let _gate = self
            .store
            .groups
            .membership(id)
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        {
            let db = self.conn()?;
            if removed(&db, &receiver.key)? {
                return Ok(Outcome::Gone);
            }
            if removed(&db, &sender.key)? {
                return Ok(Outcome::Dropped);
            }
            let Some(list) = List::read(&db, id)? else {
                return Ok(Outcome::Later);
            };
            if let Some(outcome) = p.excluded(&list, &receiver.key) {
                return Ok(outcome);
            }
            for (m, disabled) in [
                (sender, Outcome::Dropped),
                (receiver, Outcome::ChatDisabled),
            ] {
                let current = member(&db, "chat_key", &m.key)?;
                if current
                    .as_ref()
                    .is_some_and(|m| m.access == ChatAccess::Off)
                {
                    return Ok(disabled);
                }
                if current.as_ref() != Some(m) {
                    return Ok(Outcome::Later);
                }
            }
        }
        #[cfg(test)]
        self.store.groups.checkpoint("filing", receiver.account);
        let stamp = Stamp {
            sender: &p.actor,
            sent_id: &p.sent,
            parent: p.parent.as_deref(),
            change: p.event.as_ref(),
            request: None,
            revision: Some(p.revision),
        };
        let result = self.store.file_line(
            receiver.account,
            receiver.quota,
            &p.chat,
            line,
            message,
            &p.files,
            false,
            |db, seq| stamp.write(db, id, seq, receiver.account),
        );
        match result {
            Ok(_) => Ok(Outcome::Filed),
            Err(e) if matches!(e.downcast_ref(), Some(Refusal::OverQuota)) => Ok(Outcome::Later),
            Err(e) => Err(e),
        }
    }
}
