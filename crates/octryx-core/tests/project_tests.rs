//! Testes de `octryx_core::project` (`octryx/projeto.toml`, `projects.json` e worktrees).

use std::fs;
use std::path::{Path, PathBuf};

use octryx_core::project::{
    BindOutcome, BindingStatus, MAX_MANIFEST_BYTES, PROJECT_DIR, PROJECT_FILE, ProjectError,
    ProjectRegistry, authorize_project, bind_project_confirmed, is_managed_worktree,
    read_project_id, read_project_manifest, registry_path, resolve_project, validate_project_id,
};
use ulid::Ulid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "octryx-project-test-{}-{}",
            std::process::id(),
            Ulid::generate()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_manifest(root: &Path, content: &str) {
    let dir = root.join(PROJECT_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(root.join(PROJECT_FILE), content).unwrap();
}

#[test]
fn ausente_retorna_none() {
    let tmp = TempDir::new().unwrap();
    assert!(read_project_manifest(tmp.path()).unwrap().is_none());
    assert!(read_project_id(tmp.path()).unwrap().is_none());

    // Pasta octryx vazia também retorna None.
    fs::create_dir(tmp.path().join(PROJECT_DIR)).unwrap();
    assert!(read_project_manifest(tmp.path()).unwrap().is_none());
}

#[test]
fn le_manifesto_valido_e_valida_id() {
    let tmp = TempDir::new().unwrap();
    write_manifest(tmp.path(), "id = \"octryx-450246a6d620\"\n");
    let manifest = read_project_manifest(tmp.path()).unwrap().unwrap();
    assert_eq!(manifest.id, "octryx-450246a6d620");
    assert_eq!(
        read_project_id(tmp.path()).unwrap().as_deref(),
        Some("octryx-450246a6d620")
    );

    let max_ok = format!("a{}", "b".repeat(63));
    assert!(validate_project_id("A").is_ok());
    assert!(validate_project_id("0_a-Z").is_ok());
    assert!(validate_project_id(&max_ok).is_ok());

    for invalid in [
        "",
        "-inicio",
        "_inicio",
        "com espaco",
        "com.ponto",
        "com/barra",
        "acentuação",
        &format!("a{}", "b".repeat(64)),
    ] {
        assert!(
            matches!(
                validate_project_id(invalid),
                Err(ProjectError::InvalidId(_))
            ),
            "deveria rejeitar {invalid:?}"
        );
    }
}

#[test]
fn rejeita_campos_desconhecidos_toml_invalido_e_tamanho_excessivo() {
    let tmp = TempDir::new().unwrap();

    write_manifest(tmp.path(), "id = \"proj-1\"\nextra = true\n");
    assert!(matches!(
        read_project_manifest(tmp.path()),
        Err(ProjectError::InvalidManifest { .. })
    ));

    write_manifest(tmp.path(), "id = [invalido\n");
    assert!(matches!(
        read_project_manifest(tmp.path()),
        Err(ProjectError::InvalidManifest { .. })
    ));

    write_manifest(tmp.path(), "id = \"-invalido\"\n");
    assert!(matches!(
        read_project_manifest(tmp.path()),
        Err(ProjectError::InvalidId(_))
    ));

    let oversized = format!(
        "id = \"proj-1\"\n# {}\n",
        "x".repeat(MAX_MANIFEST_BYTES as usize)
    );
    write_manifest(tmp.path(), &oversized);
    assert!(matches!(
        read_project_manifest(tmp.path()),
        Err(ProjectError::ManifestTooLarge { .. })
    ));
}

#[cfg(unix)]
#[test]
fn rejeita_symlinks_em_octryx_e_projeto_toml() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let real_dir = tmp.path().join("real");
    fs::create_dir(&real_dir).unwrap();
    fs::write(real_dir.join("projeto.toml"), "id = \"proj-1\"\n").unwrap();

    let repo_dir_link = tmp.path().join("repo-dir-link");
    fs::create_dir(&repo_dir_link).unwrap();
    symlink(&real_dir, repo_dir_link.join(PROJECT_DIR)).unwrap();
    assert!(matches!(
        read_project_manifest(&repo_dir_link),
        Err(ProjectError::Symlink(_))
    ));

    let repo_file_link = tmp.path().join("repo-file-link");
    fs::create_dir_all(repo_file_link.join(PROJECT_DIR)).unwrap();
    symlink(
        real_dir.join("projeto.toml"),
        repo_file_link.join(PROJECT_FILE),
    )
    .unwrap();
    assert!(matches!(
        read_project_manifest(&repo_file_link),
        Err(ProjectError::Symlink(_))
    ));

    // Também rejeita symlink quebrado em octryx.
    let repo_broken = tmp.path().join("repo-broken");
    fs::create_dir(&repo_broken).unwrap();
    symlink(
        tmp.path().join("inexistente"),
        repo_broken.join(PROJECT_DIR),
    )
    .unwrap();
    assert!(matches!(
        read_project_manifest(&repo_broken),
        Err(ProjectError::Symlink(_))
    ));
}

#[test]
fn registro_autoriza_primeira_recusa_segunda_e_libera_apos_confirmacao() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let repo1 = tmp.path().join("repo1");
    let repo2 = tmp.path().join("repo2");
    fs::create_dir_all(&repo1).unwrap();
    fs::create_dir_all(&repo2).unwrap();
    write_manifest(&repo1, "id = \"meu-proj\"\n");
    write_manifest(&repo2, "id = \"meu-proj\"\n");

    let canon1 = fs::canonicalize(&repo1).unwrap();
    let canon2 = fs::canonicalize(&repo2).unwrap();

    // Antes de gravar, status é Unbound.
    let st = resolve_project(&repo1, &data).unwrap().unwrap();
    assert_eq!(st.status, BindingStatus::Unbound);
    assert!(st.linked_dirs.is_empty());
    assert!(!registry_path(&data).exists());

    // Primeira pasta é autorizada automaticamente.
    let first = authorize_project(&repo1, &data).unwrap().unwrap();
    assert_eq!(first.id, "meu-proj");
    assert_eq!(first.status, BindingStatus::Linked);
    assert_eq!(first.linked_dirs, vec![canon1.clone()]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(registry_path(&data))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "projects.json deve ter permissão 0o600");
    }

    // Repetir a mesma pasta segue Linked.
    let again = authorize_project(&repo1, &data).unwrap().unwrap();
    assert_eq!(again.status, BindingStatus::Linked);

    // Segunda pasta distinta NÃO é vinculada automaticamente.
    let err = authorize_project(&repo2, &data).unwrap_err();
    match err {
        ProjectError::PathNotLinked {
            project_id,
            workdir,
            linked_dirs,
        } => {
            assert_eq!(project_id, "meu-proj");
            assert_eq!(workdir, canon2);
            assert_eq!(linked_dirs, vec![canon1.clone()]);
        }
        other => panic!("esperava PathNotLinked, recebeu {other:?}"),
    }

    // Status da segunda pasta é PendingConfirmation e projects.json não mudou.
    let pending = resolve_project(&repo2, &data).unwrap().unwrap();
    assert_eq!(
        pending.status,
        BindingStatus::PendingConfirmation {
            linked_dirs: vec![canon1.clone()]
        }
    );
    let reg = ProjectRegistry::load(&data).unwrap();
    assert_eq!(reg.linked_dirs("meu-proj"), std::slice::from_ref(&canon1));

    // Após confirmação humana explícita, ambas ficam autorizadas e ordenadas.
    let bound = bind_project_confirmed(&repo2, &data).unwrap();
    assert_eq!(bound.status, BindingStatus::Linked);
    let mut expected = vec![canon1.clone(), canon2.clone()];
    expected.sort();
    assert_eq!(bound.linked_dirs, expected);

    // Ambas resolvem como Linked.
    assert_eq!(
        authorize_project(&repo1, &data).unwrap().unwrap().status,
        BindingStatus::Linked
    );
    assert_eq!(
        authorize_project(&repo2, &data).unwrap().unwrap().status,
        BindingStatus::Linked
    );

    // Verifica que o arquivo JSON não deixou temporários para trás.
    let entries: Vec<String> = fs::read_dir(&data)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["projects.json"]);
}

#[test]
fn worktree_gerenciado_nao_conta_como_segunda_pasta() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let repo = tmp.path().join("repo");
    let wt = data.join("worktrees").join("sess-123");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&wt).unwrap();
    write_manifest(&repo, "id = \"proj-wt\"\n");
    write_manifest(&wt, "id = \"proj-wt\"\n");

    let canon_repo = fs::canonicalize(&repo).unwrap();
    authorize_project(&repo, &data).unwrap().unwrap();

    assert!(is_managed_worktree(&wt, &data));
    assert!(!is_managed_worktree(&data.join("worktrees"), &data));
    assert!(!is_managed_worktree(&repo, &data));
    assert!(!is_managed_worktree(
        &data.join("worktrees").join("..").join("other"),
        &data
    ));

    // Autorizar/checar dentro do worktree gerenciado NÃO gera conflito e NÃO grava o worktree.
    let res = authorize_project(&wt, &data).unwrap().unwrap();
    assert!(res.managed_worktree);
    assert_eq!(res.status, BindingStatus::ManagedWorktree);
    assert_eq!(res.linked_dirs, vec![canon_repo.clone()]);

    let reg = ProjectRegistry::load(&data).unwrap();
    assert_eq!(
        reg.linked_dirs("proj-wt"),
        std::slice::from_ref(&canon_repo)
    );

    let mut mem = reg.clone();
    assert_eq!(
        mem.authorize_or_check("proj-wt", &wt, &data).unwrap(),
        BindOutcome::ManagedWorktree
    );
    assert_eq!(mem.linked_dirs("proj-wt"), &[canon_repo]);

    // Vincular explicitamente um worktree gerenciado é recusado.
    assert!(matches!(
        bind_project_confirmed(&wt, &data),
        Err(ProjectError::ManagedWorktree { .. })
    ));
}

#[cfg(unix)]
#[test]
fn registro_rejeita_symlinks_em_data_dir_e_projects_json() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let real_data = tmp.path().join("real-data");
    fs::create_dir(&real_data).unwrap();
    fs::write(real_data.join("projects.json"), "{}\n").unwrap();

    let data_link = tmp.path().join("data-link");
    symlink(&real_data, &data_link).unwrap();
    assert!(matches!(
        ProjectRegistry::load(&data_link),
        Err(ProjectError::Symlink(_))
    ));
    assert!(matches!(
        ProjectRegistry::default().save(&data_link),
        Err(ProjectError::Symlink(_))
    ));

    let data_with_file_link = tmp.path().join("data-file-link");
    fs::create_dir(&data_with_file_link).unwrap();
    symlink(
        real_data.join("projects.json"),
        data_with_file_link.join("projects.json"),
    )
    .unwrap();
    assert!(matches!(
        ProjectRegistry::load(&data_with_file_link),
        Err(ProjectError::Symlink(_))
    ));
    assert!(matches!(
        ProjectRegistry::default().save(&data_with_file_link),
        Err(ProjectError::Symlink(_))
    ));

    // Também ignora `worktrees` se for symlink.
    let wt_link_data = tmp.path().join("wt-link-data");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&wt_link_data).unwrap();
    fs::create_dir_all(outside.join("sess-1")).unwrap();
    symlink(&outside, wt_link_data.join("worktrees")).unwrap();
    assert!(!is_managed_worktree(&outside.join("sess-1"), &wt_link_data));
}

#[test]
fn registro_rejeita_json_invalido_e_so_aceita_id_valido() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(registry_path(&data), "{nao-json").unwrap();
    assert!(matches!(
        ProjectRegistry::load(&data),
        Err(ProjectError::InvalidRegistry { .. })
    ));

    fs::write(registry_path(&data), r#"{"-ruim":["/tmp/a"]}"#).unwrap();
    assert!(matches!(
        ProjectRegistry::load(&data),
        Err(ProjectError::InvalidId(_))
    ));
}
