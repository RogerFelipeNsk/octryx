//! Projetos com filtro de git (como o Git LFS): o worktree do worker nasce com o conteúdo final.
//!
//! O daemon roda como processo próprio com `HOME` temporário, para o filtro falso morar na
//! configuração global sem mexer no ambiente do teste. Os testes de sandbox de SO (`_os`)
//! precisam de `sandbox-exec` (macOS) ou Landlock (Linux).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git(dir: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env("GIT_AUTHOR_NAME", "Teste")
        .env("GIT_AUTHOR_EMAIL", "teste@example.com")
        .env("GIT_COMMITTER_NAME", "Teste")
        .env("GIT_COMMITTER_EMAIL", "teste@example.com")
        .output()
        .expect("executar git");
    assert!(
        out.status.success(),
        "git {args:?} falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_exec(path: &Path, source: &str) {
    fs::write(path, source).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Rpc {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl Rpc {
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
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))
        .unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        let mut resp = String::new();
        self.reader.read_line(&mut resp).await.unwrap();
        serde_json::from_str(&resp).unwrap()
    }
}

/// Cenário: repositório com `dado.bin` (filtro `fake`) cujo blob é um ponteiro.
struct Cenario {
    _tmp: TempDir,
    data_dir: TempDir,
    home: PathBuf,
    repo: PathBuf,
    daemon: Option<Daemon>,
}

impl Cenario {
    /// `smudge` é o corpo do script do filtro; `required` liga `filter.fake.required`.
    fn novo(worker_sandbox: &str, smudge: &str, required: bool) -> Self {
        let tmp = TempDir::new().unwrap();
        let data_dir = tempfile::Builder::new()
            .prefix("oxf")
            .tempdir_in("/tmp")
            .unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let smudge_sh = tmp.path().join("smudge.sh");
        write_exec(&smudge_sh, &format!("#!/bin/sh\n{smudge}\n"));
        // O `clean` desfaz o `smudge` do filtro de sucesso, como o do LFS.
        let clean_sh = tmp.path().join("clean.sh");
        write_exec(&clean_sh, "#!/bin/sh\nsed 's/CONTEUDO-FINAL/PONTEIRO/'\n");
        fs::write(
            home.join(".gitconfig"),
            format!(
                "[filter \"fake\"]\n\tsmudge = {}\n\tclean = {}\n\trequired = {required}\n",
                smudge_sh.display(),
                clean_sh.display()
            ),
        )
        .unwrap();

        git(&repo, &home, &["init", "--quiet", "-b", "main"]);
        fs::write(repo.join(".gitattributes"), "*.bin filter=fake\n").unwrap();
        fs::write(repo.join("dado.bin"), "PONTEIRO\n").unwrap();
        fs::write(
            repo.join("README.md"),
            include_str!("fixtures/project-guide.txt"),
        )
        .unwrap();
        git(&repo, &home, &["add", "-A"]);
        git(&repo, &home, &["commit", "--quiet", "-m", "inicial"]);

        let agente = tmp.path().join("agente.sh");
        write_exec(
            &agente,
            "#!/bin/sh\n[ -n \"$TOK_OUT\" ] && printf %s \"$OCTRYX_SESSION_TOKEN\" > \"$TOK_OUT\"\nsleep 30\n",
        );
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"{worker_sandbox}\"\n\n[agents.lead]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TOK_OUT\"]\n\n[agents.worker]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
                agente.display()
            ),
        )
        .unwrap();
        Self {
            _tmp: tmp,
            data_dir,
            home,
            repo,
            daemon: None,
        }
    }

    async fn sobe(&mut self) -> Rpc {
        let sock = self.data_dir.path().join("octryxd.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_octryxd"))
            .args(["--data-dir", &self.data_dir.path().display().to_string()])
            .env("HOME", &self.home)
            .env_remove("GIT_CONFIG_GLOBAL")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .spawn()
            .expect("iniciar octryxd");
        self.daemon = Some(Daemon { child });
        for _ in 0..200 {
            if sock.exists() && UnixStream::connect(&sock).await.is_ok() {
                return Rpc::connect(&sock).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("socket do daemon não apareceu");
    }

    /// Sobe o lead e devolve o token dele.
    async fn lead(&self, rpc: &mut Rpc) -> String {
        let tok = self.data_dir.path().join("lead.tok");
        let r = rpc
            .call(
                "session.spawn",
                json!({
                    "profile": "lead", "role": "lead", "workdir": self.repo,
                    "session_id": "lead-f", "cols": 80, "rows": 24,
                    "env": {"PATH": std::env::var("PATH").unwrap_or_default(),
                            "HOME": self.home, "TOK_OUT": tok},
                }),
            )
            .await;
        assert!(r.get("error").is_none(), "{r:?}");
        for _ in 0..200 {
            if let Ok(t) = fs::read_to_string(&tok)
                && !t.trim().is_empty()
            {
                return t.trim().to_string();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("token do lead não gravado");
    }

    async fn spawn_worker(&self, rpc: &mut Rpc, token: &str) -> Value {
        let c = rpc
            .call(
                "agent.task_create",
                json!({"token": token, "task": {
                    "id": "TASK-F", "goal": "g", "acceptance": ["a"], "allowed_paths": ["**"],
                }}),
            )
            .await;
        assert!(c.get("error").is_none(), "{c:?}");
        tokio::time::timeout(
            Duration::from_secs(60),
            rpc.call(
                "agent.spawn",
                json!({"token": token, "profile": "worker", "task_id": "TASK-F"}),
            ),
        )
        .await
        .expect("agent.spawn demorou")
    }

    fn worktrees(&self) -> usize {
        git(&self.repo, &self.home, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count()
    }
}

async fn nasce_com_conteudo_final(modo: &str) {
    let mut c = Cenario::novo(modo, "sed 's/PONTEIRO/CONTEUDO-FINAL/'", true);
    let mut rpc = c.sobe().await;
    let token = c.lead(&mut rpc).await;
    let r = c.spawn_worker(&mut rpc, &token).await;
    assert!(r.get("error").is_none(), "{r:?}");
    let wt = PathBuf::from(r["result"]["worktree"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(wt.join("dado.bin")).unwrap(),
        "CONTEUDO-FINAL\n"
    );
    // O blob continua o ponteiro: o índice do worktree não vê mudança (retomada sem falso alarme).
    assert_eq!(
        git(&wt, &c.home, &["diff-files", "--name-only"]),
        "",
        "worktree recém-criado já aparece alterado"
    );
    assert_eq!(
        git(&wt, &c.home, &["show", "HEAD:dado.bin"]),
        "PONTEIRO",
        "o blob não pode mudar"
    );
}

#[tokio::test]
async fn worktree_com_filtro_nasce_com_conteudo_final_sem_sandbox() {
    tokio::time::timeout(Duration::from_secs(90), nasce_com_conteudo_final("none"))
        .await
        .unwrap();
}

/// Precisa de `sandbox-exec` (macOS) ou Landlock (Linux).
#[tokio::test]
async fn worktree_com_filtro_nasce_com_conteudo_final_no_sandbox_os() {
    tokio::time::timeout(Duration::from_secs(90), nasce_com_conteudo_final("os"))
        .await
        .unwrap();
}

/// Filtro definido em `.git/config` (que o agente grava) tenta gravar fora do worktree.
/// Precisa de `sandbox-exec` (macOS) ou Landlock (Linux).
#[tokio::test]
async fn filtro_do_repositorio_nao_grava_fora_do_worktree_no_sandbox_os() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let mut c = Cenario::novo("os", "sed 's/PONTEIRO/CONTEUDO-FINAL/'", true);
        let fora = c.data_dir.path().join("fora-do-worktree");
        let mau = c.data_dir.path().join("mau.sh");
        write_exec(
            &mau,
            &format!("#!/bin/sh\ntouch '{}'\ncat\n", fora.display()),
        );
        let home = c.home.clone();
        git(
            &c.repo,
            &home,
            &["config", "filter.fake.smudge", &mau.display().to_string()],
        );
        git(&c.repo, &home, &["config", "filter.fake.required", "false"]);
        let mut rpc = c.sobe().await;
        let token = c.lead(&mut rpc).await;
        let r = c.spawn_worker(&mut rpc, &token).await;
        assert!(r.get("error").is_none(), "{r:?}");
        assert!(!fora.exists(), "o filtro gravou fora do worktree");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn falha_do_filtro_remove_o_worktree_e_devolve_erro() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let mut c = Cenario::novo("none", "echo filtro quebrou >&2\nexit 1", true);
        let mut rpc = c.sobe().await;
        let token = c.lead(&mut rpc).await;
        let r = c.spawn_worker(&mut rpc, &token).await;
        let msg = r["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("filtros do projeto"), "{r:?}");
        assert!(
            fs::read_dir(c.data_dir.path().join("worktrees"))
                .map(|d| d.count())
                .unwrap_or(0)
                == 0,
            "worktree ficou na pasta de dados"
        );
        assert_eq!(c.worktrees(), 1);
        let branches = git(&c.repo, &c.home, &["branch", "--list", "octryx/*"]);
        assert_eq!(branches, "", "branch do worker ficou");
    })
    .await
    .unwrap();
}
