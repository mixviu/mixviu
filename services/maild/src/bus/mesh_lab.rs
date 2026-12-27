// SPDX-License-Identifier: MIT OR Apache-2.0
//! Disposable loopback experiment. Only enabled with a fixture address book.
use super::{Caller, IncomingCommand, VerifiedConnection};
use crate::{
    db::{self, Db},
    mailstore::{MailStore, SqliteMailStore, account_id_to_setid},
    sieve::delivery,
    smtp::queue,
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use uuid::Uuid;
mod readers;
pub use readers::Readers;

fn local_node() -> String {
    std::env::var("LAB_NODE").unwrap_or_default()
}

pub fn domain_home(address: &str) -> Option<String> {
    if address.rsplit_once('@')?.1.eq_ignore_ascii_case("example.test") {
        std::env::var("LAB_DOMAIN_HOME").ok().filter(|s| !s.is_empty())
    } else {
        None
    }
}

fn fixture_list(name: &str) -> Result<Value> {
    let path = format!("{}/{name}.json", std::env::var("LAB_ROOT")?);
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

pub fn active_here(address: &str) -> bool {
    domain_home(address).is_none()
        || fixture_list("active").ok().is_some_and(|v| v[address] == true)
}

fn lookup(address: &str) -> Result<Value> {
    ensure!(domain_home(address).as_deref() == Some(&local_node()), "home only");
    let book = fixture_list("directory")?;
    Ok(book[address].as_object().map(|v|json!(v)).unwrap_or_else(||book["*"].clone()))
}

fn verified_peer(caller: Caller<'_>) -> Result<&::bus::native_session::DeliveryIdentity> {
    let Caller::Remote(peer) = caller else { anyhow::bail!("remote only") };
    ensure!(peer.service.as_deref() == Some("maild") && peer.account.name_resolved
        && peer.account.name == std::env::var("LAB_ACCOUNT")? && peer.allow.is_some(), "maild identity required");
    Ok(peer)
}

static MAP: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    std::env::var("LAB_BOOK")
        .map(|s| serde_json::from_str(&s).unwrap())
        .unwrap_or_default()
});
static LANES: LazyLock<BTreeMap<String, Notify>> = LazyLock::new(|| {
    MAP.values().cloned().chain(domain_home("a@example.test")).map(|n| (n, Notify::new())).collect()
});
pub fn owner(addr: &str) -> Option<String> {
    MAP.get(&addr.to_ascii_lowercase()).cloned()
}
pub fn wake(node: &str) {
    LANES[node].notify_one()
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Batch {
    account: i32,
    email: Uuid,
    from: String,
    to: Vec<String>,
    data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<String>,
}
fn setup(c: &rusqlite::Connection) -> Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS peer_jobs(seq INTEGER PRIMARY KEY AUTOINCREMENT,peer TEXT,submission TEXT,payload TEXT,UNIQUE(peer,submission))")?;
    Ok(())
}
pub fn save(
    tx: &rusqlite::Transaction,
    peer: &str,
    id: Uuid,
    account: i32,
    email: Uuid,
    from: &str,
    to: Vec<String>,
    data: &[u8],
) -> Result<()> {
    setup(tx)?;
    for addr in &to {
        queue::record_local(tx, id, addr, peer, None, "queued", "451 peer pending")?;
    }
    let batch = Batch {
        account,
        email,
        from: from.into(),
        to,
        data: STANDARD.encode(data),
        original: None,
    };
    tx.execute(
        "INSERT INTO peer_jobs(peer,submission,payload) VALUES(?,?,?)",
        params![peer, id.to_string(), serde_json::to_string(&batch)?],
    )?;
    Ok(())
}

pub fn start(connection: &Arc<VerifiedConnection>, db: &Db, store: &Arc<SqliteMailStore>) -> tokio::task::JoinSet<()> {
    let mut tasks = tokio::task::JoinSet::new();
    for (node, signal) in LANES.iter() {
        let conn = connection.clone();
        let db = db.clone();
        let store = store.clone();
        tasks.spawn(async move {
            loop {
                match next(&db,&store,&conn,node).await {
                    Ok(true)=>continue,
                    Ok(false)=>signal.notified().await,
                    Err(e)=>{
                        eprintln!("LAB retry {node} {e}");
                        tokio::select!{_=signal.notified()=>{},_=tokio::time::sleep(Duration::from_millis(500))=>{}}
                    }
                }
            }
        });
    }
    tasks
}
fn stop(point: &str) {
    if let Ok(root) = std::env::var("LAB_ROOT") {
        if std::fs::remove_file(format!("{root}/{point}")).is_ok() {
            eprintln!("LAB stop {point}");
            std::fs::write(format!("{root}/paused"), point).unwrap();
            loop {
                std::thread::park();
            }
        }
    }
}
async fn next(db: &Db, store: &Arc<SqliteMailStore>, conn: &VerifiedConnection, node: &str) -> Result<bool> {
    let started=Instant::now();
    let (job, acquired) = {
        let c = db.conn.lock().unwrap();
        setup(&c)?;
        let acquired=Instant::now();
        (c.query_row(
            "SELECT seq,submission,payload FROM peer_jobs WHERE peer=? ORDER BY seq LIMIT 1",
            [node],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?, acquired)
    };
    let Some((seq, id, payload)) = job else {
        return Ok(false);
    };
    if std::env::var_os("LAB_TIMING").is_some() {
        eprintln!("METRIC lane_lock us={}",acquired.duration_since(started).as_micros());
        eprintln!("METRIC lane_read us={}",acquired.elapsed().as_micros());
    }
    let batch: Batch = serde_json::from_str(&payload)?;
    let before = Instant::now();
    let destination = format!("maild.{node}");
    if let Ok(root) = std::env::var("LAB_ROOT") {
        let path = format!("{root}/probe");
        if let Ok(mode) = std::fs::read_to_string(&path) {
            let mut arg = serde_json::to_value(&batch)?;
            let cmd = if mode == "submit" {
                "maild.submit"
            } else {
                "maild.mesh.deliver"
            };
            match mode.as_str() {
                "owner" => arg["from"] = json!("unowned@example.test"),
                "From" => {
                    arg["data"] = json!(STANDARD.encode(b"From: other@example.test\r\n\r\nhello"))
                }
                "nonlocal" => arg["to"] = json!(["absent@example.test"]),
                "size" => arg["data"] = json!(STANDARD.encode(vec![b'x'; 262145])),
                _ => {}
            }
            let answer = conn.client().call(&destination, cmd, arg.clone()).await;
            let mut trace = format!("{mode} {answer:?}");
            if mode == "retry" {
                let (one, two) = tokio::join!(
                    conn.client().call(&destination, cmd, arg.clone()),
                    conn.client().call(&destination, cmd, arg.clone())
                );
                arg["data"] = json!(
                    STANDARD.encode([STANDARD.decode(&batch.data)?, b"changed".to_vec()].concat())
                );
                let changed = conn.client().call(&destination, cmd, arg).await;
                trace.push_str(&format!(" {one:?} {two:?} {changed:?}"));
            }
            std::fs::write(format!("{root}/answer"), trace)?;
            while std::path::Path::new(&path).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    let reply = if domain_home(&batch.to[0]).is_some() {
        resolve_batch(db, store, conn, node, &batch).await?
    } else { tokio::time::timeout(
        Duration::from_secs(2),
        conn.client().call(
            &destination,
            "maild.mesh.deliver",
            serde_json::to_value(&batch)?,
        ),
    )
    .await?? };
    eprintln!(
        "LAB call {node} seq={seq} us={} bytes={} result={reply}",
        before.elapsed().as_micros(),
        payload.len()
    );
    stop("before-status");
    let lock_started=Instant::now();
    let mut c = db.conn.lock().unwrap();
    let status_started=Instant::now();
    let tx = c.transaction()?;
    for addr in batch.to {
        let result = reply[&addr]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("no receipt"))?;
        ensure!(!result.starts_with('4'), "pending {result}");
        let status = if result.starts_with('2') {
            "delivered"
        } else {
            "bounced"
        };
        tx.execute("UPDATE smtp_delivery SET status=?,last_reply=?,updated_at=datetime('now') WHERE submission_id=? AND recipient=? AND target=?",params![status,result,id,addr,node])?;
    }
    if !id.starts_with("auto/") {
        db::changelog::record_tx(
            &tx,
            batch.account,
            "EmailSubmission",
            id.parse()?,
            "updated",
        )?;
    }
    tx.execute("DELETE FROM peer_jobs WHERE seq=?", [seq])?;
    tx.commit()?;
    if std::env::var_os("LAB_TIMING").is_some() {
        eprintln!("METRIC status_lock us={}",status_started.duration_since(lock_started).as_micros());
        eprintln!("METRIC status_tx us={}",status_started.elapsed().as_micros());
    }
    Ok(true)
}

async fn resolve_batch(db: &Db, store: &Arc<SqliteMailStore>, conn: &VerifiedConnection, home: &str, batch: &Batch) -> Result<Value> {
    let mut outcomes = json!({});
    for address in &batch.to {
        if let Some(hint) = fixture_list("hints").ok().and_then(|v| v[address].as_str().map(str::to_owned)) {
            let answer = deliver_to(db, store, conn, &hint, address, address, batch).await?;
            if answer != "550 not local" {
                outcomes[address] = json!(answer);
                continue;
            }
            eprintln!("LAB stale hint {address} {hint}");
        }
        let entry = if home == local_node() {
            lookup(address)?
        } else {
            tokio::time::timeout(Duration::from_secs(2), conn.client().call(
                &format!("maild.{home}"), "maild.mesh.lookup", json!({"address":address}),
            )).await??
        };
        if entry.is_null() {
            outcomes[address] = json!("550 no such address");
            continue;
        }
        let node = entry["node"].as_str().ok_or_else(||anyhow::anyhow!("missing owner"))?;
        let target = entry["target"].as_str().unwrap_or(address);
        let answer = deliver_to(db, store, conn, node, target, address, batch).await?;
        outcomes[address] = json!(if answer == "550 not local" { "451 home record changed".into() } else { answer });
    }
    Ok(outcomes)
}

async fn deliver_to(db: &Db, store: &Arc<SqliteMailStore>, conn: &VerifiedConnection, node: &str, target: &str, original: &str, batch: &Batch) -> Result<String> {
    let mut batch = batch.clone();
    batch.original = Some(original.into());
    batch.to = vec![target.into()];
    if node == local_node() {
        return file(db, store, node, &batch, target, &STANDARD.decode(&batch.data)?).await;
    }
    let value = tokio::time::timeout(Duration::from_secs(2), conn.client().call(
        &format!("maild.{node}"), "maild.mesh.deliver", serde_json::to_value(&batch)?,
    )).await??;
    Ok(value[target].as_str().ok_or_else(||anyhow::anyhow!("missing receipt"))?.into())
}

pub(crate) struct Receipt {
    key: String,
    digest: String,
    result: String,
    auto: Option<String>,
}
fn sql(e: rusqlite::Error) -> mds::Error {
    mds::Error::Other(e.to_string())
}
impl Receipt {
    pub fn insert(&self, c: &rusqlite::Connection) -> mds::Result<()> {
        c.execute_batch("CREATE TABLE IF NOT EXISTS lab_receipts(k TEXT PRIMARY KEY,digest TEXT,result TEXT,auto TEXT)").map_err(sql)?;
        c.execute(
            "INSERT INTO lab_receipts VALUES(?,?,?,?)",
            params![self.key, self.digest, self.result, self.auto],
        )
        .map_err(sql)?;
        Ok(())
    }
    fn prior(
        &self,
        ms: &SqliteMailStore,
        account: i32,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(ms.mds().with_set_read(&account_id_to_setid(account),|c|{
            if !c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='lab_receipts')",[],|r|r.get::<_,bool>(0)).map_err(sql)? {return Ok(None)}
            c.query_row("SELECT CASE WHEN digest=?1 THEN result ELSE '550 content differs' END,CASE WHEN digest=?1 THEN auto END FROM lab_receipts WHERE k=?2",
                params![self.digest,self.key],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)
        })?)
    }
}
// The recipient commits the reply intent with the filing. Before acknowledging,
// import it once into the reverse lane. A lost acknowledgement repeats the import.
fn import_reply(db: &Db, node: &str, auto: Option<String>) -> Result<()> {
    let Some(payload) = auto else { return Ok(()) };
    let batch: Batch = serde_json::from_str(&payload)?;
    let id = format!("auto/{}", batch.email);
    let mut c = db.conn.lock().unwrap();
    let tx = c.transaction()?;
    setup(&tx)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS imported_reply(id TEXT PRIMARY KEY)")?;
    if tx.execute("INSERT OR IGNORE INTO imported_reply VALUES(?)", [&id])? == 1 {
        tx.execute(
            "INSERT INTO peer_jobs(peer,submission,payload) VALUES(?,?,?)",
            params![node, id, payload],
        )?;
    }
    tx.commit()?;
    wake(node);
    Ok(())
}

pub async fn receive(
    db: &Db,
    ms: &Arc<SqliteMailStore>,
    cmd: &IncomingCommand,
    caller: Caller<'_>,
) -> Result<Value> {
    let peer = match caller {
        Caller::Remote(peer) => peer,
        _ => anyhow::bail!("remote only"),
    };
    eprintln!(
        "LAB caller {} {} {:?} allow={}",
        peer.node,
        peer.account.name,
        peer.service,
        peer.allow.is_some()
    );
    verified_peer(caller)?;
    let b: Batch =
        serde_json::from_value(super::try_resolve_args(cmd).map_err(anyhow::Error::msg)?)?;
    let data = STANDARD.decode(&b.data)?;
    if let Ok(root) = std::env::var("LAB_ROOT")
        && let Ok(ms) = std::fs::read_to_string(format!("{root}/slow"))
        && let Ok(ms) = ms.trim().parse::<u64>()
    {
        tokio::time::sleep(Duration::from_millis(ms.min(750))).await;
    }
    let reason = if owner(&b.from).as_ref() != Some(&peer.node) {
        Some("550 owner")
    } else if data.len() > 256 * 1024 {
        Some("552 size")
    } else if !matches_from(&b.from, &data) {
        Some("550 From")
    } else {
        None
    };
    let mut result = json!({});
    for addr in &b.to {
        let start = Instant::now();
        let answer = if let Some(reason) = reason {
            reason.into()
        } else {
            file(db, ms, &peer.node, &b, addr, &data)
                .await
                .unwrap_or_else(|e| format!("451 {e}"))
        };
        eprintln!(
            "LAB receive {addr} us={} {answer}",
            start.elapsed().as_micros()
        );
        result[addr] = answer.into();
    }
    stop("after-file");
    Ok(result)
}
fn matches_from(from: &str, data: &[u8]) -> bool {
    let Some(m) = mail_parser::MessageParser::default().parse(data) else {
        return false;
    };
    m.headers()
        .iter()
        .filter(|h| h.name.as_str().eq_ignore_ascii_case("From"))
        .count()
        == 1
        && matches!(m.from(),Some(mail_parser::Address::List(a)) if a.len()==1 && a[0].address.as_deref()==Some(from))
}
async fn file(
    db: &Db,
    ms: &Arc<SqliteMailStore>,
    node: &str,
    b: &Batch,
    addr: &str,
    data: &[u8],
) -> Result<String> {
    if !active_here(addr) {
        return Ok("550 not local".into());
    }
    let Some(a) = db::account::get_by_email(&db.conn, addr).await? else {
        return Ok("550 not local".into());
    };
    let mut r = Receipt {
        key: json!([node, b.account, b.email, b.original.as_deref().unwrap_or(addr)]).to_string(),
        auto: None,
        digest: blake3::hash(&serde_json::to_vec(&(&b.from, &b.data))?)
            .to_hex()
            .to_string(),
        result: "250 filed".into(),
    };
    if let Some((previous, auto)) = r.prior(ms, a.id)? {
        import_reply(db, node, auto)?;
        return Ok(previous);
    }
    let data = delivery::stamp_spam(data, "UNKNOWN", 0.0);
    let target =
        crate::smtp::inbound::local_filter_target(db, ms, a.id, &b.from, addr, &data).await?;
    let plan = delivery::plan(
        db,
        ms,
        &delivery::Delivery {
            account: &a,
            from: &b.from,
            to: addr,
            data: &data,
            default_mailbox: target,
            default_tags: mds::Tags::new(),
            external_domains: &db.sieve_external_domains,
            sender_verified: true,
            spam: false,
            smtp_reject: false,
            routing: None,
        },
    )
    .await?;
    let mut boxes = vec![];
    if let Some(p) = plan {
        if !p.redirects.is_empty() {
            r.result = "550 redirect refused".into()
        } else if p.reject.is_some() {
            r.result = "550 filter refused".into()
        } else {
            if let Some(v) = p.vacation
                && !data
                    .windows(15)
                    .any(|s| s.eq_ignore_ascii_case(b"Auto-Submitted:"))
            {
                let email = Uuid::new_v4();
                let bytes = mail_builder::MessageBuilder::new()
                    .from(addr)
                    .to(b.from.as_str())
                    .subject("Away")
                    .header(
                        "Auto-Submitted",
                        mail_builder::headers::raw::Raw::new("auto-replied"),
                    )
                    .text_body(v.reason)
                    .write_to_vec()?;
                r.auto = Some(serde_json::to_string(&Batch {
                    account: a.id,
                    email,
                    from: addr.into(),
                    to: vec![b.from.clone()],
                    data: STANDARD.encode(bytes),
                        original: None,
                })?);
            }
            for f in p.filings {
                let dest = match f.mailbox {
                    Some(name) => ms
                        .mailbox_by_name(a.id, &name)?
                        .ok_or_else(|| anyhow::anyhow!("folder"))?,
                    None => target,
                };
                if !boxes.contains(&dest) {
                    boxes.push(dest)
                }
            }
            if boxes.is_empty() {
                r.result = "250 handled without filing".into()
            }
        }
    } else {
        boxes.push(target)
    }
    stop("before-file");
    if boxes.is_empty() {
        ms.mds()
            .with_set_tx(&account_id_to_setid(a.id), |tx| r.insert(tx.tx()))?;
    } else {
        let message = mail_parser::MessageParser::default().parse(&data).unwrap();
        ms.create_receipted(
            a.id,
            &boxes,
            ms.put_blob(&data)?,
            crate::jmap::email::build_envelope(&message),
            &crate::jmap::email::extract_in_reply_to(&message),
            mds::Flags(0),
            mds::Tags::new(),
            datetime::Utc::now().timestamp_millis(),
            false,
            a.quota.max(0) as u64,
            Some(&r),
        )?;
    }
    import_reply(db, node, r.auto)?;
    Ok(r.result)
}
