//! Testes de integração de `octryx projeto` (`status` e `vincular`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use octryx_core::project::{PROJECT_DIR, PROJECT_FILE, authorize_project, registry_path};
use serde_json::Value;
use tempfile::TempDir;

fn write_manifest(root: &Path, id: &str) {
    fs::create_dir_all(root.join(PROJECT_DIR)).unwrap();
    fs::write(root.join(PROJECT_FILE), format!("id = \"{id}\"\n")).unwrap();
}

fn octryx(dir: &Path, data_dir: &Path, args: &[&str], session_id: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_octryx"));
    cmd.arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .current_dir(dir)
        .env_remove("OCTRYX_SESSION_ID")
        .env_remove("OCTRYX_SESSION_TOKEN");
    if let Some(id) = session_id {
        cmd.env("OCTRYX_SESSION_ID", id);
    }
    cmd.output().expect("octryx deve executar")
}

#[test]
fn status_sem_manifesto_texto_e_json() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let data = tmp.path().join("data");
    fs::create_dir_all(&repo).unwrap();

    let txt = octryx(&repo, &data, &["projeto", "status"], None);
    assert!(
        txt.status.success(),
        "{}",
        String::from_utf8_lossy(&txt.stderr)
    );
    let stdout = String::from_utf8_lossy(&txt.stdout);
    assert!(stdout.contains("sem octryx/projeto.toml"), "{stdout}");
    assert!(stdout.contains("estado: ausente"), "{stdout}");

    let json_out = octryx(&repo, &data, &["projeto", "status", "--json"], None);
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let v: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert!(v["project_id"].is_null());
    assert_eq!(v["status"], "absent");
    assert_eq!(v["linked_dirs"], serde_json::json!([]));
    assert!(!registry_path(&data).exists());
}

#[test]
fn status_mostra_pasta_vinculada_segunda_pendente_e_worktree_gerenciado() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let repo1 = tmp.path().join("repo1");
    let repo2 = tmp.path().join("repo2");
    let wt = data.join("worktrees").join("sess-1");
    fs::create_dir_all(&repo1).unwrap();
    fs::create_dir_all(&repo2).unwrap();
    fs::create_dir_all(&wt).unwrap();
    write_manifest(&repo1, "proj-cli");
    write_manifest(&repo2, "proj-cli");
    write_manifest(&wt, "proj-cli");

    let canon1 = fs::canonicalize(&repo1).unwrap();

    // Antes do primeiro vínculo, status é não vinculado.
    let unbound = octryx(&repo1, &data, &["projeto", "status", "--json"], None);
    assert!(unbound.status.success());
    let v: Value = serde_json::from_slice(&unbound.stdout).unwrap();
    assert_eq!(v["project_id"], "proj-cli");
    assert_eq!(v["status"], "unbound");
    assert_eq!(v["linked_dirs"], serde_json::json!([]));
    assert!(!registry_path(&data).exists());

    // Autoriza a primeira pasta pelo registro local.
    authorize_project(&repo1, &data).unwrap().unwrap();

    // Texto e JSON para a pasta vinculada.
    let txt_linked = octryx(&repo1, &data, &["projeto", "status"], None);
    assert!(txt_linked.status.success());
    let s_linked = String::from_utf8_lossy(&txt_linked.stdout);
    assert!(s_linked.contains("projeto: proj-cli"), "{s_linked}");
    assert!(s_linked.contains("estado: vinculado"), "{s_linked}");
    assert!(
        s_linked.contains(&canon1.display().to_string()),
        "{s_linked}"
    );

    let json_linked = octryx(&repo1, &data, &["projeto", "status", "--json"], None);
    assert!(json_linked.status.success());
    let v_linked: Value = serde_json::from_slice(&json_linked.stdout).unwrap();
    assert_eq!(v_linked["project_id"], "proj-cli");
    assert_eq!(v_linked["status"], "linked");
    assert_eq!(v_linked["managed_worktree"], false);
    assert_eq!(
        v_linked["linked_dirs"],
        serde_json::json!([canon1.display().to_string()])
    );

    // Texto e JSON para a segunda pasta pendente.
    let txt_pending = octryx(&repo2, &data, &["projeto", "status"], None);
    assert!(txt_pending.status.success());
    let s_pending = String::from_utf8_lossy(&txt_pending.stdout);
    assert!(s_pending.contains("projeto: proj-cli"), "{s_pending}");
    assert!(
        s_pending.contains("estado: pendente de confirmação"),
        "{s_pending}"
    );
    assert!(
        s_pending.contains(&canon1.display().to_string()),
        "{s_pending}"
    );
    assert!(
        s_pending.contains("octryx projeto vincular --confirmar"),
        "{s_pending}"
    );

    let json_pending = octryx(&repo2, &data, &["projeto", "status", "--json"], None);
    assert!(json_pending.status.success());
    let v_pending: Value = serde_json::from_slice(&json_pending.stdout).unwrap();
    assert_eq!(v_pending["project_id"], "proj-cli");
    assert_eq!(v_pending["status"], "pending_confirmation");
    assert_eq!(
        v_pending["linked_dirs"],
        serde_json::json!([canon1.display().to_string()])
    );

    // Worktree gerenciado em <data_dir>/worktrees não conta como segunda pasta.
    let json_wt = octryx(&wt, &data, &["projeto", "status", "--json"], None);
    assert!(json_wt.status.success());
    let v_wt: Value = serde_json::from_slice(&json_wt.stdout).unwrap();
    assert_eq!(v_wt["project_id"], "proj-cli");
    assert_eq!(v_wt["status"], "managed_worktree");
    assert_eq!(v_wt["managed_worktree"], true);
    assert_eq!(
        v_wt["linked_dirs"],
        serde_json::json!([canon1.display().to_string()])
    );
}

#[test]
fn vincular_recusa_com_octryx_session_id_mesmo_com_confirmar_sem_alterar_registro() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let repo1 = tmp.path().join("repo1");
    let repo2 = tmp.path().join("repo2");
    fs::create_dir_all(&repo1).unwrap();
    fs::create_dir_all(&repo2).unwrap();
    write_manifest(&repo1, "proj-sec");
    write_manifest(&repo2, "proj-sec");

    // Caso 1: sem projects.json existente, deve recusar e não criar o arquivo.
    let out_new = octryx(
        &repo1,
        &data,
        &["projeto", "vincular", "--confirmar"],
        Some("sess-agente-1"),
    );
    assert!(
        !out_new.status.success(),
        "vincular deve falhar com OCTRYX_SESSION_ID definido"
    );
    let stderr_new = String::from_utf8_lossy(&out_new.stderr);
    assert!(
        stderr_new.contains("somente o humano"),
        "mensagem inesperada: {stderr_new}"
    );
    assert!(
        !registry_path(&data).exists(),
        "projects.json não pode ser criado quando recusado"
    );

    // Caso 2: segunda pasta pendente, deve recusar e manter projects.json intacto.
    authorize_project(&repo1, &data).unwrap().unwrap();
    let before = fs::read_to_string(registry_path(&data)).unwrap();

    let out_second = octryx(
        &repo2,
        &data,
        &["projeto", "vincular", "--confirmar"],
        Some("sess-agente-2"),
    );
    assert!(
        !out_second.status.success(),
        "vincular segunda pasta deve falhar com OCTRYX_SESSION_ID definido"
    );
    let stderr_second = String::from_utf8_lossy(&out_second.stderr);
    assert!(
        stderr_second.contains("somente o humano"),
        "mensagem inesperada: {stderr_second}"
    );
    let after = fs::read_to_string(registry_path(&data)).unwrap();
    assert_eq!(before, after, "projects.json não pode ser alterado");
}
