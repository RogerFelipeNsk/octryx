use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::TempDir;

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().expect("child already taken").id()
    }

    fn terminate_gracefully(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let pid = self.pid();
        let kill_ok = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .expect("falha ao enviar SIGTERM");
        assert!(kill_ok.success(), "kill -TERM falhou para pid {pid}");

        let child = self.child.as_mut().expect("child already taken");
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.child.take();
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "processo {pid} não encerrou dentro de {timeout:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

fn octryxd_bin() -> PathBuf {
    let sibling = octryx_bin().with_file_name("octryxd");
    if sibling.exists() {
        return sibling;
    }
    let status = Command::new(env!("CARGO"))
        .args(["build", "--bin", "octryxd"])
        .status()
        .expect("falha ao compilar octryxd");
    assert!(status.success(), "cargo build --bin octryxd falhou");
    sibling
}

fn run_octryx(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("falha ao executar octryx")
}

fn spawn_daemon(data_dir: &Path) -> ChildGuard {
    let child = Command::new(octryxd_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("falha ao iniciar octryxd");
    let guard = ChildGuard::new(child);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let out = run_octryx(data_dir, &["status"]);
        if out.status.success() {
            return guard;
        }
        assert!(
            Instant::now() < deadline,
            "octryxd não ficou pronto no prazo; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn e2e_cli_and_daemon_lifecycle_without_orphans() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path();
    let example_task = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/task.json");

    // Quando daemon está parado, `octryx status` retorna erro com mensagem clara.
    let stopped = run_octryx(data_dir, &["status"]);
    assert!(!stopped.status.success());
    let stopped_err = String::from_utf8_lossy(&stopped.stderr);
    assert!(
        stopped_err.contains("não está rodando"),
        "mensagem inesperada: {stopped_err}"
    );

    // 1. Sobe o daemon e confirma `octryx status`.
    let mut daemon = spawn_daemon(data_dir);
    let status_out = run_octryx(data_dir, &["status", "--json"]);
    assert!(status_out.status.success());
    let status_json: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["data_dir"], data_dir.display().to_string());

    // 2. Sobe `events tail` em segundo plano filtrando eventos de transição de tasks.
    let mut tail_child = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .args(["events", "tail", "--filter", "tasks.>", "--from", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let tail_stdout = tail_child.stdout.take().unwrap();
    let mut tail_guard = ChildGuard::new(tail_child);

    let tail_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let tail_lines_bg = Arc::clone(&tail_lines);
    let reader_thread = std::thread::spawn(move || {
        let reader = BufReader::new(tail_stdout);
        for line in reader.lines().map_while(Result::ok) {
            tail_lines_bg.lock().unwrap().push(line);
        }
    });

    // 3. Cria e atribui a task; `events tail` deve mostrar `created` e `assigned`.
    let create_out = run_octryx(
        data_dir,
        &["task", "create", "-f", example_task.to_str().unwrap()],
    );
    assert!(
        create_out.status.success(),
        "create falhou: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );

    let assign_out = run_octryx(data_dir, &["task", "assign", "TASK-101", "codex-1"]);
    assert!(
        assign_out.status.success(),
        "assign falhou: {}",
        String::from_utf8_lossy(&assign_out.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let lines = tail_lines.lock().unwrap();
        if lines.len() >= 2 {
            assert!(lines[0].contains("(created)"), "linha 0: {}", lines[0]);
            assert!(lines[1].contains("(assigned)"), "linha 1: {}", lines[1]);
            break;
        }
        drop(lines);
        assert!(
            Instant::now() < deadline,
            "events tail não recebeu created/assigned"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 4. Transição inválida (atribuir de novo estando ASSIGNED) -> erro -32001.
    let invalid_assign = run_octryx(data_dir, &["task", "assign", "TASK-101", "agy"]);
    assert!(!invalid_assign.status.success());
    let invalid_err = String::from_utf8_lossy(&invalid_assign.stderr);
    assert!(
        invalid_err.contains("-32001"),
        "esperado erro -32001, obtido: {invalid_err}"
    );

    // 5. Publicar mesma criação duas vezes (mesmo id) -> erro de duplicado sem evento novo.
    let dup_create = run_octryx(
        data_dir,
        &["task", "create", "-f", example_task.to_str().unwrap()],
    );
    assert!(!dup_create.status.success());
    let dup_err = String::from_utf8_lossy(&dup_create.stderr);
    assert!(
        dup_err.contains("-32004"),
        "esperado erro -32004, obtido: {dup_err}"
    );

    let list_before_restart = run_octryx(data_dir, &["events", "list", "--json"]);
    assert!(list_before_restart.status.success());
    let events_before: Vec<serde_json::Value> =
        serde_json::from_slice(&list_before_restart.stdout).unwrap();
    // D22: 2 pedidos aceitos (request + transition = 4) + 2 pedidos recusados (2) = 6 eventos.
    assert_eq!(events_before.len(), 6);

    // Verifica também erro de validação campo a campo (-32002) com JSON inválido de contrato.
    let bad_file = dir.path().join("bad-task.json");
    fs::write(
        &bad_file,
        r#"{
          "id": "TASK-BAD",
          "goal": "",
          "acceptance": [],
          "allowed_paths": []
        }"#,
    )
    .unwrap();
    let val_fail = run_octryx(
        data_dir,
        &["task", "create", "-f", bad_file.to_str().unwrap()],
    );
    assert!(!val_fail.status.success());
    let val_err = String::from_utf8_lossy(&val_fail.stderr);
    assert!(val_err.contains("-32002") && val_err.contains("goal:"));

    // 6. Encerra e reinicia o daemon: `task status` e `events list` preservados.
    let term_status = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(term_status.success());
    // Ao encerrar o daemon, o `tail` deve encerrar limpo por EOF da conexão.
    let tail_deadline = Instant::now() + Duration::from_secs(5);
    let tail_exit = loop {
        if let Some(st) = tail_guard.child.as_mut().unwrap().try_wait().unwrap() {
            tail_guard.child.take();
            break st;
        }
        if Instant::now() >= tail_deadline {
            break tail_guard.terminate_gracefully(Duration::from_secs(2));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        tail_exit.success(),
        "events tail saiu com erro: {tail_exit}"
    );
    reader_thread.join().unwrap();

    let mut daemon2 = spawn_daemon(data_dir);
    let task_st_out = run_octryx(data_dir, &["task", "status", "TASK-101", "--json"]);
    assert!(task_st_out.status.success());
    let task_st: serde_json::Value = serde_json::from_slice(&task_st_out.stdout).unwrap();
    assert_eq!(task_st["status"], "ASSIGNED");
    assert_eq!(task_st["assignee"], "codex-1");
    assert_eq!(task_st["revision"], 2);

    let list_after_restart = run_octryx(data_dir, &["events", "list", "--json"]);
    assert!(list_after_restart.status.success());
    let events_after: Vec<serde_json::Value> =
        serde_json::from_slice(&list_after_restart.stdout).unwrap();
    // Inclui os 6 eventos anteriores + o pedido recusado de validação de TASK-BAD (D22).
    assert_eq!(events_after.len(), 7);
    assert_eq!(
        &events_after[..events_before.len()],
        events_before.as_slice()
    );
    assert_eq!(events_after[6]["subject"], "requests.task.create");
    assert_eq!(events_after[6]["type"], "rejected");
    assert_eq!(events_after[6]["task_id"], "TASK-BAD");

    // Exercita também `octryx task cancel` numa task em CREATED.
    let cancel_task = dir.path().join("cancel-task.json");
    fs::write(
        &cancel_task,
        r#"{
          "id": "TASK-CANCEL",
          "goal": "Cancelar",
          "acceptance": ["ok"],
          "allowed_paths": ["crates/**"]
        }"#,
    )
    .unwrap();
    assert!(
        run_octryx(
            data_dir,
            &["task", "create", "-f", cancel_task.to_str().unwrap()]
        )
        .status
        .success()
    );
    let cancel_out = run_octryx(
        data_dir,
        &["task", "cancel", "TASK-CANCEL", "--reason", "teste e2e"],
    );
    assert!(cancel_out.status.success());

    // 7. Encerra tudo sem processos órfãos.
    let final_status = daemon2.terminate_gracefully(Duration::from_secs(5));
    assert!(final_status.success());
    assert!(!data_dir.join("octryxd.sock").exists());
}

#[test]
fn cli_init_creates_octryx_toml_and_refuses_overwrite_without_force() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("octryx.toml");

    // 1. Cria octryx.toml sem precisar de daemon rodando
    let init_out = Command::new(octryx_bin())
        .current_dir(dir.path())
        .args(["init"])
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "octryx init falhou: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(cfg_path.exists());
    let playbook_path = dir.path().join("octryx-playbook.md");
    assert!(playbook_path.exists());
    let playbook_template = fs::read_to_string(&playbook_path).unwrap();
    assert!(playbook_template.contains("<!--"));
    assert!(playbook_template.contains("-->"));
    assert!(playbook_template.contains("Perfil por tipo de tarefa"));
    assert!(playbook_template.contains("Checks por área"));
    assert!(playbook_template.contains("Pastas proibidas"));
    assert!(playbook_template.contains("Regras de merge"));

    let raw = fs::read_to_string(&cfg_path).unwrap();
    let parsed = octryx_core::OctryxConfig::from_toml_str(&raw).unwrap();
    assert_eq!(parsed.agents["claude"].command, "claude");
    assert_eq!(parsed.agents["codex"].command, "codex");
    assert_eq!(parsed.agents["agy"].command, "agy");
    assert_eq!(parsed.agents["cursor"].command, "agent");
    assert_eq!(parsed.agents["cursor"].sandbox_writable, ["~/.cursor"]);
    assert_eq!(parsed.policy.lead_sandbox, octryx_core::LeadSandboxMode::Os);
    assert!(parsed.policy.lead_writable.is_empty());
    assert!(raw.contains("lead_sandbox = \"os\" #"));
    assert!(raw.contains("lead_writable = [] #"));
    assert!(raw.contains("Add the real agent state directory here if it differs."));

    // 2. Recusa sobrescrever sem --force e preserva conteúdo existente
    fs::write(&cfg_path, "# custom\n").unwrap();
    fs::write(&playbook_path, "# meu playbook\n").unwrap();
    let refuse_out = Command::new(octryx_bin())
        .current_dir(dir.path())
        .args(["init"])
        .output()
        .unwrap();
    assert!(!refuse_out.status.success());
    let err = String::from_utf8_lossy(&refuse_out.stderr);
    assert!(err.contains("--force"), "erro inesperado: {err}");
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), "# custom\n");
    assert_eq!(
        fs::read_to_string(&playbook_path).unwrap(),
        "# meu playbook\n"
    );

    // 3. Com --force sobrescreve octryx.toml, mas preserva octryx-playbook.md
    let force_out = Command::new(octryx_bin())
        .current_dir(dir.path())
        .args(["init", "--force"])
        .output()
        .unwrap();
    assert!(force_out.status.success());
    let overwritten = fs::read_to_string(&cfg_path).unwrap();
    assert!(octryx_core::OctryxConfig::from_toml_str(&overwritten).is_ok());
    assert_eq!(
        fs::read_to_string(&playbook_path).unwrap(),
        "# meu playbook\n"
    );
}
