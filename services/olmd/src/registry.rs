// SPDX-License-Identifier: MIT OR Apache-2.0
//! The latest successful open selects a machine for that native connection.
//! Open never resets a machine; ownership is independent for each pair.
use crate::{boundary::Boundary, citizen::Citizen, store::Config};
use bus::native_session::{BrokerPrincipal, HexBytes};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};
type Key = (String, String);
pub struct Registry {
    pub boundary: Boundary,
    machines: BTreeMap<Key, Citizen>,
    selected: HashMap<HexBytes<16>, Key>,
    config: Config,
    root: PathBuf,
    uid: u32,
    node: String,
    epoch: HexBytes<16>,
}
impl Registry {
    pub fn new(
        config: Config,
        root: PathBuf,
        uid: u32,
        node: String,
        epoch: HexBytes<16>,
    ) -> Result<Self, &'static str> {
        if !(1..=4).contains(&config.max_machines) {
            return Err("MACHINE_LIMIT");
        }
        let boundary = Boundary::new(uid, node.clone(), epoch, &config.caller)?;
        Ok(Self {
            boundary,
            machines: BTreeMap::new(),
            selected: HashMap::new(),
            config,
            root,
            uid,
            node,
            epoch,
        })
    }
    pub fn set_epoch(&mut self, epoch: HexBytes<16>) {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.selected.clear();
            self.boundary.set_epoch(epoch);
            for machine in self.machines.values_mut() {
                machine.boundary.set_epoch(epoch);
            }
        }
    }
    pub async fn handle(
        &mut self,
        verb: &str,
        value: Value,
        principal: Option<&BrokerPrincipal>,
    ) -> (u8, Value) {
        if let Err(code) = self.boundary.authenticate(verb, principal) {
            return (10, json!({"error_code":code}));
        }
        let p = principal.expect("authenticated principal");
        let result = self.execute(verb, value, p).await;
        match result {
            Ok(value) => (0, value),
            Err(code) => {
                self.boundary.refusal(verb, Some(p), code);
                (10, json!({"error_code":code}))
            }
        }
    }
    async fn execute(
        &mut self,
        verb: &str,
        value: Value,
        p: &BrokerPrincipal,
    ) -> Result<Value, &'static str> {
        match verb {
            "olm.status" => {
                return Ok(
                    json!({"machines":self.machines.len(),"max_machines":self.config.max_machines,"caller":"uid","open":!self.machines.is_empty()}),
                );
            }
            "olm.history" => return Ok(self.boundary.history()),
            "olm.actions" => {
                return Ok(
                    json!({"actions":crate::boundary::VERBS.iter().map(|v|json!({"id":v})).collect::<Vec<_>>(),"execute":false,"execute_exception":"until-phase-2c"}),
                );
            }
            _ => {}
        }
        let key = if verb == "olm.open" {
            let user = value["user_id"].as_str().ok_or("ARGUMENT")?;
            ruma::UserId::parse(user).map_err(|_| "ARGUMENT")?;
            let device = value["device_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 255)
                .ok_or("ARGUMENT")?;
            (user.to_owned(), device.to_owned())
        } else {
            self.selected
                .get(&p.connection_id)
                .cloned()
                .ok_or("NOT_OWNER")?
        };
        let created = !self.machines.contains_key(&key);
        if created {
            // Check before touching the state directory or reading a secret.
            if self.machines.len() >= self.config.max_machines {
                return Err("TOO_MANY_MACHINES");
            }
            let config = Config {
                token_file: self.config.token_file.clone(),
                passphrase_file: self.config.passphrase_file.clone(),
                caller: self.config.caller.clone(),
                max_machines: self.config.max_machines,
            };
            self.machines.insert(
                key.clone(),
                Citizen::new(
                    Boundary::new(self.uid, self.node.clone(), self.epoch, &self.config.caller)?,
                    config,
                    self.root.clone(),
                    self.uid,
                ),
            );
        }
        let machine = self.machines.get_mut(&key).expect("selected machine");
        let result = machine.execute(verb, value.clone(), Some(p)).await;
        for row in machine.boundary.take_records() {
            let mut metadata = row["data"].clone();
            metadata["account"] = json!(blake3::hash(key.0.as_bytes()).to_hex().to_string());
            if metadata["device_id"].is_null() {
                metadata["device_id"] = json!(key.1);
            }
            self.boundary
                .record(row["kind"].as_str().unwrap_or("machine"), metadata);
        }
        if let Err(code) = result {
            // Failed opens never occupy a capacity slot.
            if created {
                self.machines.remove(&key);
            }
            return Err(code);
        }
        let out = result?;
        if verb == "olm.open" {
            self.selected
                .retain(|id, selected| *selected != key || *id == p.connection_id);
            self.selected.insert(p.connection_id, key);
        } else if verb == "olm.reset" {
            let next = (
                value["user_id"].as_str().ok_or("ARGUMENT")?.to_owned(),
                value["device_id"].as_str().ok_or("ARGUMENT")?.to_owned(),
            );
            let machine = self.machines.remove(&key).expect("reset machine");
            self.machines.insert(next.clone(), machine);
            for selected in self.selected.values_mut() {
                if *selected == key {
                    *selected = next.clone();
                }
            }
        }
        Ok(out)
    }
}
