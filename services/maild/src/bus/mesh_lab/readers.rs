// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::mailstore::EmailImport;
use ::bus::BusMessage;
use std::sync::Mutex;

type Routes = Arc<Mutex<BTreeMap<String, String>>>;
#[derive(Default)]
pub struct Readers {
    routes: BTreeMap<i32, Routes>,
    tasks: tokio::task::JoinSet<()>,
}

impl Readers {
    pub async fn command(
        &mut self,
        connection: &Arc<VerifiedConnection>,
        store: &Arc<SqliteMailStore>,
        cmd: &IncomingCommand,
        caller: Caller<'_>,
    ) -> Result<Value> {
        let args = super::super::try_resolve_args(cmd).map_err(anyhow::Error::msg)?;
        if cmd.command == "maild.mesh.lookup" {
            let peer = super::verified_peer(caller)?;
            ensure!(peer.node != local_node(), "peer required");
            return lookup(args["address"].as_str().unwrap_or(""));
        }
        ensure!(matches!(caller, Caller::Local(_)), "local only");
        let root = std::env::var("LAB_ROOT")?;
        let acl: Value = serde_json::from_slice(&std::fs::read(format!("{root}/readers.json"))?)?;
        let account = args["account"].as_i64().unwrap_or_default().try_into()?;
        if cmd.command == "maild.lab.seed" {
            ensure!(args["key"].as_str() == acl["seed"].as_str() && acl["seed"].is_string(), "seed key");
            let box_name = args["box"].as_str().unwrap_or("Inbox").to_string();
            let count = args["count"].as_u64().unwrap_or(0).min(6000);
            let store = store.clone();
            return tokio::task::spawn_blocking(move || seed(&store, account, &box_name, count)).await?;
        }
        let service = &cmd.from;
        ensure!(!service.is_empty() && service.starts_with("reader"), "named reader required");
        if args["stop"] == true {
            for routes in self.routes.values() {
                routes.lock().unwrap().remove(service);
            }
            return Ok(json!({"stopped":true}));
        }
        ensure!(acl[service]["account"] == account && acl[service]["key"].is_string()
            && acl[service]["key"] == args["key"], "reader refused");
        if !self.routes.contains_key(&account) {
            let mut changes = store.lab_states(account).ok_or_else(|| anyhow::anyhow!("StateChange unavailable"))?;
            let routes = Routes::default();
            self.routes.insert(account, routes.clone());
            let conn = connection.clone();
            self.tasks.spawn(async move {
                let mut missed = false;
                loop {
                    let change = match changes.recv().await {
                        Ok(change) => change,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            missed = true;
                            continue;
                        }
                        Err(_) => break,
                    };
                    let Some(state) = change.changed.get("EmailDelivery") else { continue };
                    let readers = routes.lock().unwrap().clone();
                    if change.lab_added.is_empty() && !missed { continue; }
                    let payload = json!({"state":state,"account":account,"gap":missed,"ids":change.lab_added}).to_string();
                    missed = false;
                    for (reader,_) in readers {
                        let message = BusMessage::new().with_header("type","event")
                            .with_header("from","maild").with_header("to",&reader)
                            .with_header("command","maild.lab.changed");
                        let mut message = message;
                        message.body = payload.clone();
                        let bytes = message.to_wire().len();
                        if conn.client().send_raw(&message).await.is_ok() {
                            eprintln!("METRIC event account={account} state={state} reader={reader} bytes={bytes}");
                        }
                    }
                }
            });
        }
        self.routes[&account].lock().unwrap().insert(service.clone(), String::new());
        Ok(json!({"watching":account}))
    }
}

fn seed(store: &SqliteMailStore, account: i32, box_name: &str, count: u64) -> Result<Value> {
    let mailbox = store.mailbox_by_name(account, box_name)?.ok_or_else(|| anyhow::anyhow!("seed mailbox absent"))?;
    let started = Instant::now();
    for chunk in (0..count).collect::<Vec<_>>().chunks(100) {
        let mut rows = Vec::new();
        for n in chunk {
            let parent = n.saturating_sub(1);
            let refs = if box_name == "Chat" && *n != 0 {
                format!("In-Reply-To: <chat-{parent}@example.test>\r\nReferences: <chat-0@example.test>\r\n")
            } else { String::new() };
            let raw = format!("From: seed@example.test\r\nTo: seed@example.test\r\nSubject: {box_name} fixture\r\nMessage-ID: <{}-{n}@example.test>\r\n{refs}Content-Type: text/plain\r\n\r\nfixture {n}\r\n",box_name.to_ascii_lowercase());
            let message = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
            rows.push(EmailImport {
                blob: store.put_blob(raw.as_bytes())?,
                envelope: crate::jmap::email::build_envelope(&message),
                in_reply_to: crate::jmap::email::extract_in_reply_to(&message),
                flags: mds::Flags(0),
                tags: mds::Tags::new(),
                received_at: datetime::Utc::now().timestamp_millis(),
            });
        }
        store.append_emails(account, mailbox, rows)?;
    }
    Ok(json!({"seeded":count,"box":box_name,"ms":started.elapsed().as_millis()}))
}
