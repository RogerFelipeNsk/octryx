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

#[test]
fn permissions_preview_intersects_layers_and_requires_confirmation() {
    use std::io::Write;
    use std::process::Stdio;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let web = root.join("web");
    init_repo(&web);
    let api = root.join("api");
    init_repo(&api);
    fs::write(api.join("octryx.toml"), "workflow='entrega'").unwrap();
    fs::create_dir(web.join("src")).unwrap();
    fs::create_dir(web.join("src/ui")).unwrap();
    fs::write(web.join("octryx.toml"), "workflow='entrega'").unwrap();
    let global = root.join(".config/octryx/config.toml");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    let policy = include_str!("../../../docs/workflows.example.toml")
        .replace(
            "domains = []",
            "domains = ['api.example.org','cdn.example.org']",
        )
        .replace("read = []", "read = ['~/auth-a','~/auth-b']");
    fs::write(&global, &policy).unwrap();
    let manifest = root.join("octryx.workspace.toml");
    let raw = r#"# preserve
[access]
read=['src','docs']
write=['src']
checks=['unit']
domains=['api.example.org']
credentials=['~/auth-a','~/auth-c']
deny=['playbook.read']
[access.functions]
testes=['message']
[[projects]]
id='api'
path='api'
base='main'
[projects.access]
deny=['github.create_pr']
[[projects]]
id='web'
path='web'
base='main'
[projects.access]
read=['src/ui','tests']
credentials=['~/auth-a','~/auth-b','~/auth-c']
write=['src','tests']
domains=['api.example.org','untrusted.example.org']
deny=['github.push']
"#;
    fs::write(&manifest, raw).unwrap();
    let simulate = |role: &str, args: &[&str], answer: &str| -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_octryx"))
            .current_dir(root)
            .env("HOME", root)
            .env_remove("OCTRYX_SESSION_TOKEN")
            .env_remove("OCTRYX_SESSION_ID")
            .env_remove("CODEX_SANDBOX")
            .args(["workspace", "permissions", "web", role, "--json"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answer.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let write = |path: &str| {
        simulate(
            "implementacao",
            &[
                "--action",
                "contract.write",
                "--path",
                path,
                "--task-path",
                "src/ui/**",
            ],
            "",
        )
    };
    let managed = octryx_core::workspace::Workspace::configured(&api)
        .unwrap()
        .unwrap();
    let cfg = managed.policy(root).unwrap().0;
    assert!(cfg.sandbox.strict.read.is_empty() && cfg.sandbox.strict.domains.is_empty());
    assert!(!cfg.function("testes").unwrap().permits("message"));
    assert!(
        !cfg.function("coordenador")
            .unwrap()
            .permits("playbook.read")
    );
    let result = write("src/ui/new.rs");
    assert_eq!(result["allowed"], true);
    assert_eq!(
        result["effective"]["credentials"],
        serde_json::json!(["~/auth-a"])
    );
    assert_eq!(result["effective"]["read"], serde_json::json!(["src/ui"]));
    assert_eq!(result["effective"]["write"], serde_json::json!(["src/ui"]));
    assert_eq!(
        simulate(
            "implementacao",
            &["--action", "contract.write", "--path", "src/private"],
            ""
        )["allowed"],
        false
    );
    assert_eq!(
        result["effective"]["domains"],
        serde_json::json!(["api.example.org"])
    );
    assert!(!result["sources"].as_object().unwrap().is_empty());
    std::os::unix::fs::symlink(root, web.join("src/ui/link")).unwrap();
    fs::hard_link(&manifest, web.join("src/ui/hard")).unwrap();
    for path in [
        "tests/a",
        "src/a",
        "src/ui/../a",
        "src/ui/link/x",
        "src/ui/hard",
        "src/ui/.env",
    ] {
        assert_eq!(write(path)["allowed"], false, "{path}");
    }
    fs::remove_file(web.join("src/ui/hard")).unwrap();
    assert_eq!(
        simulate(
            "implementacao",
            &[
                "--action",
                "contract.write",
                "--path",
                "src/ui/a",
                "--task-path",
                "tests/**"
            ],
            ""
        )["allowed"],
        false
    );
    assert_eq!(
        simulate("testes", &[], "")["effective"]["checks"],
        serde_json::json!(["unit"])
    );
    assert_eq!(
        simulate("gitflow", &["--action", "github.push"], "")["allowed"],
        false
    );
    assert_eq!(
        simulate("gitflow", &["--action", "github.create_pr"], "")["requires_approval"],
        true
    );
    assert_eq!(
        simulate("coordenador", &["--delegate-only"], "")["effective"]["allow"],
        serde_json::json!(["task.create", "agent.delegate", "status"])
    );
    let args = [
        "--deny",
        "contract.write",
        "--action",
        "contract.write",
        "--apply",
    ];
    assert_eq!(simulate("implementacao", &args[..4], "")["allowed"], false);
    simulate("implementacao", &args, "n\n");
    assert_eq!(fs::read_to_string(&manifest).unwrap(), raw);
    simulate("implementacao", &args, "s\n");
    assert_eq!(write("src/ui/new.rs")["allowed"], false);
    assert!(
        fs::read_to_string(manifest)
            .unwrap()
            .starts_with("# preserve")
    );
    assert_eq!(fs::read_to_string(global).unwrap(), policy);
    let updated = octryx_core::workspace::Workspace::configured(&api)
        .unwrap()
        .unwrap();
    assert_eq!(managed.current().unwrap(), updated.current().unwrap());
}

#[test]
fn rejects_delegation_outside_workflow_even_for_global_function() {
    let example = include_str!("../../../docs/workflows.example.toml");
    let bad = example.replace("roles = [\"implementacao\", ", "roles = [");
    let tmp = TempDir::new().unwrap();
    let error = octryx_core::OctryxConfig::preview(
        tmp.path(),
        tmp.path(),
        Some(&bad),
        Some("workflow='entrega'"),
    )
    .unwrap_err();
    assert!(error.contains("delegation"), "{error}");
}
