// SPDX-License-Identifier: MIT OR Apache-2.0
//! Offline provisioning helper. It emits public HTTP requests to a private
//! file for the Mix provisioner; no secret key or passphrase is exported.
use crate::{
    requests,
    store::{self, Config},
};
use serde::Deserialize;
use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    user_id: String,
    device_id: String,
    token_file: std::path::PathBuf,
    passphrase_file: std::path::PathBuf,
}
pub async fn run(input: &Path, output: &Path) -> Result<(), &'static str> {
    let cfg: Input = config::load_conf_mix_path(input).map_err(|_| "CONFIG")?;
    let user = ruma::UserId::parse(cfg.user_id).map_err(|_| "ARGUMENT")?;
    let device: &ruma::DeviceId = cfg.device_id.as_str().into();
    let uid = unsafe { libc::geteuid() };
    let root = store::state_root()?;
    store::private_directory(&root, uid)?;
    let _lease = store::machine_lease(&root, user.as_str(), device.as_str(), uid)?;
    let config = Config {
        token_file: cfg.token_file,
        passphrase_file: cfg.passphrase_file,
        caller: "uid".into(),
        max_machines: 4,
    };
    let passphrase = store::secret(&config, &root, uid)?;
    let directory = store::machine_dir(&root, user.as_str(), device.as_str());
    store::private_directory(&directory, uid)?;
    let sql = matrix_sdk_sqlite::SqliteCryptoStore::open(&directory, Some(passphrase.as_str()))
        .await
        .map_err(|_| "STORE")?;
    let machine = matrix_sdk_crypto::OlmMachineBuilder::new(&user, device)
        .with_crypto_store(sql)
        .build()
        .await
        .map_err(|_| "STORE")?;
    let bootstrap = machine
        .bootstrap_cross_signing(false)
        .await
        .map_err(|_| "BOOTSTRAP")?;
    let mut requests = Vec::new();
    if let Some(upload) = bootstrap.upload_keys_req {
        requests.push(requests::outgoing(upload.request_id().as_str(), upload.request())?.1);
    }
    let signing: ruma::api::client::keys::upload_signing_keys::v3::Request =
        (&bootstrap.upload_signing_keys_req).into();
    requests.push(requests::wire("cross-signing", signing)?);
    requests.push(requests::wire(
        "device-signature",
        bootstrap.upload_signatures_req,
    )?);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(output)
        .map_err(|_| "OUTPUT")?;
    let public =
        serde_json::to_vec(&serde_json::json!({"requests":requests})).map_err(|_| "OUTPUT")?;
    file.write_all(&public)
        .and_then(|_| file.sync_all())
        .map_err(|_| "OUTPUT")?;
    Ok(())
}
