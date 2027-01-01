//! Checkpoint automático antes de comando permitido que apaga algo no projeto (`refs/octryx/undo`).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::Event;
use octryx_core::api::{
    AgentUndoCheckpointPayload, ApprovalDecideParams, ApprovalListResult, HookAction,
    HookReportResult, METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_HOOK_REPORT,
    METHOD_SESSION_SPAWN,
};
use octryxd::{DaemonConfig, DaemonHandle, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(sock: &Path) -> Self {
        let stream = UnixStream::connect(sock).await.unwrap();
        let (r, w) = stream.into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        let mut resp = String::new();
        self.reader.read_line(&mut resp).await.unwrap();
        serde_json::from_str(&resp).unwrap()
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Repositório com `src/lib.rs` versionado e `src/novo.txt` não versionado.
fn repo_com_codigo(dir: &Path) {
    git(dir, &["init", "--quiet", "-b", "main"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", "base"]);
    fs::write(dir.join("src/novo.txt"), "conteudo nao versionado\n").unwrap();
}

fn escrever_config(workdir: &Path, extra_policy: &str) {
    let script = workdir.join("fake_agent.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
for _ in sys.stdin:
    pass
time.sleep(10)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[notify]
command = []

[policy]
worker_sandbox = "none"
{extra_policy}

[agents.claude]
command = "{cmd}"
adapter = "claude-code"
env_allow = ["PATH", "TOK_OUT"]
"#,
            cmd = script.display()
        ),
    )
    .unwrap();
}

struct Ambiente {
    _data: TempDir,
    out: TempDir,
    daemon: DaemonHandle,
    rpc: RpcClient,
}

async fn subir() -> Ambiente {
    let data = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let rpc = RpcClient::connect(daemon.socket_path()).await;
    Ambiente {
        _data: data,
        out,
        daemon,
        rpc,
    }
}

impl Ambiente {
    /// Sobe um worker com agente falso e devolve o token da sessão.
    async fn worker(&mut self, session_id: &str, workdir: &Path) -> String {
        let tok_out = self.out.path().join(format!("tok-{session_id}.txt"));
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
        env.insert("TOK_OUT".to_string(), tok_out.display().to_string());
        let resp = self
            .rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude", "role": "worker", "workdir": workdir,
                    "session_id": session_id, "env": env, "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(resp.get("error").is_none(), "{resp:?}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(t) = fs::read_to_string(&tok_out)
                && !t.is_empty()
            {
                return t;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "token não foi gravado"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn hook_params(token: &str, workdir: &Path, command: &str) -> Value {
        serde_json::json!({
            "token": token,
            "harness": "claude-code",
            "event": "PreToolUse",
            "payload": {
                "session_id": "s", "cwd": workdir, "hook_event_name": "PreToolUse",
                "tool_name": "Bash", "tool_input": { "command": command },
            }
        })
    }

    /// Envia o hook e devolve a decisão final.
    async fn hook(&mut self, token: &str, workdir: &Path, command: &str) -> HookAction {
        let resp = self
            .rpc
            .call(
                METHOD_HOOK_REPORT,
                Self::hook_params(token, workdir, command),
            )
            .await;
        let r: HookReportResult = serde_json::from_value(resp["result"].clone()).unwrap();
        r.decision.expect("decisão").action
    }

    /// Envia um hook que cai em aprovação humana e a decide.
    async fn hook_com_aprovacao(
        &mut self,
        token: &str,
        workdir: &Path,
        command: &str,
        approve: bool,
    ) -> HookAction {
        let sock = self.daemon.socket_path().to_path_buf();
        let params = Self::hook_params(token, workdir, command);
        let task = tokio::spawn(async move {
            let mut c = RpcClient::connect(&sock).await;
            c.call(METHOD_HOOK_REPORT, params).await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let approval_id = loop {
            let list: ApprovalListResult = serde_json::from_value(
                self.rpc
                    .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                    .await["result"]
                    .clone(),
            )
            .unwrap();
            if let Some(req) = list.pending.first() {
                break req.approval_id.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "sem aprovação pendente"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let decide = self
            .rpc
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    expected_late: None,
                    approval_id,
                    approve,
                    note: None,
                })
                .unwrap(),
            )
            .await;
        assert!(decide.get("error").is_none(), "{decide:?}");
        let resp = task.await.unwrap();
        let r: HookReportResult = serde_json::from_value(resp["result"].clone()).unwrap();
        r.decision.expect("decisão").action
    }

    async fn eventos_undo(&mut self, session_id: &str) -> Vec<AgentUndoCheckpointPayload> {
        let evs: Vec<Event> = serde_json::from_value(
            self.rpc
                .call(
                    "events.list",
                    serde_json::json!({
                        "filter": format!("agents.{session_id}.undo_checkpoint"), "limit": 100
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        evs.into_iter()
            .map(|e| serde_json::from_value(e.payload).unwrap())
            .collect()
    }
}

fn refs_undo(repo: &Path, session_id: &str) -> Vec<String> {
    git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/octryx/undo/{session_id}/"),
        ],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

#[tokio::test]
async fn rm_rf_permitido_gera_ponto_com_nao_versionado_sem_tocar_indice_nem_branch() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    repo_com_codigo(repo);
    escrever_config(repo, "");
    let mut amb = subir().await;
    let token = amb.worker("sess-undo-a", repo).await;

    let head = git(repo, &["rev-parse", "HEAD"]);
    let indice = git(repo, &["ls-files", "--stage"]);
    let status = git(repo, &["status", "--porcelain", "-uall"]);

    // `ls` não apaga nada: sem ponto.
    assert_eq!(amb.hook(&token, repo, "ls -la").await, HookAction::Allow);
    assert!(refs_undo(repo, "sess-undo-a").is_empty());

    // O token no comando não pode ir parar na mensagem do commit nem no evento.
    let comando = format!("rm -rf src # {token}");
    assert_eq!(amb.hook(&token, repo, &comando).await, HookAction::Allow);
    let refs = refs_undo(repo, "sess-undo-a");
    assert_eq!(refs, vec!["refs/octryx/undo/sess-undo-a/1".to_string()]);
    let ponto = &refs[0];
    assert_eq!(
        git(repo, &["show", &format!("{ponto}:src/novo.txt")]),
        "conteudo nao versionado"
    );
    assert_eq!(
        git(repo, &["show", &format!("{ponto}:src/lib.rs")]),
        "pub fn a() {}"
    );
    let mensagem = git(repo, &["log", "-1", "--format=%B", ponto]);
    assert!(mensagem.contains("rm -rf src"), "{mensagem}");
    assert!(!mensagem.contains(&token), "token vazou: {mensagem}");

    let eventos = amb.eventos_undo("sess-undo-a").await;
    assert_eq!(eventos.len(), 1);
    assert_eq!(&eventos[0].ref_name, ponto);
    assert!(eventos[0].command.starts_with("rm -rf src"));
    assert!(!eventos[0].command.contains(&token));

    // Árvore igual à do último ponto: não duplica.
    assert_eq!(
        amb.hook(&token, repo, "rm -rf src").await,
        HookAction::Allow
    );
    assert_eq!(refs_undo(repo, "sess-undo-a").len(), 1);
    assert_eq!(amb.eventos_undo("sess-undo-a").await.len(), 1);

    // Índice, branch e working tree seguem como estavam.
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(repo, &["ls-files", "--stage"]), indice);
    assert_eq!(git(repo, &["status", "--porcelain", "-uall"]), status);
    assert!(repo.join("src/novo.txt").exists());
}

#[tokio::test]
async fn comando_negado_ou_recusado_nao_gera_ponto_e_aprovado_gera() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    repo_com_codigo(repo);
    escrever_config(repo, "");
    let mut amb = subir().await;
    let token = amb.worker("sess-undo-b", repo).await;

    // Negado pela política (deny padrão em `rm -rf ~`): nada de ponto.
    assert_eq!(amb.hook(&token, repo, "rm -rf ~").await, HookAction::Deny);
    assert_eq!(
        amb.hook(&token, repo, "git reset --hard").await,
        HookAction::Deny
    );
    // Recusado pelo humano.
    fs::write(repo.join("src/outro.txt"), "x\n").unwrap();
    assert_eq!(
        amb.hook_com_aprovacao(&token, repo, "git restore src", false)
            .await,
        HookAction::Deny
    );
    assert!(refs_undo(repo, "sess-undo-b").is_empty());
    assert!(amb.eventos_undo("sess-undo-b").await.is_empty());

    // Três negativas param a sessão. Retomá-la não aprova o comando
    // nem cria um ponto de retorno por conta própria.
    let list: ApprovalListResult = serde_json::from_value(
        amb.rpc
            .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(list.pending.len(), 1);
    let stop = &list.pending[0];
    assert_eq!(stop.tool, "octryx:denial_limit");
    let resumed = amb
        .rpc
        .call(
            METHOD_APPROVAL_DECIDE,
            serde_json::json!({"approval_id": stop.approval_id, "approve": true}),
        )
        .await;
    assert!(resumed.get("error").is_none(), "{resumed:?}");
    assert!(refs_undo(repo, "sess-undo-b").is_empty());
    assert!(amb.eventos_undo("sess-undo-b").await.is_empty());

    // Aprovado pelo humano: ponto antes de responder ao hook.
    assert_eq!(
        amb.hook_com_aprovacao(&token, repo, "git restore src", true)
            .await,
        HookAction::Allow
    );
    let refs = refs_undo(repo, "sess-undo-b");
    assert_eq!(refs.len(), 1);
    assert_eq!(
        git(repo, &["show", &format!("{}:src/outro.txt", refs[0])]),
        "x"
    );
}

#[tokio::test]
async fn guarda_no_maximo_20_pontos_por_sessao_apagando_os_mais_antigos() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    repo_com_codigo(repo);
    escrever_config(repo, "");
    let mut amb = subir().await;
    let token = amb.worker("sess-undo-c", repo).await;

    for i in 1..=25 {
        fs::write(repo.join("src/novo.txt"), format!("versao {i}\n")).unwrap();
        assert_eq!(
            amb.hook(&token, repo, "rm -rf src").await,
            HookAction::Allow
        );
    }
    let mut numeros: Vec<u32> = refs_undo(repo, "sess-undo-c")
        .iter()
        .map(|r| r.rsplit('/').next().unwrap().parse().unwrap())
        .collect();
    numeros.sort_unstable();
    assert_eq!(numeros, (6..=25).collect::<Vec<u32>>());
    // O mais antigo que sobrou guarda a versão 6; o mais novo, a 25.
    assert_eq!(
        git(
            repo,
            &["show", "refs/octryx/undo/sess-undo-c/6:src/novo.txt"]
        ),
        "versao 6"
    );
    assert_eq!(
        git(
            repo,
            &["show", "refs/octryx/undo/sess-undo-c/25:src/novo.txt"]
        ),
        "versao 25"
    );
}

#[tokio::test]
async fn pasta_sem_git_nao_atrapalha_e_chave_desligada_nao_gera() {
    // Sem git: o comando segue permitido e nada quebra.
    let sem_git = TempDir::new().unwrap();
    fs::create_dir_all(sem_git.path().join("src")).unwrap();
    fs::write(sem_git.path().join("src/a.txt"), "a\n").unwrap();
    escrever_config(sem_git.path(), "");
    let mut amb = subir().await;
    let token = amb.worker("sess-undo-d", sem_git.path()).await;
    assert_eq!(
        amb.hook(&token, sem_git.path(), "rm -rf src").await,
        HookAction::Allow
    );
    assert!(amb.eventos_undo("sess-undo-d").await.is_empty());

    // Chave desligada: com git e comando permitido, ainda assim sem ponto.
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    repo_com_codigo(repo);
    escrever_config(repo, "undo_checkpoints = false");
    let token = amb.worker("sess-undo-e", repo).await;
    assert_eq!(
        amb.hook(&token, repo, "rm -rf src").await,
        HookAction::Allow
    );
    assert!(refs_undo(repo, "sess-undo-e").is_empty());
    assert!(amb.eventos_undo("sess-undo-e").await.is_empty());
}
