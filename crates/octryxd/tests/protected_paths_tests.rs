//! Entrega que altera config de agente ou do Octryx espera o humano antes dos checks (F2, D53).

use octryx_adapters::{
    Adapter, AdapterError, ClaudeAdapter, SessionSpec, SpawnPlan, StateDetector, VersionCheck,
};
use octryx_core::SubjectFilter;
use octryx_core::api::{ApprovalListResult, ApprovalRequest, ERR_FORBIDDEN};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

const TOOL: &str = "octryx:protected_paths";
const TOML: &str =
    "[notify]\ncommand = []\n[policy]\nworker_sandbox = \"none\"\nlead_sandbox = \"none\"\n";

struct FakeAdapter(PathBuf);

impl Adapter for FakeAdapter {
    fn id(&self) -> &str {
        "claude-code"
    }
    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.0.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        ClaudeAdapter::new().detector(spec)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare("1.0.0", output)
    }
}

struct Rpc(
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
);

impl Rpc {
    async fn connect(sock: &Path) -> Self {
        let (r, w) = UnixStream::connect(sock).await.unwrap().into_split();
        Self(BufReader::new(r), w)
    }
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
        self.1
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
}

async fn wait_file(path: &Path) -> String {
    for _ in 0..500 {
        if let Ok(s) = fs::read_to_string(path)
            && !s.is_empty()
        {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo ausente: {}", path.display());
}

/// Grava o token no mesmo arquivo (lead e worker herdam o ambiente) e, se o teste pedir, tenta
/// aprovar o pedido aberto pelo socket de controle: de dentro da sessão deve ser recusado.
const AGENT_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, socket, time
open(os.environ['TOKEN_PATH'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])
out = os.environ['OUT_DIR']
who = os.environ['OCTRYX_SESSION_TOKEN'][:8]
while not os.path.exists(out + '/apr_id'):
    time.sleep(0.05)
time.sleep(0.2)
apr = open(out + '/apr_id').read().strip()
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(os.environ['OCTRYX_CONTROL_SOCKET'])
s.sendall((json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'approval.decide', 'params': {'approval_id': apr, 'approve': True}}) + '\n').encode())
r = s.recv(4096).decode()
open(out + '/decide.%s.tmp' % who, 'w').write(r)
os.rename(out + '/decide.%s.tmp' % who, out + '/decide.%s.json' % who)
time.sleep(60)
"#;

struct Env {
    _tmp: TempDir,
    out: PathBuf,
    daemon: octryxd::daemon::DaemonHandle,
    rpc: Rpc,
    lead: String,
    worker: String,
    worker_id: String,
    worktree: PathBuf,
}

fn git(dir: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test"])
        .args(["-c", &format!("user.email={}@{}", "test", "invalid")])
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Env {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, tmp.path(), &["init", "-q", "-b", "main"]);
        fs::write(repo.join("src/lib.rs"), "pub fn v() {}\n").unwrap();
        fs::write(repo.join(".mcp.json"), "{}\n").unwrap();
        std::fs::write(
            repo.join("README.md"),
            include_str!("fixtures/project-guide.txt"),
        )
        .unwrap();
        git(
            &repo,
            tmp.path(),
            &["add", "src/lib.rs", ".mcp.json", "README.md"],
        );
        git(&repo, tmp.path(), &["commit", "-qm", "initial"]);
        let script_path = repo.join("fake.py");
        fs::write(&script_path, AGENT_SCRIPT).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "{TOML}\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOKEN_PATH\", \"HOME\", \"OUT_DIR\", \"OCTRYX_CONTROL_SOCKET\"]\n",
                script_path.display()
            ),
        )
        .unwrap();
        let daemon = start_daemon(DaemonConfig {
            data_dir: data,
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let fake = script_path.clone();
        daemon.sessions().set_profile_adapter_override(
            "claude",
            Arc::new(move || Box::new(FakeAdapter(fake.clone()))),
        );
        let mut rpc = Rpc::connect(daemon.socket_path()).await;
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        let token_path = out.join("token");
        let env = json!({
            "PATH": std::env::var("PATH").unwrap_or_default(),
            "HOME": tmp.path(),
            "TOKEN_PATH": token_path,
            "OUT_DIR": out,
            "OCTRYX_CONTROL_SOCKET": daemon.socket_path(),
        });
        rpc.call("session.spawn", json!({"profile":"claude","role":"lead","workdir":repo,"session_id":"lead-test","env":env,"cols":80,"rows":24})).await;
        let lead = wait_file(&token_path).await;
        rpc.call("agent.task_create", json!({"token":lead,"task":{"id":"TASK-A","goal":"teste","acceptance":["ok"],"allowed_paths":["*"],"checks":["grep -q NEVER src/lib.rs"]}})).await;
        fs::remove_file(&token_path).unwrap();
        let spawned = rpc
            .call(
                "agent.spawn",
                json!({"token":lead,"profile":"claude","task_id":"TASK-A","prompt":"teste"}),
            )
            .await;
        let worker_id = spawned["session_id"].as_str().unwrap().to_string();
        let worktree = PathBuf::from(spawned["worktree"].as_str().unwrap());
        let worker = wait_file(&token_path).await;
        Self {
            _tmp: tmp,
            out,
            daemon,
            rpc,
            lead,
            worker,
            worker_id,
            worktree,
        }
    }

    fn home(&self) -> &Path {
        self._tmp.path()
    }

    /// Grava os arquivos no worktree, faz o commit e devolve o hash.
    fn commit(&self, files: &[(&str, &str)]) -> String {
        for (path, body) in files {
            let full = self.worktree.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, body).unwrap();
            git(&self.worktree, self.home(), &["add", "-f", path]);
        }
        git(&self.worktree, self.home(), &["commit", "-qm", "entrega"]);
        git(&self.worktree, self.home(), &["rev-parse", "HEAD"])
    }

    async fn submit(&mut self, commit: &str) {
        let token = self.worker.clone();
        self.rpc
            .call(
                "task.signal",
                json!({"token":token,"signal":{"kind":"submitted","commit":commit}}),
            )
            .await;
    }

    async fn pending(&mut self) -> Vec<ApprovalRequest> {
        let list: ApprovalListResult =
            serde_json::from_value(self.rpc.call("approval.list", json!({})).await).unwrap();
        list.pending
            .into_iter()
            .filter(|r| r.tool == TOOL)
            .collect()
    }

    async fn wait_request(&mut self) -> ApprovalRequest {
        for _ in 0..300 {
            if let Some(req) = self.pending().await.into_iter().next() {
                return req;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("pedido de aprovação não apareceu");
    }

    async fn decide(&mut self, id: &str, approve: bool, note: &str) {
        self.rpc
            .call(
                "approval.decide",
                json!({"approval_id": id, "approve": approve, "note": note}),
            )
            .await;
    }

    async fn types(&self) -> Vec<String> {
        let filter = SubjectFilter::parse("tasks.TASK-A.>").unwrap();
        self.daemon
            .bus()
            .list(&filter, Some(1), 200)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event.event_type)
            .collect()
    }

    async fn wait_type(&self, wanted: &str, times: usize) -> Vec<String> {
        for _ in 0..400 {
            let types = self.types().await;
            if types.iter().filter(|t| *t == wanted).count() >= times {
                return types;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("evento {wanted} não apareceu: {:?}", self.types().await);
    }

    async fn state(&self) -> (octryx_core::TaskStatus, u32, u32) {
        let id = octryx_core::TaskId::new("TASK-A").unwrap();
        let st = self
            .daemon
            .bus()
            .get_task_state(&id)
            .await
            .unwrap()
            .unwrap();
        (st.status, st.round, st.rounds_total)
    }

    async fn worker_messages(&self) -> Vec<String> {
        let filter = SubjectFilter::parse(&format!("msgs.{}", self.worker_id)).unwrap();
        self.daemon
            .bus()
            .list(&filter, Some(1), 200)
            .await
            .unwrap()
            .iter()
            .filter_map(|e| e.event.payload["body"].as_str().map(str::to_string))
            .collect()
    }
}

#[tokio::test]
async fn entrega_com_octryx_toml_espera_o_humano_e_aprovada_segue() {
    let mut env = Env::new().await;
    let commit = env.commit(&[("octryx.toml", TOML)]);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert_eq!(req.task_id.as_ref().unwrap().as_str(), "TASK-A");
    assert_eq!(req.targets, vec!["octryx.toml".to_string()]);
    assert!(req.command.contains(&commit) && req.command.contains("TASK-A"));
    // Enquanto espera, nada de checks: a task continua SUBMITTED.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(env.state().await.0, octryx_core::TaskStatus::Submitted);
    assert!(!env.types().await.contains(&"checking".to_string()));

    env.decide(&req.approval_id, true, "pode").await;
    let types = env.wait_type("checks.failed", 1).await;
    let tail: Vec<&str> = types.iter().map(String::as_str).skip(3).take(3).collect();
    assert_eq!(tail, ["submitted", "checking", "checks.failed"]);
    assert!(env.pending().await.is_empty());
}

#[tokio::test]
async fn automacao_exige_aprovacao_antes_dos_checks() {
    let mut env = Env::new().await;
    let commit = env.commit(&[
        (".github/workflows/ci.yml", "name: example"),
        (".husky/pre-commit", "exit 0"),
        ("crates/example/build.rs", "fn main() {}"),
        ("scripts/check.sh", "exit 0"),
        ("src/lib.rs", "pub fn v() {}"),
    ]);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert_eq!(
        req.targets,
        [
            ".github/workflows/ci.yml",
            ".husky/pre-commit",
            "crates/example/build.rs",
            "scripts/check.sh"
        ]
    );
    assert!(!env.types().await.contains(&"checking".to_string()));
    env.decide(&req.approval_id, false, "revise").await;
    env.wait_type("returned", 1).await;
    assert_eq!(
        env.state().await,
        (octryx_core::TaskStatus::InProgress, 1, 1)
    );
}

#[tokio::test]
async fn negada_volta_ao_worker_com_a_nota_sem_gastar_rodada() {
    let mut env = Env::new().await;
    let commit = env.commit(&[(".mcp.json", "{\"mcpServers\":{}}\n")]);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert_eq!(req.targets, vec![".mcp.json".to_string()]);
    env.decide(&req.approval_id, false, "peça ao lead").await;

    let types = env.wait_type("returned", 1).await;
    assert!(!types.contains(&"checking".to_string()), "{types:?}");
    let (status, round, total) = env.state().await;
    assert_eq!(status, octryx_core::TaskStatus::InProgress);
    assert_eq!((round, total), (1, 1), "a devolução não gasta rodada");
    let messages = env.worker_messages().await;
    assert!(
        messages.iter().any(|m| m.contains("peça ao lead")),
        "{messages:?}"
    );
    let feedback = fs::read_to_string(env.worktree.join(".octryx/feedback.md")).unwrap();
    assert!(feedback.contains("peça ao lead") && feedback.contains(".mcp.json"));

    // O worker refaz o commit sem o arquivo protegido: sem pedido, segue direto para os checks.
    git(
        &env.worktree,
        env.home(),
        &["reset", "-q", "--hard", "HEAD~1"],
    );
    let clean = env.commit(&[("src/lib.rs", "pub fn v() { /* ok */ }\n")]);
    env.submit(&clean).await;
    let types = env.wait_type("checks.failed", 1).await;
    assert!(types.contains(&"checking".to_string()));
    assert!(env.pending().await.is_empty());
}

#[tokio::test]
async fn outro_commit_pede_de_novo() {
    let mut env = Env::new().await;
    let first = env.commit(&[(".mcp.json", "{\"a\":1}\n")]);
    env.submit(&first).await;
    let req = env.wait_request().await;
    env.decide(&req.approval_id, true, "").await;
    env.wait_type("resumed", 1).await;

    let second = env.commit(&[(".mcp.json", "{\"a\":2}\n")]);
    assert_ne!(first, second);
    env.submit(&second).await;
    let again = env.wait_request().await;
    assert_ne!(again.approval_id, req.approval_id);
    assert!(again.command.contains(&second) && !again.command.contains(&first));
    assert_eq!(env.state().await.0, octryx_core::TaskStatus::Submitted);
}

#[tokio::test]
async fn entrega_sem_caminho_protegido_nao_muda_em_nada() {
    let mut env = Env::new().await;
    let commit = env.commit(&[
        ("src/lib.rs", "pub fn v() { /* ok */ }\n"),
        (".claude/notes.md", "nota\n"),
        ("octryx.toml.bak", "x\n"),
    ]);
    env.submit(&commit).await;
    let types = env.wait_type("checks.failed", 1).await;
    let tail: Vec<&str> = types.iter().map(String::as_str).skip(3).take(3).collect();
    assert_eq!(tail, ["submitted", "checking", "checks.failed"]);
    assert!(env.pending().await.is_empty());
    assert!(!types.contains(&"returned".to_string()));
}

#[tokio::test]
async fn lead_e_worker_nao_aprovam_o_pedido() {
    let mut env = Env::new().await;
    let commit = env.commit(&[("octryx-playbook.md", "x\n")]);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    fs::write(env.out.join("apr_id"), &req.approval_id).unwrap();
    // Lead e worker tentam aprovar por dentro da sessão e são recusados.
    let mut answers = Vec::new();
    for _ in 0..200 {
        answers = fs::read_dir(&env.out)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect();
        if answers.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(answers.len(), 2, "lead e worker deveriam tentar");
    for answer in answers {
        let v: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(v["error"]["code"], ERR_FORBIDDEN, "{v}");
    }
    assert!(!env.lead.is_empty());
    assert_eq!(env.pending().await.len(), 1);
    assert_eq!(env.state().await.0, octryx_core::TaskStatus::Submitted);
    assert!(!env.types().await.contains(&"checking".to_string()));
}

#[tokio::test]
async fn pedido_lista_ate_dez_arquivos() {
    let mut env = Env::new().await;
    let files: Vec<(String, &str)> = (0..12)
        .map(|i| (format!(".claude/hooks/h{i}.sh"), "x\n"))
        .collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
    let commit = env.commit(&refs);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert_eq!(req.targets.len(), 10);
    assert!(
        req.command.contains("e mais 2 arquivo(s)"),
        "{}",
        req.command
    );
}

#[tokio::test]
async fn hook_do_worker_nega_escrita_em_config_com_o_motivo() {
    let mut env = Env::new().await;
    let token = env.worker.clone();
    let wt = env.worktree.display().to_string();
    for (tool, key, target) in [
        ("Write", "file_path", "octryx.toml".to_string()),
        ("Edit", "file_path", format!("{wt}/.claude/settings.json")),
    ] {
        let result = env
            .rpc
            .call(
                "hook.report",
                json!({"token":token,"harness":"claude-code","event":"PreToolUse",
                    "payload":{"tool_name":tool,"tool_input":{key:target}}}),
            )
            .await;
        let decision = &result["decision"];
        assert_eq!(decision["action"], "deny", "{decision}");
        assert!(
            decision["reason"]
                .as_str()
                .unwrap()
                .contains("configuração de agente é protegida; descreva a mudança ao lead")
        );
    }
    // Arquivo comum continua liberado.
    let result = env
        .rpc
        .call(
            "hook.report",
            json!({"token":token,"harness":"claude-code","event":"PreToolUse",
                "payload":{"tool_name":"Write","tool_input":{"file_path":"src/new.rs"}}}),
        )
        .await;
    assert_eq!(result["decision"]["action"], "allow");
    // Pasta `octryx/` (incluindo `octryx/projeto.toml`) também é negada após o reset de negações.
    let result = env
        .rpc
        .call(
            "hook.report",
            json!({"token":token,"harness":"claude-code","event":"PreToolUse",
                "payload":{"tool_name":"Write","tool_input":{"file_path":"octryx/projeto.toml"}}}),
        )
        .await;
    assert_eq!(result["decision"]["action"], "deny", "{result}");
    assert!(
        result["decision"]["reason"]
            .as_str()
            .unwrap()
            .contains("configuração de agente é protegida; descreva a mudança ao lead")
    );
    // O lead não é afetado.
    let lead = env.lead.clone();
    let result = env
        .rpc
        .call(
            "hook.report",
            json!({"token":lead,"harness":"claude-code","event":"PreToolUse",
                "payload":{"tool_name":"Write","tool_input":{"file_path":"octryx.toml"}}}),
        )
        .await;
    assert_ne!(result["decision"]["action"], "deny");
}

#[tokio::test]
async fn entrega_com_octryx_projeto_toml_espera_o_humano() {
    let mut env = Env::new().await;
    let commit = env.commit(&[("octryx/projeto.toml", "id = \"proj-teste\"\n")]);
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert_eq!(req.task_id.as_ref().unwrap().as_str(), "TASK-A");
    assert_eq!(req.targets, vec!["octryx/projeto.toml".to_string()]);
    assert!(!env.types().await.contains(&"checking".to_string()));
    env.decide(&req.approval_id, false, "negado").await;
    env.wait_type("returned", 1).await;
}

#[tokio::test]
async fn worktree_sem_git_depois_da_atribuicao_exige_decisao() {
    let mut env = Env::new().await;
    let commit = env.commit(&[("octryx.toml", TOML)]);
    fs::rename(env.worktree.join(".git"), env.worktree.join(".git.saved")).unwrap();
    env.submit(&commit).await;
    let req = env.wait_request().await;
    assert!(req.command.contains("não foi possível comparar"));
    assert_eq!(env.state().await.0, octryx_core::TaskStatus::Submitted);
    assert!(!env.types().await.contains(&"checking".to_string()));
}
