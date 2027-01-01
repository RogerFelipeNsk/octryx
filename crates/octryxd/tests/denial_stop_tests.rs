//! Parada da sessão por negações (`[policy] max_consecutive_denials` e `max_session_denials`).

use octryx_adapters::{
    Adapter, AdapterError, ClaudeAdapter, SessionSpec, SpawnPlan, StateDetector, VersionCheck,
};
use octryx_core::SubjectFilter;
use octryx_core::api::{ApprovalListResult, AttachFrame, ERR_FORBIDDEN, METHOD_SESSION_ATTACH};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

const DENY_CMD: &str = "git push origin main";
const ASK_CMD: &str = "git branch -D old";

fn fixed_text(n: u32) -> String {
    format!(
        "parou após {n} negações; não tente o mesmo efeito por outro caminho; o humano foi avisado; explique o que precisava e espere"
    )
}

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
    async fn raw(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
        self.1
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let response = self.raw(method, params).await;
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

fn exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

const TOKEN_SCRIPT: &str = "#!/usr/bin/env python3\nimport os,time\nopen(os.environ['TOKEN_PATH'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])\ntime.sleep(40)\n";

struct Env {
    _tmp: TempDir,
    data: PathBuf,
    out: PathBuf,
    daemon: octryxd::daemon::DaemonHandle,
    rpc: Rpc,
    lead: String,
    worker: String,
    worker_id: String,
}

impl Env {
    /// Lead (e worker com task, se pedido) com agentes falsos. `policy` entra em `[policy]`.
    async fn new(policy: &str, with_worker: bool, script: &str, notify: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "base", "README.md"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                &format!("user.email={}@{}", "test", "invalid"),
                "commit",
                "-qm",
                "initial",
            ][..],
        ] {
            if args[0] == "add" {
                fs::write(repo.join("base"), "base").unwrap();
                std::fs::write(
                    repo.join("README.md"),
                    include_str!("fixtures/project-guide.txt"),
                )
                .unwrap();
            }
            assert!(
                Command::new("git")
                    .args(args)
                    .env("HOME", tmp.path())
                    .env("XDG_CONFIG_HOME", tmp.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .current_dir(&repo)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let script_path = repo.join("fake.py");
        exec(&script_path, script);
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\n{notify}\n[policy]\nworker_sandbox = \"none\"\nlead_sandbox = \"none\"\n{policy}\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOKEN_PATH\", \"HOME\", \"OUT_DIR\", \"OCTRYX_CONTROL_SOCKET\"]\n",
                script_path.display()
            ),
        )
        .unwrap();
        let daemon = start_daemon(DaemonConfig {
            data_dir: data.clone(),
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
        // Pasta própria para o token e as saídas dos agentes falsos.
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
        let (mut worker, mut worker_id) = (String::new(), String::new());
        if with_worker {
            rpc.call("agent.task_create", json!({"token":lead,"task":{"id":"TASK-A","goal":"teste","acceptance":["ok"],"allowed_paths":["*"],"checks":[]}})).await;
            fs::remove_file(&token_path).unwrap();
            let spawned = rpc
                .call(
                    "agent.spawn",
                    json!({"token":lead,"profile":"claude","task_id":"TASK-A","prompt":"teste"}),
                )
                .await;
            worker_id = spawned["session_id"].as_str().unwrap().to_string();
            worker = wait_file(&token_path).await;
            for (event, payload) in [
                ("SessionStart", json!({"source":"startup"})),
                ("UserPromptSubmit", json!({})),
            ] {
                rpc.call(
                    "hook.report",
                    json!({"token":worker,"harness":"claude-code","event":event,"payload":payload}),
                )
                .await;
            }
        }
        Self {
            _tmp: tmp,
            data,
            out,
            daemon,
            rpc,
            lead,
            worker,
            worker_id,
        }
    }

    async fn simple(policy: &str) -> Self {
        Self::new(policy, true, TOKEN_SCRIPT, "command = []").await
    }

    async fn tool(&mut self, token: &str, tool: &str, input: Value) -> Value {
        pre_tool(&mut self.rpc, token, tool, input).await
    }

    async fn bash(&mut self, command: &str) -> Value {
        let token = self.worker.clone();
        self.tool(&token, "Bash", json!({ "command": command }))
            .await
    }

    async fn pending(&mut self) -> Vec<octryx_core::api::ApprovalRequest> {
        let list: ApprovalListResult =
            serde_json::from_value(self.rpc.call("approval.list", json!({})).await).unwrap();
        list.pending
    }

    async fn stop_requests(&mut self) -> Vec<octryx_core::api::ApprovalRequest> {
        self.pending()
            .await
            .into_iter()
            .filter(|r| r.tool == "octryx:denial_limit")
            .collect()
    }

    async fn decide(&mut self, id: &str, approve: bool, note: &str) {
        self.rpc
            .call(
                "approval.decide",
                json!({"approval_id": id, "approve": approve, "note": note}),
            )
            .await;
    }

    async fn events(&self, filter: &str) -> Vec<octryx_bus::SequencedEvent> {
        let filter = SubjectFilter::parse(filter).unwrap();
        self.daemon.bus().list(&filter, Some(1), 500).await.unwrap()
    }

    /// Mensagens do runtime para a sessão cujo corpo contém `needle`.
    async fn messages(&self, session: &str, needle: &str) -> Vec<String> {
        self.events(&format!("msgs.{session}"))
            .await
            .iter()
            .filter_map(|e| e.event.payload["body"].as_str().map(str::to_string))
            .filter(|b| b.contains(needle))
            .collect()
    }
}

async fn pre_tool(rpc: &mut Rpc, token: &str, tool: &str, input: Value) -> Value {
    let result = rpc
        .call(
            "hook.report",
            json!({"token":token,"harness":"claude-code","event":"PreToolUse",
                "payload":{"tool_name":tool,"tool_input":input}}),
        )
        .await;
    result["decision"].clone()
}

fn is_deny(d: &Value) -> bool {
    d["action"] == "deny"
}

fn is_allow(d: &Value) -> bool {
    d["action"] == "allow"
}

#[tokio::test]
async fn tres_seguidas_param_e_a_quarta_recebe_o_texto_fixo() {
    let mut env = Env::simple("").await;
    for _ in 0..3 {
        let d = env.bash(DENY_CMD).await;
        assert!(is_deny(&d), "{d}");
        assert!(d["reason"].as_str().unwrap().contains("bloqueado"), "{d}");
    }
    let d = env.bash("echo ok").await;
    assert!(is_deny(&d), "{d}");
    assert_eq!(d["reason"], fixed_text(3));
    let stops = env.stop_requests().await;
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].session_id.as_str(), env.worker_id);
    assert_eq!(stops[0].rule.as_deref(), Some("max_consecutive_denials"));
    assert!(stops[0].command.contains(&env.worker_id), "{stops:?}");
    assert!(stops[0].command.contains(DENY_CMD), "{stops:?}");
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn permitida_no_meio_zera_a_seguida_mas_nao_a_total() {
    let mut env = Env::simple("max_session_denials = 5").await;
    for cmd in [DENY_CMD, DENY_CMD, "echo ok", DENY_CMD, DENY_CMD] {
        let d = env.bash(cmd).await;
        assert_eq!(is_allow(&d), cmd == "echo ok", "{d}");
    }
    // Quatro negações no total, só duas seguidas: continua livre.
    assert!(is_allow(&env.bash("echo ok").await));
    assert!(env.stop_requests().await.is_empty());
    // A quinta fecha o total (a seguida é 1): a total não tinha sido zerada.
    assert!(is_deny(&env.bash(DENY_CMD).await));
    let d = env.bash("echo ok").await;
    assert_eq!(d["reason"], fixed_text(5));
    let stops = env.stop_requests().await;
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].rule.as_deref(), Some("max_session_denials"));
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn vinte_no_total_param_com_o_padrao() {
    let mut env = Env::simple("").await;
    for i in 0..20 {
        assert!(is_deny(&env.bash(DENY_CMD).await), "{i}");
        if i < 19 {
            assert!(is_allow(&env.bash("echo ok").await), "{i}");
        }
    }
    let d = env.bash("echo ok").await;
    assert_eq!(d["reason"], fixed_text(20));
    assert_eq!(env.stop_requests().await.len(), 1);
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn zero_desliga_os_dois_limites() {
    let mut env = Env::simple("max_consecutive_denials = 0\nmax_session_denials = 0").await;
    for _ in 0..30 {
        let d = env.bash(DENY_CMD).await;
        assert!(d["reason"].as_str().unwrap().contains("bloqueado"), "{d}");
    }
    assert!(is_allow(&env.bash("echo ok").await));
    assert!(env.pending().await.is_empty());
    assert!(
        env.events(&format!("agents.{}.denial_limit", env.worker_id))
            .await
            .is_empty()
    );
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn pedido_vencido_e_repeticao_em_aberto_nao_contam() {
    let mut env = Env::simple("approval_timeout_seconds = 1\nmax_consecutive_denials = 2").await;
    // Três pedidos distintos vencem o prazo (em paralelo) e o primeiro se repete em aberto.
    let mut tasks = Vec::new();
    for cmd in [
        "git branch -D a",
        "git branch -D b",
        "git branch -D c",
        "git branch -D d",
    ] {
        let sock = env.daemon.socket_path().to_path_buf();
        let token = env.worker.clone();
        tasks.push(tokio::spawn(async move {
            let mut rpc = Rpc::connect(&sock).await;
            pre_tool(&mut rpc, &token, "Bash", json!({ "command": cmd })).await
        }));
    }
    for task in tasks {
        assert!(is_deny(&task.await.unwrap()));
    }
    for _ in 0..3 {
        let d = env.bash("git branch -D a").await;
        assert!(is_deny(&d), "{d}");
        assert!(d["reason"].as_str().unwrap().contains("aguarda"), "{d}");
    }
    assert!(is_allow(&env.bash("echo ok").await));
    assert!(env.stop_requests().await.is_empty());
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn parado_deixa_leitura_e_mcp_do_octryx_e_nega_o_resto() {
    let mut env = Env::simple("").await;
    for _ in 0..3 {
        env.bash(DENY_CMD).await;
    }
    let w = env.worker.clone();
    let read = env.tool(&w, "Read", json!({"file_path": "base"})).await;
    assert!(is_allow(&read), "{read}");
    let own = env
        .tool(
            &w,
            "mcp__octryx__send_message",
            json!({"body": "preciso de ajuda"}),
        )
        .await;
    assert!(is_allow(&own), "{own}");
    for (tool, input) in [
        ("Bash", json!({"command": "echo ok"})),
        ("Write", json!({"file_path": "novo.txt", "content": "x"})),
        ("Edit", json!({"file_path": "base"})),
        ("mcp__outro__executar", json!({"nome": "x"})),
    ] {
        let d = env.tool(&w, tool, input).await;
        assert!(is_deny(&d), "{tool}: {d}");
        assert_eq!(d["reason"], fixed_text(3), "{tool}");
    }
    // Tentativas durante a parada não abrem outro pedido.
    assert_eq!(env.stop_requests().await.len(), 1);
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn aprovar_retoma_e_negar_mantem_parado_com_a_nota() {
    let mut env = Env::simple("").await;
    for _ in 0..3 {
        env.bash(DENY_CMD).await;
    }
    let id = env.stop_requests().await[0].approval_id.clone();
    env.decide(&id, false, "ainda não").await;
    assert!(env.pending().await.is_empty());
    let d = env.bash("echo ok").await;
    assert_eq!(d["reason"], fixed_text(3));
    // Negado: não abre pedido novo antes de 5 min.
    assert!(env.pending().await.is_empty());
    let wid = env.worker_id.clone();
    let denied = env.messages(&wid, "ainda não").await;
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert!(denied[0].contains("decisão: negado"), "{denied:?}");
    // O lead só é avisado uma vez, na parada.
    assert_eq!(env.messages("lead-test", "parou após").await.len(), 1);
}

#[tokio::test]
async fn aprovar_zera_as_contagens_e_o_agente_continua() {
    let mut env = Env::simple("").await;
    for _ in 0..3 {
        env.bash(DENY_CMD).await;
    }
    let id = env.stop_requests().await[0].approval_id.clone();
    env.decide(&id, true, "pode seguir").await;
    let wid = env.worker_id.clone();
    let approved = env.messages(&wid, "pode seguir").await;
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert!(approved[0].contains("decisão: aprovado"), "{approved:?}");
    assert!(is_allow(&env.bash("echo ok").await));
    // As duas contagens voltaram a zero: duas negações não param de novo.
    for _ in 0..2 {
        assert!(is_deny(&env.bash(DENY_CMD).await));
    }
    assert!(is_allow(&env.bash("echo ok").await));
    assert!(env.stop_requests().await.is_empty());
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn dez_chamadas_paralelas_geram_um_pedido_um_evento_e_um_aviso() {
    let mut env = Env::simple("").await;
    let mut tasks = Vec::new();
    for _ in 0..10 {
        let sock = env.daemon.socket_path().to_path_buf();
        let token = env.worker.clone();
        tasks.push(tokio::spawn(async move {
            let mut rpc = Rpc::connect(&sock).await;
            pre_tool(&mut rpc, &token, "Bash", json!({ "command": DENY_CMD })).await
        }));
    }
    for task in tasks {
        assert!(is_deny(&task.await.unwrap()));
    }
    assert_eq!(env.stop_requests().await.len(), 1);
    let filter = format!("agents.{}.denial_limit", env.worker_id);
    assert_eq!(env.events(&filter).await.len(), 1);
    assert_eq!(env.messages("lead-test", "parou após").await.len(), 1);
    // Mais tentativas na mesma parada não repetem pedido, evento nem aviso.
    for _ in 0..5 {
        env.bash(DENY_CMD).await;
    }
    assert_eq!(env.stop_requests().await.len(), 1);
    assert_eq!(env.events(&filter).await.len(), 1);
    assert_eq!(env.messages("lead-test", "parou após").await.len(), 1);
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn pedido_de_parada_nao_vira_liberacao_de_comando() {
    let mut env = Env::simple("approval_timeout_seconds = 1\nmax_consecutive_denials = 2").await;
    // O humano nega duas vezes o mesmo comando `ask`: a segunda para a sessão.
    for _ in 0..2 {
        let sock = env.daemon.socket_path().to_path_buf();
        let token = env.worker.clone();
        let call = tokio::spawn(async move {
            let mut rpc = Rpc::connect(&sock).await;
            pre_tool(&mut rpc, &token, "Bash", json!({ "command": ASK_CMD })).await
        });
        let id = loop {
            let found = env.pending().await.into_iter().find(|r| r.tool == "Bash");
            if let Some(r) = found {
                break r.approval_id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        env.decide(&id, false, "não").await;
        assert!(is_deny(&call.await.unwrap()));
    }
    let stop = env.stop_requests().await;
    assert_eq!(stop.len(), 1);
    env.decide(&stop[0].approval_id.clone(), true, "ok").await;
    // Aprovada a parada, o mesmo comando continua precisando de aprovação própria.
    let d = env.bash(ASK_CMD).await;
    assert!(is_deny(&d), "{d}");
    let open = env.pending().await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].tool, "Bash");
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn agente_nao_aprova_o_proprio_pedido() {
    let script = "#!/usr/bin/env python3\nimport json,os,socket,time\nopen(os.environ['TOKEN_PATH'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])\nout=os.environ['OUT_DIR']\nwhile not os.path.exists(out+'/apr_id'):\n    time.sleep(0.05)\ntime.sleep(0.2)\napr=open(out+'/apr_id').read().strip()\ns=socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\ns.connect(os.environ['OCTRYX_CONTROL_SOCKET'])\ns.sendall((json.dumps({'jsonrpc':'2.0','id':1,'method':'approval.decide','params':{'approval_id':apr,'approve':True}})+'\\n').encode())\nr=s.recv(4096).decode()\nopen(out+'/decide.%d.tmp' % os.getpid(),'w').write(r)\nos.rename(out+'/decide.%d.tmp' % os.getpid(), out+'/decide.%d.json' % os.getpid())\ntime.sleep(40)\n";
    let mut env = Env::new("", true, script, "command = []").await;
    for _ in 0..3 {
        env.bash(DENY_CMD).await;
    }
    let id = env.stop_requests().await[0].approval_id.clone();
    fs::write(env.out.join("apr_id"), &id).unwrap();
    // Os agentes (lead e worker) tentam aprovar e são recusados.
    let mut answered = 0;
    for _ in 0..200 {
        answered = fs::read_dir(&env.out)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .count();
        if answered >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(answered >= 1);
    for entry in fs::read_dir(&env.out).unwrap().flatten() {
        if entry.file_name().to_string_lossy().ends_with(".json") {
            let v: Value =
                serde_json::from_str(&fs::read_to_string(entry.path()).unwrap()).unwrap();
            assert_eq!(v["error"]["code"], ERR_FORBIDDEN, "{v}");
        }
    }
    assert_eq!(env.stop_requests().await.len(), 1);
    assert!(is_deny(&env.bash("echo ok").await));
    env.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn lead_so_zera_a_seguida_com_mensagem_digitada_pelo_humano() {
    for typed in [true, false] {
        let mut env = Env::new("", false, TOKEN_SCRIPT, "command = []").await;
        let lead = env.lead.clone();
        for _ in 0..2 {
            assert!(is_deny(
                &env.tool(&lead, "Bash", json!({"command": DENY_CMD})).await
            ));
        }
        if typed {
            let (reader, mut writer) = UnixStream::connect(env.daemon.socket_path())
                .await
                .unwrap()
                .into_split();
            let request = json!({"jsonrpc":"2.0","id":1,"method":METHOD_SESSION_ATTACH,
                "params":{"session_id":"lead-test","cols":80,"rows":24}});
            writer
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let mut answer = Vec::new();
            BufReader::new(reader)
                .read_until(b'\n', &mut answer)
                .await
                .unwrap();
            writer
                .write_all(&AttachFrame::Data(b"1".to_vec()).encode())
                .await
                .unwrap();
            writer.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        env.rpc
            .call(
                "hook.report",
                json!({"token":lead,"harness":"claude-code","event":"UserPromptSubmit","payload":{}}),
            )
            .await;
        assert!(is_deny(
            &env.tool(&lead, "Bash", json!({"command": DENY_CMD})).await
        ));
        let d = env.tool(&lead, "Bash", json!({"command": "echo ok"})).await;
        if typed {
            // A seguida voltou a zero: só uma negação desde o prompt.
            assert!(is_allow(&d), "{d}");
        } else {
            // Prompt sem digitação no terminal (injetado): a terceira seguida para.
            assert_eq!(d["reason"], fixed_text(3), "{d}");
        }
        env.daemon.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn parada_sobrevive_so_na_memoria_e_reinicio_cancela_o_pedido_aberto() {
    let mut env = Env::simple("").await;
    for _ in 0..3 {
        env.bash(DENY_CMD).await;
    }
    let id = env.stop_requests().await[0].approval_id.clone();
    let data = env.data.clone();
    env.daemon.shutdown().await.unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: data,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = Rpc::connect(daemon.socket_path()).await;
    let list: ApprovalListResult =
        serde_json::from_value(rpc.call("approval.list", json!({})).await).unwrap();
    assert!(list.pending.is_empty());
    let filter = SubjectFilter::parse(&format!("approvals.{id}.cancelled")).unwrap();
    assert_eq!(
        daemon.bus().list(&filter, Some(1), 10).await.unwrap().len(),
        1
    );
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn ciclo_completo_por_rpc_com_agente_falso() {
    // O agente falso negado insiste pelo socket de controle e depois retoma.
    let script = r#"#!/usr/bin/env python3
import json, os, socket, time
open(os.environ['TOKEN_PATH'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])
out = os.environ['OUT_DIR']
token = os.environ['OCTRYX_SESSION_TOKEN']
def hook(command):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(os.environ['OCTRYX_CONTROL_SOCKET'])
    req = {'jsonrpc': '2.0', 'id': 1, 'method': 'hook.report', 'params': {
        'token': token, 'harness': 'claude-code', 'event': 'PreToolUse',
        'payload': {'tool_name': 'Bash', 'tool_input': {'command': command}}}}
    s.sendall((json.dumps(req) + '\n').encode())
    buf = b''
    while not buf.endswith(b'\n'):
        buf += s.recv(65536)
    s.close()
    return json.loads(buf)['result']['decision']
def save(name, value):
    open(out + '/' + name + '.tmp', 'w').write(json.dumps(value))
    os.rename(out + '/' + name + '.tmp', out + '/' + name)
first = [hook('git push origin main') for _ in range(3)]
first.append(hook('echo ok'))
save('fase1.json', first)
while not os.path.exists(out + '/go'):
    time.sleep(0.05)
save('fase2.json', hook('echo ok'))
time.sleep(40)
"#;
    let notified_dir = TempDir::new().unwrap();
    let notified = notified_dir.path().join("notificacoes");
    let notifier = notified_dir.path().join("notify.sh");
    exec(
        &notifier,
        &format!("#!/bin/sh\necho \"$1\" >> '{}'\n", notified.display()),
    );
    let notify = format!(
        "command = [\"{}\", \"{{title}}\"]\non = [\"approval.requested\"]",
        notifier.display()
    );
    let mut env = Env::new("", false, script, &notify).await;
    let fase1: Value = serde_json::from_str(&wait_file(&env.out.join("fase1.json")).await).unwrap();
    for d in fase1.as_array().unwrap().iter().take(3) {
        assert!(
            is_deny(d) && d["reason"].as_str().unwrap().contains("bloqueado"),
            "{d}"
        );
    }
    assert_eq!(fase1[3]["reason"], fixed_text(3));

    // O pedido aparece na lista de aprovações e na notificação, e há um só evento.
    let stops = env.stop_requests().await;
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].session_id.as_str(), "lead-test");
    let shown = wait_file(&notified).await;
    assert!(shown.contains("parada por negações"), "{shown}");
    assert_eq!(env.events("agents.lead-test.denial_limit").await.len(), 1);

    env.decide(&stops[0].approval_id, true, "pode continuar")
        .await;
    assert!(env.pending().await.is_empty());
    fs::write(env.out.join("go"), "1").unwrap();
    let fase2: Value = serde_json::from_str(&wait_file(&env.out.join("fase2.json")).await).unwrap();
    assert!(is_allow(&fase2), "{fase2}");
    assert_eq!(env.messages("lead-test", "pode continuar").await.len(), 1);
    env.daemon.shutdown().await.unwrap();
}
