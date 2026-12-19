use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use pty_lab::{parse_script, run_probe, ProbeConfig};

fn temp_out_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("pty-lab-{label}-{}-{nanos}", std::process::id()))
}

#[test]
fn interactive_sh_prompt_and_outputs() {
    let out_dir = temp_out_dir("sh-prompt");
    let script_src = r#"
        wait_text "nome\?" 5000
        send "roger"
        key Enter
        wait_text "ola roger" 5000
        snapshot final
        expect_exit 5000
    "#;
    let steps = parse_script(script_src).expect("roteiro válido");

    let summary = run_probe(ProbeConfig {
        cols: 80,
        rows: 24,
        out_dir: out_dir.clone(),
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            r#"printf "nome? "; read n; echo "ola $n""#.to_string(),
        ],
        steps,
        cwd: None,
    })
    .expect("probe deve concluir sem erros");

    assert_eq!(summary.steps_executed, 6);
    assert_eq!(summary.exit_code, Some(0));

    let snapshot = fs::read_to_string(out_dir.join("final.txt")).expect("snapshot final.txt");
    assert!(snapshot.contains("ola roger"), "snapshot:\n{snapshot}");

    let raw_log = fs::read_to_string(out_dir.join("raw.log")).expect("raw.log");
    assert!(raw_log.contains("ola roger"));

    let timeline = fs::read_to_string(out_dir.join("timeline.jsonl")).expect("timeline.jsonl");
    assert!(timeline.contains("\"kind\":\"output\""));
    assert!(timeline.contains("\"kind\":\"step\""));
    assert!(timeline.contains("\"kind\":\"exit\""));

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn kills_child_process_group_on_timeout_without_orphans() {
    let out_dir = temp_out_dir("orphan-check");
    let marker = format!("pty_lab_orphan_marker_{}", std::process::id());
    let script_src = r#"
        wait_text "started" 5000
        wait_text "never_appears" 300
    "#;
    let steps = parse_script(script_src).expect("roteiro válido");

    let shell_cmd = format!("python3 -c 'import time, sys; print(\"started\", flush=True); time.sleep(30)' \"{marker}\"");
    let res = run_probe(ProbeConfig {
        cols: 80,
        rows: 24,
        out_dir: out_dir.clone(),
        command: "sh".to_string(),
        args: vec!["-c".to_string(), shell_cmd],
        steps,
        cwd: None,
    });

    assert!(res.is_err(), "esperava falha por timeout");

    // Dá um breve instante para o SO limpar o processo após SIGKILL e confirma ausência de órfãos.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let pgrep = Command::new("pgrep")
        .arg("-f")
        .arg(&marker)
        .output()
        .expect("pgrep disponível no macOS");
    assert!(
        !pgrep.status.success(),
        "processo órfão ainda ativo: {}",
        String::from_utf8_lossy(&pgrep.stdout)
    );

    let timeline = fs::read_to_string(out_dir.join("timeline.jsonl")).expect("timeline.jsonl");
    assert!(timeline.contains("\"kind\":\"error\""));

    let _ = fs::remove_dir_all(&out_dir);
}
