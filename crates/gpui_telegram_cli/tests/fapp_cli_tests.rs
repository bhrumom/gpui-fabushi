use std::fs;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const CLI_BIN: &str = env!("CARGO_BIN_EXE_fabushi");

fn run_cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(CLI_BIN);
    cmd.env_remove("GPUI_TELEGRAM_SERVER_URL")
        .env_remove("FABUSHI_SERVER_URL")
        .env_remove("GPUI_TELEGRAM_TOKEN")
        .env_remove("FABUSHI_TOKEN")
        .env_remove("FABUSHI_IPC_SOCKET")
        .args(args);
    cmd.output().expect("spawn fabushi cli")
}

fn parse_ok_data(out: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "CLI failed (status={}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    let env: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid JSON stdout ({e}):\n{stdout}"));
    assert_eq!(env["success"], true, "expected success envelope: {env}");
    env["data"].clone()
}

#[test]
fn cli_pack_flagship_verify_install_info_list_and_uninstall_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let fapp_path = tmp.path().join("global-dharma.fapp");
    let apps_dir = tmp.path().join("apps");

    // 1. Materialize signed flagship .fapp artifact ("全球法布施 / 禅房")
    let packed = parse_ok_data(&run_cli(&[
        "app",
        "pack-flagship",
        "--out",
        fapp_path.to_str().unwrap(),
    ]));
    assert_eq!(packed["flagship"], true);
    assert_eq!(packed["appId"], "com.fabushi.global-dharma");
    assert_eq!(packed["version"], "1.4.0");
    assert_eq!(packed["signed"], true);
    assert_eq!(packed["verified"], true);
    assert!(fapp_path.is_file());

    // 2. Verify signed flagship .fapp through fabushi_harness::apps
    let verified = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        fapp_path.to_str().unwrap(),
    ]));
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["appId"], "com.fabushi.global-dharma");
    assert_eq!(verified["securityPassed"], true);
    assert_eq!(verified["verifiedKeyId"], "fabushi-official-v1");

    // 3. Install flagship .fapp into isolated apps-dir
    let installed = parse_ok_data(&run_cli(&[
        "app",
        "install",
        fapp_path.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--pin",
    ]));
    assert_eq!(installed["record"]["appId"], "com.fabushi.global-dharma");
    assert_eq!(installed["record"]["version"], "1.4.0");
    assert_eq!(installed["record"]["activeSlot"], "slot_a");
    assert_eq!(installed["record"]["pinnedNavRail"], true);

    // 4. List & inspect installed app
    let listed = parse_ok_data(&run_cli(&[
        "app",
        "list",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["apps"][0]["appId"], "com.fabushi.global-dharma");

    let info = parse_ok_data(&run_cli(&[
        "app",
        "info",
        "com.fabushi.global-dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(info["version"], "1.4.0");
    assert_eq!(info["manifest"]["slug"], "global-dharma");

    // 5. Uninstall flagship app cleanly
    let removed = parse_ok_data(&run_cli(&[
        "app",
        "uninstall",
        "com.fabushi.global-dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--purge-data",
    ]));
    assert_eq!(removed["uninstalled"], true);
    assert_eq!(removed["purgedData"], true);

    let after = parse_ok_data(&run_cli(&[
        "app",
        "list",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(after["count"], 0);
}

#[test]
fn cli_init_pack_sign_upgrade_permission_diff_and_ab_rollback_work() {
    let tmp = TempDir::new().expect("tempdir");
    let src_dir = tmp.path().join("my-dharma-tool");
    let pkg_v1 = tmp.path().join("v1.fapp");
    let pkg_v1_signed = tmp.path().join("v1-signed.fapp");
    let pkg_v2_signed = tmp.path().join("v2-signed.fapp");
    let key_file = tmp.path().join("publisher.key");
    let apps_dir = tmp.path().join("apps");

    // 1. Init scaffold
    let init = parse_ok_data(&run_cli(&[
        "app",
        "init",
        src_dir.to_str().unwrap(),
        "--id",
        "com.example.merit-demo",
        "--slug",
        "merit-demo",
        "--name",
        "Merit Demo",
        "--version",
        "1.0.0",
        "--trust-tier",
        "verified",
    ]));
    assert_eq!(init["initialized"], true);
    assert_eq!(init["appId"], "com.example.merit-demo");

    // 2. Pack unsigned first, then sign with generated keypair saved to 0600 file
    let packed_v1 = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v1.to_str().unwrap(),
    ]));
    assert_eq!(packed_v1["packed"], true);
    assert_eq!(packed_v1["signed"], false);

    // Signing unsigned verified package fails verify until signed; set localDev for unsigned sign input or sign directly with pack --key
    // First sign via `app sign` by temporarily using localDev OR passing a generated key.
    // Let's test `app sign --generate-key --save-key` on a localDev app AND verified upgrade!
    let mut m: Value =
        serde_json::from_str(&fs::read_to_string(src_dir.join("manifest.json")).unwrap()).unwrap();
    m["trustTier"] = Value::String("localDev".to_string());
    fs::write(
        src_dir.join("manifest.json"),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v1.to_str().unwrap(),
    ]));

    let signed_v1 = parse_ok_data(&run_cli(&[
        "app",
        "sign",
        pkg_v1.to_str().unwrap(),
        "--out",
        pkg_v1_signed.to_str().unwrap(),
        "--generate-key",
        "--save-key",
        key_file.to_str().unwrap(),
        "--key-id",
        "demo-pub-v1",
    ]));
    let pub_key = signed_v1["publicKey"].as_str().unwrap().to_string();
    assert_eq!(signed_v1["signed"], true);
    assert!(key_file.is_file());

    // 3. Verify & install v1
    let v1_verify = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        pkg_v1_signed.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(v1_verify["verified"], true);

    let inst_v1 = parse_ok_data(&run_cli(&[
        "app",
        "install",
        pkg_v1_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(inst_v1["record"]["version"], "1.0.0");
    assert_eq!(inst_v1["record"]["activeSlot"], "slot_a");

    // 4. Bump to v1.1.0 with an extra required capability to trigger Permission Diff Gate!
    m["version"] = Value::String("1.1.0".to_string());
    m["capabilities"]["required"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("net.fetch".to_string()));
    fs::write(
        src_dir.join("manifest.json"),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();

    let packed_v2 = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v2_signed.to_str().unwrap(),
        "--key",
        key_file.to_str().unwrap(),
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(packed_v2["signed"], true);

    // 5. Installing v1.1.0 without --approve-diff MUST be blocked by Permission Diff Gate!
    let blocked = run_cli(&[
        "app",
        "install",
        pkg_v2_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]);
    assert!(
        !blocked.status.success(),
        "upgrade with new capability must fail without --approve-diff"
    );

    // 6. Installing v1.1.0 WITH --approve-diff succeeds into slot_b
    let inst_v2 = parse_ok_data(&run_cli(&[
        "app",
        "install",
        pkg_v2_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
        "--approve-diff",
    ]));
    assert_eq!(inst_v2["record"]["version"], "1.1.0");
    assert_eq!(inst_v2["record"]["activeSlot"], "slot_b");
    assert_eq!(inst_v2["record"]["previousVersion"], "1.0.0");

    // 7. Instant A/B rollback restores v1.0.0 in slot_a
    let rolled = parse_ok_data(&run_cli(&[
        "app",
        "rollback",
        "com.example.merit-demo",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(rolled["rolledBack"], true);
    assert_eq!(rolled["version"], "1.0.0");
    assert_eq!(rolled["activeSlot"], "slot_a");
}

#[test]
fn cli_unsigned_official_flagship_sign_pipeline_and_escaped_scaffold() {
    let tmp = TempDir::new().expect("tempdir");
    let unsigned_fapp = tmp.path().join("flagship-unsigned.fapp");
    let signed_fapp = tmp.path().join("flagship-signed.fapp");
    let key_file = tmp.path().join("official.key");

    let pack_u = parse_ok_data(&run_cli(&[
        "app",
        "pack-flagship",
        "--unsigned",
        "--out",
        unsigned_fapp.to_str().unwrap(),
    ]));
    assert_eq!(pack_u["signed"], false);

    let signed = parse_ok_data(&run_cli(&[
        "app",
        "sign",
        unsigned_fapp.to_str().unwrap(),
        "--out",
        signed_fapp.to_str().unwrap(),
        "--generate-key",
        "--save-key",
        key_file.to_str().unwrap(),
        "--key-id",
        "official-offline-v2",
    ]));
    let pub_key = signed["publicKey"].as_str().unwrap();
    assert_eq!(signed["signed"], true);
    assert_eq!(signed["appId"], "com.fabushi.global-dharma");

    let verified = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        signed_fapp.to_str().unwrap(),
        "--public-key",
        pub_key,
        "--key-id",
        "official-offline-v2",
    ]));
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["verifiedKeyId"], "official-offline-v2");

    let xss_dir = tmp.path().join("xss-test");
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        xss_dir.to_str().unwrap(),
        "--id",
        "com.example.xss-safe",
        "--slug",
        "xss-safe",
        "--name",
        "<script>alert(1)</script>",
    ]));
    let html = fs::read_to_string(xss_dir.join("ui/web/index.html")).unwrap();
    assert!(!html.contains("<script>alert(1)</script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
}
