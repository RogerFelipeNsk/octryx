use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use octryx_core::api::{CleanApplyResult, CleanListResult};
use tempfile::TempDir;

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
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
        .args(["build", "--offline", "-p", "octryxd", "--bin", "octryxd"])
        .status()
        .expect("compilar octryxd");
    assert!(status.success(), "cargo build --bin octryxd falhou");
    sibling
}

fn run_octryx(
    data_dir: &Path,
    home: &Path,
    cwd: &Path,
    args: &[&str],
    stdin_data: Option<&str>,
) -> Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn octryx");
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(data.as_bytes()).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("timeout executando octryx {args:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn spawn_daemon(data_dir: &Path, home: &Path) -> ChildGuard {
    let child = Command::new(octryxd_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .env("HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("iniciar octryxd");
    let guard = ChildGuard { child: Some(child) };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let out = run_octryx(data_dir, home, data_dir, &["status"], None);
        if out.status.success() {
            return guard;
        }
        assert!(
            Instant::now() < deadline,
            "octryxd não ficou pronto: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Teste")
        .env("GIT_AUTHOR_EMAIL", "teste@example.com")
        .env("GIT_COMMITTER_NAME", "Teste")
        .env("GIT_COMMITTER_EMAIL", "teste@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} falhou: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_clean_lists_confirms_and_applies_without_deleting_branch() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "--quiet", "-m", "initial"]);

    let wt_ok = data_dir.join("worktrees/wt-ok");
    let wt_dirty = data_dir.join("worktrees/wt-dirty");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "octryx/wt-ok",
            wt_ok.to_str().unwrap(),
            "main",
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "octryx/wt-dirty",
            wt_dirty.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_dirty.join("nao-versionado.txt"), "manter\n").unwrap();

    // Sem sessão registrada, só o worktree antigo pode sair.
    for wt in [&wt_ok, &wt_dirty] {
        fs::File::options()
            .write(true)
            .open(wt.join(".git"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60))
            .unwrap();
    }
    fs::write(
        repo.join("octryx.toml"),
        "[notify]\ncommand = []\n\n[agents.breve]\ncommand = \"true\"\nadapter = \"pty-generic\"\n",
    )
    .unwrap();

    let mut daemon = spawn_daemon(&data_dir, &home);
    let lead = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["spawn", "breve", "--role", "lead"],
        None,
    );
    assert!(
        lead.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&lead.stderr)
    );

    // 1. Sem --apply, lista em JSON e não altera nada.
    let list_out = run_octryx(&data_dir, &home, &repo, &["--json", "clean"], None);
    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let list: CleanListResult = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list.entries.len(), 2);
    assert!(wt_ok.exists());
    assert!(wt_dirty.exists());

    // 2. Com --apply e resposta "n" no terminal, cancela sem remover.
    let cancel_out = run_octryx(&data_dir, &home, &repo, &["clean", "--apply"], Some("n\n"));
    assert!(
        cancel_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );
    assert!(wt_ok.exists());
    assert!(wt_dirty.exists());

    // 3. Com --apply --yes, remove só wt-ok e mantém wt-dirty e a branch octryx/wt-ok.
    let apply_out = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["--json", "clean", "--apply", "--yes"],
        None,
    );
    assert!(
        apply_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let applied: CleanApplyResult = serde_json::from_slice(&apply_out.stdout).unwrap();
    assert_eq!(applied.removed.len(), 1);
    assert_eq!(applied.removed[0].name, "wt-ok");
    assert!(!wt_ok.exists());
    assert!(wt_dirty.exists());

    let branch_out = Command::new("git")
        .args(["branch", "--list", "octryx/wt-ok"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&branch_out.stdout).contains("octryx/wt-ok"));

    // 4. Não existe flag --force.
    let force_out = run_octryx(&data_dir, &home, &repo, &["clean", "--force"], None);
    assert!(!force_out.status.success());

    daemon.terminate();
}

#[test]
fn cli_clean_dry_run_displays_categories_and_conflicts_with_apply() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    fs::create_dir_all(data_dir.join("sessions")).unwrap();
    fs::create_dir_all(data_dir.join("boards")).unwrap();
    fs::create_dir_all(data_dir.join("runs")).unwrap();
    fs::create_dir_all(data_dir.join("sandbox")).unwrap();
    fs::write(data_dir.join("sessions/s.log"), vec![1u8; 4096]).unwrap();
    fs::write(data_dir.join("boards/b.json"), vec![2u8; 4096]).unwrap();
    fs::write(data_dir.join("runs/r.json"), vec![3u8; 4096]).unwrap();
    fs::write(data_dir.join("sandbox/p.sb"), vec![4u8; 4096]).unwrap();
    fs::write(data_dir.join("octryxd.log"), vec![5u8; 4096]).unwrap();

    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "--quiet", "-m", "initial"]);

    let wt_ok = data_dir.join("worktrees/wt-ok");
    let wt_dirty = data_dir.join("worktrees/wt-dirty");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "octryx/wt-ok",
            wt_ok.to_str().unwrap(),
            "main",
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "octryx/wt-dirty",
            wt_dirty.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_dirty.join("pendente.txt"), "manter\n").unwrap();

    for wt in [&wt_ok, &wt_dirty] {
        fs::File::options()
            .write(true)
            .open(wt.join(".git"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60))
            .unwrap();
    }
    fs::write(
        repo.join("octryx.toml"),
        "[notify]\ncommand = []\n\n[agents.breve]\ncommand = \"true\"\nadapter = \"pty-generic\"\n",
    )
    .unwrap();

    let mut daemon = spawn_daemon(&data_dir, &home);
    let lead = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["spawn", "breve", "--role", "lead"],
        None,
    );
    assert!(
        lead.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&lead.stderr)
    );

    // 1. Texto com `clean --dry-run`.
    let text_out = run_octryx(&data_dir, &home, &repo, &["clean", "--dry-run"], None);
    assert!(
        text_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let text = String::from_utf8_lossy(&text_out.stdout);
    for expected in [
        "uso de disco em",
        "worktrees:",
        "sessions:",
        "database:",
        "boards:",
        "runs:",
        "sandbox:",
        "other:",
        "wt-ok",
        "wt-dirty",
        "liberado",
        "manter:",
        "simulação (dry-run): nenhum arquivo ou worktree foi removido.",
    ] {
        assert!(text.contains(expected), "faltou '{expected}' em:\n{text}");
    }
    assert!(wt_ok.exists() && wt_dirty.exists());

    // 2. JSON com `--json clean --dry-run`.
    let json_out = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["--json", "clean", "--dry-run"],
        None,
    );
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let list: CleanListResult = serde_json::from_slice(&json_out.stdout).unwrap();
    let names: Vec<&str> = list
        .categories
        .iter()
        .map(|c| c.category.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "worktrees",
            "sessions",
            "database",
            "boards",
            "runs",
            "sandbox",
            "other"
        ]
    );
    let sum: u64 = list.categories.iter().map(|c| c.bytes).sum();
    assert_eq!(list.data_dir_total_bytes, sum);
    assert!(list.data_dir_total_bytes > 0);
    assert!(
        list.entries
            .iter()
            .any(|e| e.name == "wt-ok" && e.removable)
    );
    assert!(
        list.entries
            .iter()
            .any(|e| e.name == "wt-dirty" && !e.removable)
    );
    assert!(wt_ok.exists() && wt_dirty.exists());

    // 3. Conflito entre `--dry-run` e `--apply` em qualquer ordem.
    let conflict_a = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["clean", "--dry-run", "--apply"],
        None,
    );
    assert!(!conflict_a.status.success());
    let conflict_b = run_octryx(
        &data_dir,
        &home,
        &repo,
        &["clean", "--apply", "--dry-run"],
        None,
    );
    assert!(!conflict_b.status.success());
    assert!(wt_ok.exists() && wt_dirty.exists());

    daemon.terminate();
}
