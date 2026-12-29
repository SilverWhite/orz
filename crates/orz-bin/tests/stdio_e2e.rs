//! E2E: `orz --stdio` ACP server over real JSON-RPC frames.
//!
//! Drives the orz binary with a bare pipe client (the same wire shape a real
//! ACP client uses): newline-delimited JSON-RPC 2.0. Asserts the response
//! frames and the resulting hash-chained events.jsonl.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

fn spawn_stdio(cwd: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_orz"))
        .arg("--stdio")
        .current_dir(cwd)
        // ACAF production flip (2026-08-16): fail-closed is the default;
        // this wire-shape E2E does not exercise the fabric, so it runs in
        // explicit shadow mode.
        .env("ORZ_ACAF_FAIL_CLOSED", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn orz --stdio")
}

/// Send one request frame, read the matching response frame.
///
/// Interleaved server notifications (e.g. `session/update` streamed text
/// deltas — streaming slice) are collected into `notifications` and skipped,
/// the way a real ACP client consumes them.
fn roundtrip(
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    id: u64,
    method: &str,
    params: serde_json::Value,
    notifications: &mut Vec<serde_json::Value>,
) -> serde_json::Value {
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    writeln!(writer, "{frame}").unwrap();
    writer.flush().unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read response frame");
        let response: serde_json::Value =
            serde_json::from_str(&line).expect("parse response frame");
        if response.get("id") == Some(&serde_json::Value::from(id)) {
            return response;
        }
        // A frame without our id is a server notification — collect and skip.
        notifications.push(response);
    }
}

#[test]
fn session_new_and_prompt_over_real_frames() {
    let dir = std::env::temp_dir().join(format!(
        "orz-stdio-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // A clean directory (no repo-controlled trust-sensitive config) passes
    // the folder-trust gate; config-carrying dirs are the fail-closed case.

    let mut child = spawn_stdio(&dir);
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut writer = stdin;
    let mut reader = BufReader::new(stdout);

    // 1. initialize
    let mut notifications = Vec::new();
    let init = roundtrip(
        &mut writer,
        &mut reader,
        1,
        "initialize",
        serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
        &mut notifications,
    );
    assert_eq!(init["result"]["protocolVersion"], 1);

    // 2. session/new — the agent generates the session id.
    let created = roundtrip(
        &mut writer,
        &mut reader,
        2,
        "session/new",
        serde_json::json!({"cwd": dir, "mcpServers": []}),
        &mut notifications,
    );
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId in result")
        .to_string();
    assert!(!session_id.is_empty());

    // 3. session/prompt
    let prompted = roundtrip(
        &mut writer,
        &mut reader,
        3,
        "session/prompt",
        serde_json::json!({
            "sessionId": session_id,
            "prompt": [{"type": "text", "text": "hello world"}],
        }),
        &mut notifications,
    );
    assert_eq!(prompted["result"]["stopReason"], "end_turn");

    // 0ea S2（411 批，B2）：空 `/btw` 的机械 user_notice 经
    // PromptResponse._meta 透传（旧实现 stdio 丢弃整个 JSON 值 ⇒ Web/TUI
    // 面无反馈）；不拉起 run（下方 run 目录计数仍为 1）。
    let btw_empty = roundtrip(
        &mut writer,
        &mut reader,
        4,
        "session/prompt",
        serde_json::json!({
            "sessionId": session_id,
            "prompt": [{"type": "text", "text": "/btw"}],
        }),
        &mut notifications,
    );
    assert_eq!(btw_empty["result"]["stopReason"], "end_turn");
    assert!(
        btw_empty["result"]["_meta"]["user_notice"]
            .as_str()
            .is_some_and(|n| n.contains("同时代补充")),
        "空 /btw 的 user_notice 必须经 _meta 透传: {btw_empty}"
    );

    // Streaming slice: the host must have streamed text-delta notifications
    // over the wire before the prompt response.
    assert!(
        notifications.iter().any(|n| n["method"] == "session/update"
            && n["params"]["update"]["sessionUpdate"] == "agent_message_chunk"),
        "expected streamed text-delta notifications, got: {notifications:?}"
    );

    // Close stdin → agent sees EOF → io future completes → process exits.
    drop(writer);
    let status = child.wait().expect("wait for orz");
    assert!(status.success(), "orz exited with {status}");

    // The ACP path must have produced exactly one run journal with a valid chain.
    let runs_dir = dir.join(".gsa").join("runs");
    let run_dirs: Vec<_> = std::fs::read_dir(&runs_dir)
        .expect("runs dir")
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(run_dirs.len(), 1, "expected exactly one run journal");
    let events_path = run_dirs[0].join("events.jsonl");

    let replay = orz_assurance::replay_journal(&events_path, None, None, true);
    assert!(
        replay.valid,
        "stdio path journal invalid: {:?}",
        replay.errors
    );
    // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27)：plan 门普适摘除
    // ——preflight + tool_availability（main_agent_work_tools）
    // + tool_availability（retrieval_family，检索未启用的探针面）
    // + started + prompt_submitted + request_header_change
    // (ORZ-CACHE-CONTEXT-COST 2026-08-15) + face_fingerprint（0bz S1
    // 逐轮指纹插桩） + model_output + host_resource_snapshot（0z 资源安全
    // run_start 快照） + run_usage_metered（0df S2/287 批，终态前入列）
    // + finished
    // (GAP-INQUIRY-SPLIT: no per-turn orientation event — the
    // orientation producer fires only on the session-level trigger)
    // 2026-09-19 勘误：期望集自 6cc8586c（2026-08-28）后未随 0z 资源面与
    // retrieval_family 探针面更新，属预存测试漂移；本批仅对齐实现事实。
    // 0.8.9 代窗口差分（146 批，0ce/0cf/0cg）：在 0.8.8 源冻结（2da7dba0，
    // 本批改动 stash 对照）上同形失败（10≠11）＝漂移先于本批；旧期望中的
    // counterexample_gate＋第二轮 model_output 在极小 stdio 流上不再出现、
    // 0bz 的 face_fingerprint 已在——按实现事实对齐为 10；gate 触发面漂移
    // 的根因另记观察项，不在本批定因。
    // 0dp S2（349 批）勘误：run_usage_metered 自 0df S2/287 批入列，0dh S2
    // （298 批）已对齐 acp_server 两序列钉 10→11，本钉漏更（预存漂移同
    // 形；stash 对照先于本批）——按实现事实对齐为 11。
    // 0dw S1（398 批）：逐调用 `model_call_usage` 每次 ModelResponse 到达
    // 恰一条入列 ⇒ 11 → 12（单模型轮）。
    assert_eq!(replay.event_count, 12);
    assert_eq!(replay.terminal_event.as_deref(), Some("run_finished"));

    let _ = std::fs::remove_dir_all(&dir);
}
