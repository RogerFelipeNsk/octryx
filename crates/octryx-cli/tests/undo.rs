//! `octryx undo` em repositórios temporários, sem daemon.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

fn git(dir: &Path, args: &[&str]) -> String {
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
        "git {args:?} falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn undo(home: &Path, cwd: &Path, args: &[&str], session_env: bool) -> Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.args(["undo"])
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("OCTRYX_DATA_DIR", home.join("data-inexistente"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("OCTRYX_SESSION_TOKEN");
    if session_env {
        cmd.env("OCTRYX_SESSION_TOKEN", "token-de-teste");
    }
    cmd.output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

struct Fixture {
    home: TempDir,
    repo: TempDir,
}

fn fixture() -> Fixture {
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    let d = repo.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(d.join("tracked.txt"), "versionado\n").unwrap();
    fs::write(d.join(".gitignore"), "ignorado.log\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "inicial"]);
    Fixture { home, repo }
}

/// Cria `refs/octryx/undo/<sessão>/<n>` com o estado atual, como o daemon faz.
fn checkpoint(dir: &Path, session: &str, n: u32, command: &str) {
    // Índice fora do worktree: em worktree vinculado `.git` é um arquivo.
    let idx_dir = TempDir::new().unwrap();
    let idx = idx_dir.path().join("idx");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_INDEX_FILE", &idx)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Octryx")
            .env("GIT_AUTHOR_EMAIL", "octryx@example.com")
            .env("GIT_COMMITTER_NAME", "Octryx")
            .env("GIT_COMMITTER_EMAIL", "octryx@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["add", "-A"]);
    let tree = run(&["write-tree"]);
    let origem = fs::canonicalize(dir).unwrap();
    let msg = format!(
        "octryx undo {session} #{n}: {command}\n\nOctryx-Worktree: {}",
        origem.display()
    );
    let sha = run(&["commit-tree", &tree, "-p", "HEAD", "-m", &msg]);
    git(
        dir,
        &[
            "update-ref",
            &format!("refs/octryx/undo/{session}/{n}"),
            &sha,
        ],
    );
}

fn refs(dir: &Path) -> Vec<String> {
    git(
        dir,
        &["for-each-ref", "--format=%(refname)", "refs/octryx/undo/"],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

#[test]
fn lista_do_mais_novo_ao_mais_antigo_com_json() {
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "sess-a", 1, "rm -rf antigo");
    fs::write(d.join("novo.txt"), "x").unwrap();
    checkpoint(d, "sess-a", 2, "rm tracked.txt");
    fs::remove_file(d.join("tracked.txt")).unwrap();

    let out = undo(f.home.path(), d, &[], false);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let l2 = text.find("sess-a/2").expect("ponto 2");
    let l1 = text.find("sess-a/1").expect("ponto 1");
    assert!(l2 < l1, "mais novo primeiro: {text}");
    assert!(text.contains("rm tracked.txt"));

    let out = undo(f.home.path(), d, &["--json"], false);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["session"], "sess-a");
    assert_eq!(arr[0]["n"], 2);
    assert_eq!(arr[0]["command"], "rm tracked.txt");
    assert_eq!(arr[0]["files"], 1);
    assert_eq!(arr[1]["files"], 1);
    assert!(arr[0]["time"].as_i64().unwrap() > 0);
}

#[test]
fn previa_nao_altera_nada() {
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "s1", 1, "rm tracked.txt");
    fs::remove_file(d.join("tracked.txt")).unwrap();
    let antes = refs(d);

    let out = undo(f.home.path(), d, &["s1/1"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("tracked.txt"));
    assert!(!d.join("tracked.txt").exists());
    assert_eq!(refs(d), antes);
}

#[test]
fn aplicar_recupera_versionado_e_nao_versionado_e_preserva_arquivo_novo() {
    let f = fixture();
    let d = f.repo.path();
    fs::write(d.join("solto.txt"), "nao versionado\n").unwrap();
    fs::create_dir_all(d.join("dir/fundo")).unwrap();
    fs::write(d.join("dir/fundo/a.txt"), "a\n").unwrap();
    fs::write(d.join("ignorado.log"), "log\n").unwrap();
    fs::write(d.join("exec.sh"), "#!/bin/sh\n").unwrap();
    Command::new("chmod")
        .args(["755", "exec.sh"])
        .current_dir(d)
        .status()
        .unwrap();
    checkpoint(d, "s1", 1, "rm -rf tudo");

    fs::remove_file(d.join("tracked.txt")).unwrap();
    fs::remove_file(d.join("solto.txt")).unwrap();
    fs::remove_dir_all(d.join("dir")).unwrap();
    fs::remove_file(d.join("exec.sh")).unwrap();
    fs::remove_file(d.join("ignorado.log")).unwrap();
    fs::write(d.join(".gitignore"), "editado\n").unwrap();
    fs::write(d.join("criado-depois.txt"), "novo\n").unwrap();
    let head = git(d, &["rev-parse", "HEAD"]);
    let staged = git(d, &["diff", "--cached", "--name-only"]);

    let out = undo(f.home.path(), d, &["s1/1", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(d.join("tracked.txt")).unwrap(),
        "versionado\n"
    );
    assert_eq!(
        fs::read_to_string(d.join("solto.txt")).unwrap(),
        "nao versionado\n"
    );
    assert_eq!(
        fs::read_to_string(d.join("dir/fundo/a.txt")).unwrap(),
        "a\n"
    );
    assert_eq!(
        fs::read_to_string(d.join(".gitignore")).unwrap(),
        "ignorado.log\n"
    );
    assert!(d.join("exec.sh").exists());
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(d.join("exec.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o100, 0);
    }
    // Ignorado pelo git não volta; arquivo criado depois fica.
    assert!(!d.join("ignorado.log").exists());
    assert_eq!(
        fs::read_to_string(d.join("criado-depois.txt")).unwrap(),
        "novo\n"
    );
    // Índice, HEAD e branch intactos.
    assert_eq!(git(d, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(d, &["diff", "--cached", "--name-only"]), staged);
    assert_eq!(git(d, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert!(!stdout(&out).is_empty());
}

#[test]
fn desfaz_o_proprio_undo() {
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "s1", 1, "rm tracked.txt");
    fs::remove_file(d.join("tracked.txt")).unwrap();
    fs::write(d.join("solto.txt"), "estado B\n").unwrap();

    let out = undo(f.home.path(), d, &["s1/1", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(d.join("tracked.txt").exists());
    // O undo criou o ponto do estado anterior (sem tracked.txt).
    assert!(refs(d).contains(&"refs/octryx/undo/s1/2".to_string()));

    // Muda um arquivo e volta ao estado anterior ao undo.
    fs::write(d.join("tracked.txt"), "alterado depois\n").unwrap();
    let out = undo(f.home.path(), d, &["s1/2", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    // O ponto 2 não tinha tracked.txt: nada a restaurar, nada apagado.
    assert!(stdout(&out).contains("nada a restaurar"));
    assert_eq!(
        fs::read_to_string(d.join("tracked.txt")).unwrap(),
        "alterado depois\n"
    );

    // Caso em que o arquivo existia no ponto do undo e sumiu depois.
    checkpoint(d, "s1", 9, "manual");
    fs::remove_file(d.join("tracked.txt")).unwrap();
    let out = undo(f.home.path(), d, &["s1/9", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(d.join("tracked.txt")).unwrap(),
        "alterado depois\n"
    );
    let listado = stdout(&undo(f.home.path(), d, &[], false));
    assert!(listado.contains("octryx undo s1/1 --apply"), "{listado}");
}

#[test]
fn recusa_link_simbolico_para_fora() {
    let f = fixture();
    let d = f.repo.path();
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::write(d.join("sub/a.txt"), "dentro\n").unwrap();
    checkpoint(d, "s1", 1, "rm -rf sub");
    fs::remove_dir_all(d.join("sub")).unwrap();
    let fora = TempDir::new().unwrap();
    std::os::unix::fs::symlink(fora.path(), d.join("sub")).unwrap();
    let antes = refs(d);

    let out = undo(f.home.path(), d, &["s1/1", "--apply"], false);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("link simbólico"), "{}", stderr(&out));
    assert_eq!(fs::read_dir(fora.path()).unwrap().count(), 0);
    assert_eq!(refs(d), antes);
}

#[test]
fn recusa_apply_dentro_de_sessao_mas_permite_listar_e_previa() {
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "s1", 1, "rm tracked.txt");
    fs::remove_file(d.join("tracked.txt")).unwrap();

    let out = undo(f.home.path(), d, &["s1/1", "--apply"], true);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("decisão humana"), "{}", stderr(&out));
    assert!(!d.join("tracked.txt").exists());

    assert!(undo(f.home.path(), d, &[], true).status.success());
    assert!(undo(f.home.path(), d, &["s1/1"], true).status.success());
}

#[test]
fn caminho_parcial_e_caminhos_inseguros() {
    let f = fixture();
    let d = f.repo.path();
    fs::create_dir_all(d.join("a")).unwrap();
    fs::create_dir_all(d.join("ab")).unwrap();
    fs::write(d.join("a/um.txt"), "1\n").unwrap();
    fs::write(d.join("ab/dois.txt"), "2\n").unwrap();
    checkpoint(d, "s1", 1, "rm -rf a ab tracked.txt");
    fs::remove_dir_all(d.join("a")).unwrap();
    fs::remove_dir_all(d.join("ab")).unwrap();
    fs::remove_file(d.join("tracked.txt")).unwrap();

    for ruim in ["../x", "a/../../x", "/etc/passwd"] {
        let out = undo(f.home.path(), d, &["s1/1", "--apply", ruim], false);
        assert!(!out.status.success(), "{ruim} deveria ser recusado");
    }
    assert!(!d.join("a").exists());

    let out = undo(f.home.path(), d, &["s1/1", "--apply", "a"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(d.join("a/um.txt").exists());
    assert!(!d.join("ab").exists());
    assert!(!d.join("tracked.txt").exists());
}

/// Filtro, fsmonitor e hook do repositório gravam este arquivo se o git do undo os executar.
fn armar_programas_do_repo(d: &Path, prova: &Path) {
    let p = prova.display();
    git(d, &["config", "filter.x.clean", &format!("touch {p}; cat")]);
    git(
        d,
        &["config", "filter.x.smudge", &format!("touch {p}; cat")],
    );
    git(
        d,
        &["config", "core.fsmonitor", &format!("touch {p}; echo")],
    );
    let hook = d.join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\ntouch {p}\n")).unwrap();
    Command::new("chmod")
        .args(["755"])
        .arg(&hook)
        .status()
        .unwrap();
    fs::write(d.join(".gitattributes"), "* filter=x\n").unwrap();
}

#[test]
fn undo_nao_executa_filtro_fsmonitor_nem_hook_do_repositorio() {
    let f = fixture();
    let d = f.repo.path();
    let prova = f.home.path().join("prova-executou");
    checkpoint(d, "s1", 1, "rm tracked.txt");
    fs::remove_file(d.join("tracked.txt")).unwrap();
    armar_programas_do_repo(d, &prova);

    let out = undo(f.home.path(), d, &[], false);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = undo(f.home.path(), d, &["s1/1"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = undo(f.home.path(), d, &["s1/1", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(d.join("tracked.txt").exists());
    assert!(!prova.exists(), "o undo executou programa do repositório");
}

/// Cria `tmp/<nome>` como worktree vinculado de `repo` e devolve o caminho.
fn worktree_vinculado(repo: &Path, tmp: &Path, nome: &str) -> PathBuf {
    let wt = tmp.join(nome);
    git(
        repo,
        &["worktree", "add", "-q", "-b", nome, wt.to_str().unwrap()],
    );
    wt
}

#[test]
fn ponto_de_worktree_vinculado_aplica_so_no_worktree_de_origem() {
    let f = fixture();
    let main = f.repo.path();
    let tmp = TempDir::new().unwrap();
    let wt = worktree_vinculado(main, tmp.path(), "wt-a");
    fs::write(wt.join("do-worker.txt"), "worker\n").unwrap();
    checkpoint(&wt, "sess-w", 1, "rm -rf tudo");
    fs::remove_file(wt.join("do-worker.txt")).unwrap();
    fs::remove_file(wt.join("tracked.txt")).unwrap();
    fs::remove_file(main.join("tracked.txt")).unwrap();
    let wt_canonico = fs::canonicalize(&wt).unwrap();

    // Listagem a partir da pasta principal: conta contra o worktree de origem.
    let out = undo(f.home.path(), main, &["--json"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v[0]["worktree"], wt_canonico.to_str().unwrap());
    assert_eq!(v[0]["files"], 2);
    let texto = stdout(&undo(f.home.path(), main, &[], false));
    assert!(texto.contains(wt_canonico.to_str().unwrap()), "{texto}");

    // Prévia mostra o destino e não altera nada.
    let out = undo(f.home.path(), main, &["sess-w/1"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains(wt_canonico.to_str().unwrap()));
    assert!(!wt.join("do-worker.txt").exists());

    let out = undo(f.home.path(), main, &["sess-w/1", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(wt.join("do-worker.txt")).unwrap(),
        "worker\n"
    );
    assert!(wt.join("tracked.txt").exists());
    // A pasta principal não recebeu nada.
    assert!(!main.join("do-worker.txt").exists());
    assert!(!main.join("tracked.txt").exists());

    // Caminho parcial é relativo à raiz do worktree de origem (cwd fora dele).
    fs::remove_file(wt.join("do-worker.txt")).unwrap();
    fs::remove_file(wt.join("tracked.txt")).unwrap();
    let out = undo(
        f.home.path(),
        main,
        &["sess-w/1", "--apply", "tracked.txt"],
        false,
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(wt.join("tracked.txt").exists());
    assert!(!wt.join("do-worker.txt").exists());
    assert!(!main.join("tracked.txt").exists());
}

#[test]
fn worktree_removido_ou_de_outro_repositorio_e_recusado() {
    let f = fixture();
    let main = f.repo.path();
    let tmp = TempDir::new().unwrap();
    let wt = worktree_vinculado(main, tmp.path(), "wt-b");
    fs::write(wt.join("w.txt"), "w\n").unwrap();
    checkpoint(&wt, "sess-r", 1, "rm w.txt");
    fs::write(main.join("pasta-principal.txt"), "p\n").unwrap();
    git(
        main,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );

    for args in [&["sess-r/1"][..], &["sess-r/1", "--apply"][..]] {
        let out = undo(f.home.path(), main, args, false);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("não existe mais"), "{}", stderr(&out));
    }
    assert!(!main.join("w.txt").exists());

    // A listagem mostra o worktree e não conta.
    let out = undo(f.home.path(), main, &["--json"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v[0]["worktree"].as_str().unwrap().ends_with("wt-b"));
    assert!(v[0]["files"].is_null());
    assert!(stdout(&undo(f.home.path(), main, &[], false)).contains("não existe mais"));

    // A pasta existe, mas é de outro repositório.
    let outro = TempDir::new().unwrap();
    git(outro.path(), &["init", "-q", "-b", "main"]);
    let origem = fs::canonicalize(outro.path()).unwrap();
    let tree = git(main, &["rev-parse", "HEAD^{tree}"]);
    let msg = format!(
        "octryx undo s-o #1: x\n\nOctryx-Worktree: {}",
        origem.display()
    );
    let sha = git(main, &["commit-tree", &tree, "-m", &msg]);
    git(main, &["update-ref", "refs/octryx/undo/s-o/1", &sha]);
    let out = undo(f.home.path(), main, &["s-o/1", "--apply"], false);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("outro repositório"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn here_aplica_no_worktree_atual_e_ponto_sem_origem_so_com_here() {
    let f = fixture();
    let main = f.repo.path();
    let tmp = TempDir::new().unwrap();
    let wt = worktree_vinculado(main, tmp.path(), "wt-c");
    fs::write(wt.join("do-worker.txt"), "worker\n").unwrap();
    checkpoint(&wt, "sess-h", 1, "rm do-worker.txt");
    fs::remove_file(wt.join("do-worker.txt")).unwrap();

    // `--here` na pasta principal: o ponto do worker recria o arquivo na principal.
    let main_canonico = fs::canonicalize(main).unwrap();
    let out = undo(f.home.path(), main, &["sess-h/1", "--here"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains(&format!("destino: {}", main_canonico.display())));
    assert!(!main.join("do-worker.txt").exists());
    let out = undo(
        f.home.path(),
        main,
        &["sess-h/1", "--here", "--apply"],
        false,
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(main.join("do-worker.txt").exists());
    assert!(!wt.join("do-worker.txt").exists());

    // Ponto sem a linha `Octryx-Worktree:`.
    fs::write(main.join("antigo.txt"), "antigo\n").unwrap();
    let tree = {
        let idx = tmp.path().join("idx-antigo");
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(main)
                .env("GIT_INDEX_FILE", &idx)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["add", "-A"]);
        run(&["write-tree"])
    };
    let sha = git(
        main,
        &["commit-tree", &tree, "-m", "octryx undo s-x #1: rm antigo"],
    );
    git(main, &["update-ref", "refs/octryx/undo/s-x/1", &sha]);
    fs::remove_file(main.join("antigo.txt")).unwrap();
    let out = undo(f.home.path(), main, &["s-x/1", "--apply"], false);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--here"), "{}", stderr(&out));
    assert!(!main.join("antigo.txt").exists());
    let out = undo(f.home.path(), main, &["s-x/1", "--apply", "--here"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(main.join("antigo.txt").exists());
}

/// Cria um ponto com o estado atual pelo próprio `undo --apply` (git temporário do CLI): o
/// ponto `base` é restaurado só para forçar a criação do ponto do estado anterior.
fn ponto_do_estado_atual(f: &Fixture, base: (&str, u32)) -> String {
    let d = f.repo.path();
    fs::remove_file(d.join("tracked.txt")).unwrap();
    let alvo = format!("{}/{}", base.0, base.1);
    let out = undo(f.home.path(), d, &[&alvo, "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    format!("refs/octryx/undo/{}/{}", base.0, base.1 + 1)
}

fn blob(d: &Path, rev: &str, nome: &str) -> Vec<u8> {
    let out = Command::new("git")
        .args(["cat-file", "blob", &format!("{rev}:{nome}")])
        .current_dir(d)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    out.stdout
}

#[test]
fn restaura_byte_a_byte_com_filtro_global_lfs_e_crlf_com_text_auto() {
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "bytes", 1, "base");
    // Filtro global falso no lugar do Git LFS e conversões de fim de linha globais.
    fs::write(
        f.home.path().join(".gitconfig"),
        "[filter \"lfs\"]\n\tclean = tr a-z A-Z\n\tsmudge = tr a-z A-Z\n\trequired = true\n[core]\n\tautocrlf = true\n",
    )
    .unwrap();
    fs::write(
        d.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n* text=auto\n*.crlf eol=crlf\n*.id ident\n",
    )
    .unwrap();
    let dados: [(&str, &[u8]); 4] = [
        ("grande.bin", b"conteudo minusculo\r\n\x00\xff\n"),
        ("windows.txt", b"linha 1\r\nlinha 2\r\n"),
        ("fixo.crlf", b"a\nb\r\nc\n"),
        ("x.id", b"$Id: abc $\n"),
    ];
    for (nome, bytes) in dados {
        fs::write(d.join(nome), bytes).unwrap();
    }
    let ponto = ponto_do_estado_atual(&f, ("bytes", 1));
    for (nome, bytes) in dados {
        assert_eq!(blob(d, &ponto, nome), bytes, "snapshot de {nome}");
        fs::write(d.join(nome), b"corrompido").unwrap();
    }

    let out = undo(f.home.path(), d, &["bytes/2", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    for (nome, bytes) in dados {
        assert_eq!(fs::read(d.join(nome)).unwrap(), bytes, "restauro de {nome}");
    }
}

#[test]
fn excludes_globais_sao_respeitados_pelo_snapshot() {
    // Configurado em `core.excludesFile` (com `~`).
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "ex", 1, "base");
    fs::write(
        f.home.path().join(".gitconfig"),
        "[core]\n\texcludesFile = ~/meus-excludes\n",
    )
    .unwrap();
    fs::write(f.home.path().join("meus-excludes"), "*.seg\n").unwrap();
    fs::write(d.join("a.seg"), "s").unwrap();
    fs::write(d.join("b.txt"), "b").unwrap();
    let ponto = ponto_do_estado_atual(&f, ("ex", 1));
    let arvore = git(d, &["ls-tree", "-r", "--name-only", &ponto]);
    assert!(arvore.contains("b.txt"), "{arvore}");
    assert!(!arvore.contains("a.seg"), "{arvore}");

    // Padrão do git: `~/.config/git/ignore`, sem `core.excludesFile`.
    let g = fixture();
    let d = g.repo.path();
    checkpoint(d, "ex", 1, "base");
    fs::create_dir_all(g.home.path().join(".config/git")).unwrap();
    fs::write(g.home.path().join(".config/git/ignore"), "*.seg\n").unwrap();
    fs::write(d.join("a.seg"), "s").unwrap();
    fs::write(d.join("b.txt"), "b").unwrap();
    let ponto = ponto_do_estado_atual(&g, ("ex", 1));
    let arvore = git(d, &["ls-tree", "-r", "--name-only", &ponto]);
    assert!(arvore.contains("b.txt"), "{arvore}");
    assert!(!arvore.contains("a.seg"), "{arvore}");
}

#[cfg(target_os = "linux")]
#[test]
fn nome_que_nao_e_utf8_volta_com_os_mesmos_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let f = fixture();
    let d = f.repo.path();
    checkpoint(d, "nu", 1, "base");
    let nome = std::ffi::OsStr::from_bytes(b"inv\xffalido\xfe.txt");
    fs::write(d.join(nome), "dados\n").unwrap();
    let ponto = ponto_do_estado_atual(&f, ("nu", 1));
    fs::remove_file(d.join(nome)).unwrap();

    let out = undo(f.home.path(), d, &["nu/2", "--apply"], false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(d.join(nome)).unwrap(), b"dados\n");
    // Nenhum arquivo com o nome trocado por outro caractere.
    let nomes: Vec<Vec<u8>> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().as_bytes().to_vec())
        .filter(|n| n.starts_with(b"inv"))
        .collect();
    assert_eq!(nomes, vec![nome.as_bytes().to_vec()], "{ponto}");
}
