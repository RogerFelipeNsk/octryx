//! Testes de integração de `octryx workspace` (crates/octryx-cli/tests).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git deve executar");
    assert!(
        out.status.success(),
        "git {args:?} falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Cria um repo descartável com branch main e um commit vazio.
fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Teste"]);
    git(dir, &["config", "user.email", "teste@example.com"]);
    git(dir, &["commit", "--allow-empty", "-m", "inicial"]);
}

fn octryx(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_octryx"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("octryx deve executar")
}

fn list_json(dir: &Path) -> Value {
    let out = octryx(dir, &["workspace", "list", "--json"]);
    assert!(
        out.status.success(),
        "workspace list falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout deve ser JSON")
}

fn projects(v: &Value) -> &Vec<Value> {
    v["projects"].as_array().expect("projects deve ser array")
}

fn canon(p: impl AsRef<Path>) -> PathBuf {
    fs::canonicalize(p).unwrap()
}

#[test]
fn list_em_repo_git_retorna_projeto_com_campos() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    let v = list_json(&repo);
    let ps = projects(&v);
    assert_eq!(ps.len(), 1);
    let p = &ps[0];
    assert!(p["id"].is_string());
    assert_eq!(canon(p["path"].as_str().unwrap()), canon(&repo));
    assert!(p.get("base").is_some());
    assert!(p["depends_on"].is_array());
    assert!(v.get("selected").is_some());
}

#[test]
fn list_sem_git_com_filhos_a_e_b_nao_seleciona_nada() {
    let tmp = TempDir::new().unwrap();
    init_repo(&tmp.path().join("a"));
    init_repo(&tmp.path().join("b"));

    let v = list_json(tmp.path());
    let ps = projects(&v);
    let mut ids: Vec<&str> = ps.iter().map(|p| p["id"].as_str().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, ["a", "b"]);
    for p in ps {
        assert!(p["path"].is_string());
        assert!(p.get("base").is_some());
        assert!(p["depends_on"].is_array());
    }
    assert!(v["selected"].is_null());
}

#[test]
fn init_cria_manifesto_e_list_em_a_seleciona_a() {
    let tmp = TempDir::new().unwrap();
    init_repo(&tmp.path().join("a"));
    init_repo(&tmp.path().join("b"));
    assert!(!tmp.path().join(".git").exists());

    let out = octryx(tmp.path(), &["workspace", "init"]);
    assert!(
        out.status.success(),
        "init falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(tmp.path().join("octryx.workspace.toml").is_file());

    let v = list_json(&tmp.path().join("a"));
    assert_eq!(v["selected"], "a");
    assert_eq!(projects(&v).len(), 2);
}

#[test]
fn init_recusa_sobrescrever_manifesto_existente() {
    let tmp = TempDir::new().unwrap();
    init_repo(&tmp.path().join("a"));
    let manifest = tmp.path().join("octryx.workspace.toml");

    assert!(octryx(tmp.path(), &["workspace", "init"]).status.success());
    let antes = fs::read_to_string(&manifest).unwrap();

    let out = octryx(tmp.path(), &["workspace", "init"]);
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), antes);
}

#[test]
fn init_nao_sobrescreve_arquivo_preexistente() {
    let tmp = TempDir::new().unwrap();
    init_repo(&tmp.path().join("a"));
    let manifest = tmp.path().join("octryx.workspace.toml");
    fs::write(&manifest, "# meu manifesto\n").unwrap();

    let out = octryx(tmp.path(), &["workspace", "init"]);
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), "# meu manifesto\n");
}

#[test]
fn descobre_worktree_vinculada() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let wt = tmp.path().join("wt");
    git(
        &repo,
        &["worktree", "add", "-b", "feature", wt.to_str().unwrap()],
    );

    let v = list_json(&wt);
    let ps = projects(&v);
    assert_eq!(ps.len(), 1);
    assert_eq!(canon(ps[0]["path"].as_str().unwrap()), canon(&wt));
}

#[test]
fn raiz_git_prevalece_sobre_filhos() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    init_repo(&root);
    init_repo(&root.join("a"));
    init_repo(&root.join("b"));

    let v = list_json(&root);
    let ps = projects(&v);
    assert_eq!(ps.len(), 1);
    assert_eq!(canon(ps[0]["path"].as_str().unwrap()), canon(&root));
}

#[test]
fn sem_filhos_devolve_array_vazio() {
    let tmp = TempDir::new().unwrap();
    let v = list_json(tmp.path());
    assert_eq!(v["projects"], Value::Array(vec![]));
    assert!(v["selected"].is_null());
}

#[test]
fn invalid_manifest_never_falls_back_to_discovery() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo(&dir.join("a"));
    init_repo(&dir.join("b"));
    std::os::unix::fs::symlink(dir.join("a"), dir.join("alias")).unwrap();
    for (id, path, dep) in [
        ("a", "b", ""),
        ("A", "b", ""),
        ("b", "a", ""),
        ("b", "alias", ""),
        ("b", "../a", ""),
        ("b", "/tmp", ""),
        ("b", "missing", ""),
        ("b", "b", "a"),
        ("b", "b", "unknown"),
    ] {
        let deps = if dep.is_empty() {
            String::new()
        } else {
            format!("depends_on=['{dep}']")
        };
        fs::write(
            dir.join("octryx.workspace.toml"),
            format!(
                "
[[projects]]
id='a'
path='a'
base='main'
depends_on=['b']
[[projects]]
id='{id}'
path='{path}'
base='main'
{deps}"
            ),
        )
        .unwrap();
        assert!(
            !octryx(dir, &["workspace", "list"]).status.success(),
            "{id} {path} {dep}"
        );
    }
}

#[test]
fn explicit_selection_and_order() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_repo(&dir.join("a"));
    init_repo(&dir.join("b"));
    fs::write(
        dir.join("octryx.workspace.toml"),
        "
[[projects]]
id='web'
path='a'
base='main'
depends_on=['api']
[[projects]]
id='api'
path='b'
base='main'
",
    )
    .unwrap();
    assert_eq!(list_json(dir)["order"], serde_json::json!(["api", "web"]));
    assert_eq!(list_json(&dir.join("a"))["selected"], "web");
    assert!(
        !octryx(dir, &["workspace", "run", "unknown", "codex"])
            .status
            .success()
    );
    assert!(!octryx(dir, &["codex"]).status.success());
    assert!(!dir.join(".git").exists());
}

#[test]
fn subdirectories_and_external_worktrees_keep_the_workspace() {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().join("projects");
    let web = parent.join("web");
    init_repo(&web);
    init_repo(&parent.join("api"));
    assert!(octryx(&parent, &["workspace", "init"]).status.success());
    let linked = tmp.path().join("external");
    git(
        &web,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    );
    for dir in [&web, &linked] {
        let sub = dir.join("src/deep");
        fs::create_dir_all(&sub).unwrap();
        let value = list_json(&sub);
        assert_eq!(value["selected"], "web");
        assert_eq!(projects(&value).len(), 2);
    }
    fs::write(linked.join("octryx.workspace.toml"), "projects=[]").unwrap();
    assert!(!octryx(&linked, &["workspace", "list"]).status.success());
}

#[test]
fn separate_git_dir_is_not_silently_registered() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let path = dir.join("web");
    git(
        dir,
        &["init", "-b", "main", "--separate-git-dir=metadata", "web"],
    );
    let out = octryx(dir, &["workspace", "init"]);
    assert!(!out.status.success());
    assert!(!dir.join("octryx.workspace.toml").exists());
    assert!(path.join(".git").is_file());
}
