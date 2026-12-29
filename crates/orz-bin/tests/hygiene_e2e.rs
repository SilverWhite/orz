//! E2E: 0ea S3（B1）——headless `orz -p` 启动不得平白归档既有会话。
//!
//! 默认 `ORZ_GSA_HYGIENE` 关闭；种子会话侧车必须原样保留，`.gsa/archives/`
//! 不得出现该会话的归档包。旧实现（默认开启全量 0cy sweep）会在此失败。

use std::process::Command;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "orz-hygiene-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn headless_run_does_not_sweep_existing_sessions_by_default() {
    let dir = temp_dir("default");
    let gsa = dir.join(".gsa");
    std::fs::create_dir_all(gsa.join("conversations")).unwrap();
    let sidecar = gsa.join("conversations").join("abcd1234.json");
    let original = serde_json::json!({
        "schema_version": "0.2.0-draft",
        "session_id": "abcd1234",
        "messages": []
    });
    std::fs::write(&sidecar, serde_json::to_vec(&original).unwrap()).unwrap();
    let scenario = dir.join("scenario.json");
    std::fs::write(&scenario, r#"[{"text":"ok"}]"#).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_orz"))
        .args(["-p", "hi"])
        .current_dir(&dir)
        .env("ORZ_FAKE_SCENARIO", &scenario)
        .env("ORZ_ACAF_FAIL_CLOSED", "0")
        .env_remove("ORZ_GSA_HYGIENE")
        .env_remove("ORZ_GSA_ARCHIVE_ROOT")
        .output()
        .expect("spawn orz -p");
    assert!(
        out.status.success(),
        "headless run must succeed\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        sidecar.is_file(),
        "headless start must not sweep existing session sidecar"
    );
    assert!(
        !gsa.join("archives").join("abcd1234.json.gz").exists(),
        "headless start must not archive existing session"
    );
    let runs = gsa.join("runs");
    let headless_runs = std::fs::read_dir(&runs)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("RUN-CLI-"))
                .count()
        })
        .unwrap_or(0);
    assert!(
        headless_runs >= 1,
        "the headless run itself should have run"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
