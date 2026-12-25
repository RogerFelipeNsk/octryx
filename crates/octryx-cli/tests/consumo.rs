use std::process::Command;

#[test]
fn embedded_monitor_works_outside_checkout_without_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let cli = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_octryx"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("OCTRYX_DATA_DIR", dir.path().join("daemon"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let help = cli(&["consumo", "onda", "--help"]);
    assert!(help.contains("--continuo") && help.contains("10%"));
    std::fs::write(dir.path().join("lead.jsonl"), r#"{"type":"session_meta","payload":{"id":"lead","source":"cli"}}
{"type":"event_msg","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":90,"window_minutes":300}},"info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":5,"output_tokens":10}}}}
"#).unwrap();
    let output = cli(&["consumo", "onda", "--sessao", "lead.jsonl"]);
    let report: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["modo"], "alerta");
    assert!(report["volume_por_papel"]["lead"].is_number());
    assert!(!dir.path().join("daemon").exists());
}
