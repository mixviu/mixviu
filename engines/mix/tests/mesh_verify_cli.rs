// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer as _, SigningKey};
use mesh_trust::inventory::{
    ALG_ED25519, CANONICAL_ENCODING_V1, InvSignature, InventoryPayload, KeyStatus, SignedInventory,
    VerifyKey,
};
use serde_json::{Value, json};

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mesh-sign-{tag}-{}-{sequence}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _dir: TempDir,
    signed: PathBuf,
    genesis_pub: PathBuf,
    wrong_pub: PathBuf,
    authored: PathBuf,
    changed_authored: PathBuf,
    pubkey_b64: String,
}

impl Fixture {
    fn set_members(&self, members: Value) {
        let mut envelope = SignedInventory::parse(&std::fs::read(&self.signed).unwrap()).unwrap();
        envelope.payload.members = members;
        envelope.signatures[0].sig = B64.encode(
            SigningKey::from_bytes(&[7; 32])
                .sign(&envelope.payload.canonical_bytes())
                .to_bytes(),
        );
        std::fs::write(&self.signed, serde_json::to_vec(&envelope).unwrap()).unwrap();
    }

    fn verify_json(&self) -> Output {
        run(&strings(&[
            "verify",
            self.signed.to_str().unwrap(),
            "--genesis-pub",
            self.genesis_pub.to_str().unwrap(),
            "--json",
        ]))
    }

    fn new() -> Self {
        Self::with_recovery_generation(None)
    }

    fn with_recovery_generation(recovery_generation: Option<u64>) -> Self {
        let dir = TempDir::new("verify");
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let pubkey_b64 = B64.encode(signing_key.verifying_key().to_bytes());
        let payload = InventoryPayload {
            schema_version: 1,
            canonical_encoding: CANONICAL_ENCODING_V1.into(),
            mesh: "example.internal".into(),
            subnet: "192.0.2.0/24".into(),
            epoch: 7,
            signed_at: "2026-06-03T00:00:00Z".into(),
            valid_until: "2026-09-01T00:00:00Z".into(),
            hub: vec!["beta".into()],
            verify_keys: vec![VerifyKey {
                key_id: "genesis".into(),
                pubkey: pubkey_b64.clone(),
                key_type: ALG_ED25519.into(),
                status: KeyStatus::Active,
            }],
            members: json!([{
                "name": "alpha",
                "mesh_ip": "192.0.2.5",
                "bus": true,
                "noded_port": 4300,
                "status": "active",
                "credentials": [],
                "last_touched_epoch": 7,
            }]),
            recovery: None,
            recovery_generation,
        };
        let signature = signing_key.sign(&payload.canonical_bytes());
        let envelope = SignedInventory {
            signatures: vec![InvSignature {
                key_id: "genesis".into(),
                alg: ALG_ED25519.into(),
                sig: B64.encode(signature.to_bytes()),
            }],
            payload,
        };

        let signed = dir.path().join("inventory.signed");
        let genesis_pub = dir.path().join("genesis.pub");
        let wrong_pub = dir.path().join("wrong.pub");
        let authored = dir.path().join("inventory.mix");
        let changed_authored = dir.path().join("changed.mix");
        std::fs::write(&signed, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();
        std::fs::write(&genesis_pub, format!("{pubkey_b64}\n")).unwrap();
        std::fs::write(&wrong_pub, format!("{}\n", B64.encode([8u8; 32]))).unwrap();
        std::fs::write(&authored, authored_text("192.0.2.5")).unwrap();
        std::fs::write(&changed_authored, authored_text("192.0.2.6")).unwrap();

        Self {
            _dir: dir,
            signed,
            genesis_pub,
            wrong_pub,
            authored,
            changed_authored,
            pubkey_b64,
        }
    }
}

fn authored_text(mesh_ip: &str) -> String {
    format!(
        concat!(
            "inventory: {{\n",
            "  schema_version: 1,\n",
            "  mesh: \"example.internal\",\n",
            "  subnet: \"192.0.2.0/24\",\n",
            "  epoch: 7,\n",
            "  hub: [\"beta\"],\n",
            "  members: [{{\n",
            "    name: \"alpha\", mesh_ip: \"{}\", bus: true, noded_port: 4300, status: \"active\",\n",
            "    credentials: [], last_touched_epoch: 7\n",
            "  }}],\n",
            "  unsigned: true\n",
            "}}\n"
        ),
        mesh_ip
    )
}

fn run(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("mesh")
        .args(args)
        .output()
        .unwrap()
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn json_stdout(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout was not exactly one JSON value ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

#[test]
fn mesh_version_flags_exit_before_opening_a_database() {
    for flag in ["--version", "-V"] {
        let output = run(&strings(&[
            "--secrets-db",
            "/nonexistent/never-open.db",
            flag,
            "--json",
        ]));
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let report = json_stdout(&output);
        assert_eq!(report["component"], "mix");
    }
}

#[test]
fn mesh_help_and_usage_name_the_subcommand() {
    let help = run(&strings(&["--help"]));
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("Usage: mix mesh"), "{text}");
    assert!(!text.contains("Usage: mesh-sign"), "{text}");

    let invalid = run(&strings(&["--invalid-mesh-argument"]));
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    let error = String::from_utf8(invalid.stderr).unwrap();
    assert!(error.contains("Usage: mix mesh"), "{error}");
    assert!(error.contains("--invalid-mesh-argument"), "{error}");
    assert!(!error.contains("mesh-sign"), "{error}");
}

#[test]
fn mesh_is_reserved_at_the_prompt_with_an_explicit_script_escape() {
    use std::io::Write as _;
    use std::process::Stdio;

    let dir = TempDir::new("repl-dispatch");
    std::fs::write(dir.path().join("mesh"), "print(\"explicit mesh script\")\n").unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-i")
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("MIX_STATS", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(
        b"mix mesh --help\nprint(\"help status=\" .. $status)\nmix mesh --invalid-mesh-argument\nprint(\"error status=\" .. $status)\nmix ./mesh\n",
    ).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("Usage: mix mesh"), "{stdout}");
    assert!(stdout.contains("help status=0"), "{stdout}");
    assert!(stdout.contains("error status=2"), "{stdout}");
    assert!(stdout.contains("explicit mesh script"), "{stdout}");
    assert!(stderr.contains("Usage: mix mesh"), "{stderr}");
    assert!(!stdout.contains("Bus mesh active"), "{stdout}");
}

#[test]
fn verify_accepts_either_public_key_input_without_secrets_db() {
    let fixture = Fixture::new();
    for (flag, key) in [
        ("--genesis-pub", fixture.genesis_pub.to_str().unwrap()),
        ("--genesis-pub-base64", fixture.pubkey_b64.as_str()),
    ] {
        let output = run(&strings(&[
            "verify",
            fixture.signed.to_str().unwrap(),
            flag,
            key,
            "--json",
        ]));
        assert!(output.status.success(), "{flag}: {output:?}");
        let report = json_stdout(&output);
        assert_eq!(report["ok"], true, "{flag}");
        assert_eq!(report["epoch"], 7, "{flag}");
    }
}

#[test]
fn verify_without_a_key_source_reports_missing_secrets_db_as_json() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "verify",
        fixture.signed.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        json_stdout(&output),
        json!({
            "ok": false,
            "format": "cosmix-mesh-sign.verify.v1",
            "error": {
                "code": "missing_secrets_db",
                "message": "--secrets-db PATH is required for verify"
            }
        })
    );
}

#[test]
fn genesis_pub_wrong_key_fails_without_opening_secrets_db() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "--secrets-db",
        "/definitely/not/a/secrets.db",
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub",
        fixture.wrong_pub.to_str().unwrap(),
        "--json",
    ]));
    assert!(!output.status.success());
    let report = json_stdout(&output);
    assert_eq!(report["ok"], false);
    assert_eq!(report["format"], "cosmix-mesh-sign.verify.v1");
    assert_eq!(report["error"]["code"], "verification_failed");
}

#[test]
fn expected_mesh_mismatch_fails_after_authentication() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "--secrets-db",
        "/definitely/not/a/secrets.db",
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub-base64",
        &fixture.pubkey_b64,
        "--expected-mesh",
        "example.invalid",
        "--json",
    ]));
    assert!(!output.status.success());
    let report = json_stdout(&output);
    assert_eq!(report["error"]["code"], "mesh_mismatch");
    assert_eq!(report["details"]["actual_mesh"], "example.internal");
    assert_eq!(report["details"]["expected_mesh"], "example.invalid");
}

#[test]
fn against_authored_matches_and_include_payload_is_authenticated_output() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "--secrets-db",
        "/definitely/not/a/secrets.db",
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub",
        fixture.genesis_pub.to_str().unwrap(),
        "--expected-mesh",
        "example.internal",
        "--against-authored",
        fixture.authored.to_str().unwrap(),
        "--json",
        "--include-payload",
    ]));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let report = json_stdout(&output);
    assert_eq!(report["ok"], true);
    assert_eq!(report["member_count"], 1);
    assert_eq!(report["mesh"], "example.internal");
    assert_eq!(report["routing_view"]["valid"], true);
    assert_eq!(report["routing_view"]["members"][0]["class"], "active-bus");
    assert_eq!(report["routing_view"]["members"][0]["mesh_ip"], "192.0.2.5");
    assert_eq!(report["routing_view"]["members"][0]["noded_port"], 4300);
    assert_eq!(report["against_authored"]["matches"], true);
    assert_eq!(
        report["against_authored"]["signed_authoring_blake3"],
        report["against_authored"]["authored_authoring_blake3"]
    );
    assert_eq!(
        report["authoring_blake3"],
        report["against_authored"]["signed_authoring_blake3"]
    );
    assert_eq!(report["payload"]["members"][0]["mesh_ip"], "192.0.2.5");
    assert_eq!(report["recovery_generation"], 0);
    assert_eq!(report["payload_recovery_generation"], Value::Null);
}

#[test]
fn verify_reports_payload_recovery_generation_when_present() {
    let fixture = Fixture::with_recovery_generation(Some(0));
    let output = run(&strings(&[
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub",
        fixture.genesis_pub.to_str().unwrap(),
        "--json",
    ]));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(report["recovery_generation"], 0);
    assert_eq!(report["payload_recovery_generation"], 0);
}

#[test]
fn default_verify_prints_authenticated_payload_json() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub",
        fixture.genesis_pub.to_str().unwrap(),
    ]));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload = json_stdout(&output);
    assert_eq!(payload["epoch"], 7);
    assert_eq!(payload["members"][0]["mesh_ip"], "192.0.2.5");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("legacy generation-silent payload"),
        "{stderr}"
    );
    assert!(
        stderr.contains("synthetic recovery-generation floor of 0"),
        "{stderr}"
    );
    assert!(stderr.contains("cached generation exceeds 0"), "{stderr}");
}

#[test]
fn signed_endpoints_survive_verify_and_hostname_refuses() {
    let fixture = Fixture::new();
    let signer = SigningKey::from_bytes(&[7; 32]);
    let mut envelope = SignedInventory::parse(&std::fs::read(&fixture.signed).unwrap()).unwrap();
    for (addr, ok) in [
        ("198.51.100.5:4200", true),
        ("node.example.org:4200", false),
    ] {
        let endpoints = json!([{"addr":addr,"transport":"tls"}]);
        envelope.payload.members[0]["endpoints"] = endpoints.clone();
        envelope.signatures[0].sig =
            B64.encode(signer.sign(&envelope.payload.canonical_bytes()).to_bytes());
        std::fs::write(&fixture.signed, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let output = run(&strings(&[
            "verify",
            fixture.signed.to_str().unwrap(),
            "--genesis-pub",
            fixture.genesis_pub.to_str().unwrap(),
        ]));
        assert_eq!(output.status.success(), ok);
        if ok {
            assert_eq!(json_stdout(&output)["members"][0]["endpoints"], endpoints);
        }
    }
}

#[test]
fn discovery_selects_keys_and_preserves_member_and_endpoint_order() {
    let fixture = Fixture::new();
    let d2 = B64.encode([10; 32]);
    let first = B64.encode([12; 32]);
    let second = B64.encode([11; 32]);
    let retired_d2 = B64.encode([16; 32]);
    let retired_tls = B64.encode([17; 32]);
    let endpoints = json!([
        {"addr":"198.51.100.5:4400","transport":"tls"},
        {"addr":"192.0.2.5:4500","transport":"ws-wg"}
    ]);
    let mut members = json!([
        {"name":"alpha","mesh_ip":"192.0.2.5","bus":true,"status":"active",
         "credentials":[{"kind":"d2","pubkey":d2,"from_epoch":7}]},
        {"name":"beta","mesh_ip":"192.0.2.6","bus":false,"status":"active",
         "endpoints":[],"credentials":[
            {"kind":"bus-tls","pubkey":first,"from_epoch":1,"until_epoch":8},
            {"kind":"bus-tls","pubkey":B64.encode([13;32]),"from_epoch":1,"until_epoch":7},
            {"kind":"bus-tls","pubkey":second,"from_epoch":7,"until_epoch":null},
            {"kind":"bus-tls","pubkey":B64.encode([14;32]),"from_epoch":8},
            {"kind":"bus-tls","pubkey":B64.encode([15;32]),"from_epoch":1,"until_epoch":6}
         ]},
        {"name":"retired","status":"tombstoned","endpoints":[],
         "credentials":[{"kind":"d2","pubkey":retired_d2,"from_epoch":1},
                        {"kind":"bus-tls","pubkey":retired_tls,"from_epoch":1}]}
    ]);
    fixture.set_members(members.clone());
    let output = fixture.verify_json();
    assert!(
        output.status.success(),
        "stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_stdout(&output);
    assert_eq!(
        report["discovery"],
        json!([
            {"name":"alpha","bus":true,"status":"active","d2_keys":[d2],"bus_tls_keys":[],"endpoints":null},
            {"name":"beta","bus":false,"status":"active","d2_keys":[],"bus_tls_keys":[first,second],"endpoints":[]},
            {"name":"retired","bus":null,"status":"tombstoned","d2_keys":[retired_d2],"bus_tls_keys":[retired_tls],"endpoints":[]}
        ])
    );
    members[0]["endpoints"] = endpoints.clone();
    fixture.set_members(members.clone());
    let output = fixture.verify_json();
    assert!(output.status.success());
    assert_eq!(json_stdout(&output)["discovery"][0]["endpoints"], endpoints);
    members[0]["endpoints"] = json!([{"addr":"node.example.org:4400","transport":"tls"}]);
    fixture.set_members(members);
    let output = fixture.verify_json();
    assert!(!output.status.success());
    let report = json_stdout(&output);
    assert_eq!(report["error"]["code"], "endpoints_invalid");
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("alpha")
    );
}

#[test]
fn discovery_is_additive_to_the_v1_report() {
    let fixture = Fixture::new();
    let envelope = SignedInventory::parse(&std::fs::read(&fixture.signed).unwrap()).unwrap();
    let output = fixture.verify_json();
    assert!(output.status.success());
    let mut report = json_stdout(&output);
    assert!(
        report
            .as_object_mut()
            .unwrap()
            .remove("discovery")
            .is_some()
    );
    // Every original report field, including the complete routing view, stays
    // byte-for-byte identical when serialised with the same JSON encoder.
    let original = json!({
        "ok":true,"format":"cosmix-mesh-sign.verify.v1","epoch":7,
        "mesh":"example.internal","schema_version":1,
        "recovery_generation":0,"payload_recovery_generation":null,
        "via_recovery":false,"verified_by":["genesis"],
        "canonical_blake3":envelope.payload.canonical_blake3(),
        "authoring_blake3":envelope.payload.authoring_blake3(),"member_count":1,
        "routing_view":{"valid":true,"members":[{
            "class":"active-bus","name":"alpha","mesh_ip":"192.0.2.5","noded_port":4300
        }]}
    });
    assert_eq!(
        serde_json::to_vec(&report).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
}

#[test]
fn against_authored_fails_when_a_member_field_changes() {
    let fixture = Fixture::new();
    let output = run(&strings(&[
        "verify",
        fixture.signed.to_str().unwrap(),
        "--genesis-pub",
        fixture.genesis_pub.to_str().unwrap(),
        "--against-authored",
        fixture.changed_authored.to_str().unwrap(),
        "--json",
    ]));
    assert!(!output.status.success());
    let report = json_stdout(&output);
    assert_eq!(report["error"]["code"], "authoring_mismatch");
    assert_eq!(report["details"]["against_authored"]["matches"], false);
    assert_ne!(
        report["details"]["against_authored"]["signed_authoring_blake3"],
        report["details"]["against_authored"]["authored_authoring_blake3"]
    );
}

#[test]
fn throwaway_genesis_sign_verify_tamper_and_epoch_floor() {
    use mesh_trust::inventory::{NodeTrustState, TrustedKey};

    let dir = TempDir::new("end-to-end");
    let db = dir.path().join("secrets.db");
    let inventory = dir.path().join("inventory.mix");
    let signed_path = dir.path().join("inventory.signed");
    let invoke = |command: &[String]| {
        let mut args = strings(&[
            "--secrets-db",
            db.to_str().unwrap(),
            "--mesh",
            "example.internal",
        ]);
        args.extend_from_slice(command);
        run(&args)
    };
    let created = invoke(&strings(&["genesis"]));
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let public = invoke(&strings(&["pubkey"]));
    assert!(public.status.success());
    let public = String::from_utf8(public.stdout).unwrap();
    std::fs::write(&inventory, authored_text("192.0.2.5")).unwrap();
    let sign = || {
        invoke(&strings(&[
            "sign",
            inventory.to_str().unwrap(),
            "--out",
            signed_path.to_str().unwrap(),
            "--recovery-generation",
            "0",
        ]))
    };
    let result = sign();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let verify = || {
        run(&strings(&[
            "--secrets-db",
            "/nonexistent/never-read-real-secrets.db",
            "verify",
            signed_path.to_str().unwrap(),
            "--genesis-pub-base64",
            public.trim(),
            "--json",
        ]))
    };
    assert!(verify().status.success());
    let original = std::fs::read(&signed_path).unwrap();
    let first = SignedInventory::parse(&original).unwrap();
    let mut state = NodeTrustState {
        genesis_key_id: "genesis".into(),
        trusted_keys: vec![TrustedKey {
            key_id: "genesis".into(),
            pubkey: B64.decode(public.trim()).unwrap(),
            status: KeyStatus::Active,
        }],
        last_epoch: 7,
        last_recovery_generation: 0,
        last_canonical_hash: Some(first.payload.canonical_blake3()),
    };
    assert!(
        first.verify(&state).is_ok(),
        "identical replay is idempotent"
    );

    // One byte in the authenticated member address changes, leaving valid JSON.
    let tampered = String::from_utf8(original)
        .unwrap()
        .replace("192.0.2.5", "192.0.2.6");
    std::fs::write(&signed_path, tampered).unwrap();
    assert!(!verify().status.success());

    // A validly re-signed change at the floor conflicts; only a higher epoch accepts it.
    std::fs::write(&inventory, authored_text("192.0.2.6")).unwrap();
    assert!(sign().status.success());
    let same_epoch = SignedInventory::parse(&std::fs::read(&signed_path).unwrap()).unwrap();
    assert!(same_epoch.verify(&state).is_err());
    std::fs::write(
        &inventory,
        authored_text("192.0.2.6").replace("epoch: 7", "epoch: 8"),
    )
    .unwrap();
    assert!(sign().status.success());
    let higher = SignedInventory::parse(&std::fs::read(&signed_path).unwrap()).unwrap();
    assert!(higher.verify(&state).is_ok());
    state.last_epoch = 8;
    state.last_canonical_hash = Some(higher.payload.canonical_blake3());
    assert!(
        first.verify(&state).is_err(),
        "old signed artifact is now below the floor"
    );
}
