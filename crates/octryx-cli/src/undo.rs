//! Subcomando `octryx undo`: lista e restaura os pontos `refs/octryx/undo/<sessão>/<n>`.
//!
//! Funciona só com git, sem o daemon. Nunca apaga arquivo, nem mexe no índice, na branch ou
//! nos commits; só grava arquivos dentro do worktree de origem do ponto (ou do atual, com `--here`).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use octryx_core::api::SESSION_TOKEN_ENV;
use octryx_core::git_snapshot::{
    UNDO_WORKTREE_KEY, global_excludes_file, isolate_config, prepare_git_dir,
};
use serde::Serialize;

const UNDO_PREFIX: &str = "refs/octryx/undo/";
/// Máximo de caracteres do comando guardado na mensagem do ponto.
const COMMAND_MAX_CHARS: usize = 200;

/// Ponto de retorno encontrado no repositório.
#[derive(Debug, Clone, Serialize)]
struct Checkpoint {
    session: String,
    n: u32,
    #[serde(rename = "ref")]
    refname: String,
    /// Segundos desde a época unix.
    time: i64,
    created_at: String,
    command: String,
    /// Worktree de origem (ausente em pontos antigos, sem a linha `Octryx-Worktree:`).
    worktree: Option<String>,
    #[serde(skip)]
    worktree_raw: Option<OsString>,
    /// Arquivos que voltariam; ausente se o worktree de origem não pode ser consultado.
    files: Option<usize>,
    #[serde(skip)]
    note: Option<String>,
}

/// Arquivo que voltaria ao estado do ponto.
#[derive(Debug, Clone, Serialize)]
struct Change {
    /// Caminho para exibição (a conversão troca bytes inválidos).
    path: String,
    /// Caminho exato, relativo à raiz do worktree.
    #[serde(skip)]
    raw: OsString,
    /// `removed` (sumiu) ou `modified` (mudou).
    status: &'static str,
    #[serde(skip)]
    mode: String,
    #[serde(skip)]
    sha: String,
}

/// Contexto de um worktree.
#[derive(Clone)]
struct Repo {
    root: PathBuf,
    /// Caminho do diretório atual relativo à raiz, com `/` no fim (ou vazio).
    prefix: String,
    /// Git dir comum, compartilhado por todos os worktrees do repositório.
    common: PathBuf,
}

/// Entrada do `octryx undo`.
pub fn run(
    target: Option<String>,
    paths: Vec<String>,
    apply: bool,
    here: bool,
    json: bool,
) -> Result<()> {
    if apply && std::env::var_os(SESSION_TOKEN_ENV).is_some() {
        bail!(
            "`octryx undo --apply` é decisão humana e não pode ser chamado de dentro de uma sessão do Octryx"
        );
    }
    let repo = open_repo()?;
    match target {
        None => {
            if !paths.is_empty() || apply || here {
                bail!("informe <sessão>/<n> para visualizar ou aplicar");
            }
            list(&repo, json)
        }
        Some(target) => restore(&repo, &target, &paths, apply, here, json),
    }
}

fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // O repositório é do agente: nenhum fsmonitor, hook ou filtro dele roda aqui.
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.quotepath=off",
    ])
    .current_dir(dir)
    .env_remove("GIT_DIR")
    .env_remove("GIT_WORK_TREE")
    .env_remove("GIT_INDEX_FILE")
    .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn git_out(mut cmd: Command, what: &str) -> Result<Output> {
    let out = cmd
        .output()
        .with_context(|| format!("falha ao executar git ({what})"))?;
    if !out.status.success() {
        bail!(
            "git {what} falhou: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out)
}

fn open_repo() -> Result<Repo> {
    let cwd = std::env::current_dir().context("falha ao obter diretório atual")?;
    open_repo_at(&cwd)
}

/// Worktree que contém `dir`.
fn open_repo_at(dir: &Path) -> Result<Repo> {
    const NAO_E_REPO: &str = "o diretório atual não está em um repositório git com worktree";
    let mut cmd = git_cmd(dir);
    cmd.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--show-prefix",
        "--git-common-dir",
    ]);
    let out = cmd.output().context("falha ao executar git")?;
    if !out.status.success() {
        bail!("{NAO_E_REPO}");
    }
    let mut lines = out.stdout.split(|b| *b == b'\n');
    let root = lines.next().unwrap_or_default();
    let prefix = lines.next().unwrap_or_default();
    let common = lines.next().unwrap_or_default();
    if root.is_empty() || common.is_empty() {
        bail!("{NAO_E_REPO}");
    }
    Ok(Repo {
        root: PathBuf::from(OsStr::from_bytes(root)),
        prefix: String::from_utf8_lossy(prefix).into_owned(),
        common: PathBuf::from(OsStr::from_bytes(common)),
    })
}

/// Worktree de origem de um ponto, conferido: precisa existir e ser raiz de um worktree do mesmo
/// repositório (mesmo git dir comum). O erro já vem explicado.
fn origin_repo(cur: &Repo, worktree: &OsStr) -> std::result::Result<Repo, String> {
    let shown = Path::new(worktree).display();
    let path = Path::new(worktree);
    if !path.is_absolute() {
        return Err(format!("o ponto registra um worktree inválido: {shown}"));
    }
    if !path.is_dir() {
        return Err(format!(
            "o worktree de origem não existe mais: {shown} (use --here para aplicar no worktree atual)"
        ));
    }
    let repo = open_repo_at(path).map_err(|_| {
        format!("{shown} não é mais um worktree git (use --here para aplicar no atual)")
    })?;
    let same = |a: &Path, b: &Path| matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b);
    if !same(&repo.root, path) {
        return Err(format!("{shown} não é mais a raiz de um worktree git"));
    }
    if !same(&repo.common, &cur.common) {
        return Err(format!("{shown} pertence a outro repositório git"));
    }
    Ok(repo)
}

/// Tree do worktree atual, calculada num git dir e num índice temporários (como o snapshot do
/// daemon). A configuração do repositório (filtros) não é lida; os objetos vão para o repositório.
fn current_tree(repo: &Repo) -> Result<String> {
    let dir = std::env::temp_dir().join(format!(
        "octryx-undo-idx-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    fs::create_dir_all(&dir).context("falha ao criar diretório temporário")?;
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Guard(dir.clone());
    let mut info = git_cmd(&repo.root);
    info.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
        "--git-path",
        "info/exclude",
        "--show-object-format",
    ]);
    let info = String::from_utf8_lossy(&git_out(info, "rev-parse")?.stdout).into_owned();
    let mut lines = info.lines().map(str::trim);
    let (Some(objects), Some(exclude), Some(format)) = (lines.next(), lines.next(), lines.next())
    else {
        bail!("git rev-parse devolveu saída incompleta");
    };
    let git_dir = dir.join("git");
    let mut init = Command::new("git");
    init.current_dir(&dir)
        .args(["init", "--bare", "--quiet", "--template="])
        .arg(format!("--object-format={format}"))
        .arg(&git_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    isolate_config(&mut init);
    git_out(init, "init")?;
    // Excludes (do repositório e global) e atributos neutros: o snapshot guarda os bytes do disco.
    prepare_git_dir(
        &git_dir,
        Some(Path::new(exclude)),
        global_excludes_file(&repo.root).as_deref(),
    )
    .context("falha ao preparar o git temporário")?;
    let scratch = |args: &[&str]| {
        let mut cmd = git_cmd(&repo.root);
        cmd.arg("--git-dir")
            .arg(&git_dir)
            .arg("--work-tree")
            .arg(&repo.root)
            .env("GIT_INDEX_FILE", dir.join("index"))
            .env("GIT_OBJECT_DIRECTORY", objects)
            .args(args);
        isolate_config(&mut cmd);
        cmd
    };
    git_out(scratch(&["add", "-A", "--", "."]), "add -A")?;
    let out = git_out(scratch(&["write-tree"]), "write-tree")?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Arquivos do `ckpt_tree` que sumiram ou mudaram em `cur_tree`. Arquivos novos não entram.
fn changes(repo: &Repo, ckpt_tree: &str, cur_tree: &str) -> Result<Vec<Change>> {
    let mut cmd = git_cmd(&repo.root);
    cmd.args([
        "diff-tree",
        "-r",
        "-z",
        "--raw",
        "--no-renames",
        "--no-abbrev",
    ])
    .arg(ckpt_tree)
    .arg(cur_tree);
    let out = git_out(cmd, "diff-tree")?;
    let mut parts = out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty());
    let mut res = Vec::new();
    while let Some(meta) = parts.next() {
        let path = parts.next().context("saída inesperada do git diff-tree")?;
        let meta = String::from_utf8_lossy(meta);
        let fields: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, _new_mode, old_sha, _new_sha, status] = fields[..] else {
            bail!("saída inesperada do git diff-tree");
        };
        // `A`: existe só no estado atual (criado depois do ponto); `160000`: submódulo.
        if status.starts_with('A') || old_mode == "160000" {
            continue;
        }
        res.push(Change {
            path: String::from_utf8_lossy(path).into_owned(),
            raw: OsString::from_vec(path.to_vec()),
            status: if status.starts_with('D') {
                "removed"
            } else {
                "modified"
            },
            mode: old_mode.to_string(),
            sha: old_sha.to_string(),
        });
    }
    res.sort_by(|a, b| a.raw.cmp(&b.raw));
    Ok(res)
}

fn tree_of(repo: &Repo, refname: &str) -> Result<String> {
    let mut cmd = git_cmd(&repo.root);
    cmd.args(["rev-parse", "--verify", "-q"])
        .arg(format!("{refname}^{{tree}}"));
    let out = git_out(cmd, "rev-parse")?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Worktree de origem guardado no corpo da mensagem (a última linha `Octryx-Worktree: <caminho>`).
fn worktree_of_body(body: &[u8]) -> Option<OsString> {
    body.split(|b| *b == b'\n')
        .filter_map(|line| line.strip_prefix(UNDO_WORKTREE_KEY.as_bytes()))
        .next_back()
        .filter(|p| !p.is_empty())
        .map(|p| OsString::from_vec(p.to_vec()))
}

/// Pontos do repositório, do mais novo ao mais antigo (sem a contagem de arquivos).
fn read_checkpoints(repo: &Repo) -> Result<Vec<Checkpoint>> {
    let mut cmd = git_cmd(&repo.root);
    cmd.args([
        "for-each-ref",
        "--format=%(refname)%00%(creatordate:unix)%00%(contents:subject)%00%(contents:body)%00",
        UNDO_PREFIX,
    ]);
    let out = git_out(cmd, "for-each-ref")?;
    let mut list = Vec::new();
    let fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    for rec in fields.as_chunks::<4>().0 {
        let refname = String::from_utf8_lossy(rec[0]).trim_start().to_string();
        let time = String::from_utf8_lossy(rec[1]).into_owned();
        let subject = String::from_utf8_lossy(rec[2]).into_owned();
        let Some(rest) = refname.strip_prefix(UNDO_PREFIX) else {
            continue;
        };
        let Some((session, n)) = rest.rsplit_once('/') else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        let time = time.parse::<i64>().unwrap_or(0);
        let created_at = chrono::DateTime::from_timestamp(time, 0)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        let command = subject
            .split_once(": ")
            .map_or_else(String::new, |(_, c)| c.to_string());
        let worktree_raw = worktree_of_body(rec[3]);
        list.push(Checkpoint {
            session: session.to_string(),
            n,
            refname: refname.clone(),
            time,
            created_at,
            command,
            worktree: worktree_raw
                .as_ref()
                .map(|w| w.to_string_lossy().into_owned()),
            worktree_raw,
            files: None,
            note: None,
        });
    }
    list.sort_by(|a, b| (b.time, b.n, &b.session).cmp(&(a.time, a.n, &a.session)));
    Ok(list)
}

/// Troca caracteres de controle por espaço, para não vazar escapes no terminal.
fn clean_text(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(COMMAND_MAX_CHARS)
        .collect()
}

fn list(repo: &Repo, json: bool) -> Result<()> {
    let mut points = read_checkpoints(repo)?;
    // Uma árvore atual por worktree de origem; pontos sem a linha contam contra o atual.
    let mut trees: BTreeMap<Option<OsString>, std::result::Result<(Repo, String), String>> =
        BTreeMap::new();
    for p in &mut points {
        let entry = trees.entry(p.worktree_raw.clone()).or_insert_with(|| {
            let origin = match &p.worktree_raw {
                Some(w) => origin_repo(repo, w)?,
                None => repo.clone(),
            };
            let tree = current_tree(&origin).map_err(|e| e.to_string())?;
            Ok((origin, tree))
        });
        match entry {
            Ok((origin, cur)) => {
                p.files = Some(changes(origin, &tree_of(origin, &p.refname)?, cur)?.len());
            }
            Err(e) => p.note = Some(e.clone()),
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&points)?);
    } else if points.is_empty() {
        println!("nenhum ponto de retorno neste repositório");
    } else {
        for p in &points {
            let count = p.files.map_or_else(
                || "arquivos não contados".to_string(),
                |n| format!("{n} arquivo(s)"),
            );
            println!(
                "{}/{}  {}  {}  {}",
                p.session,
                p.n,
                p.created_at,
                count,
                clean_text(&p.command)
            );
            match (&p.worktree, &p.note) {
                (Some(w), Some(note)) => {
                    println!("    worktree: {}  ({})", clean_text(w), clean_text(note))
                }
                (Some(w), None) => println!("    worktree: {}", clean_text(w)),
                (None, _) => println!("    worktree: não registrado (só com --here)"),
            }
        }
    }
    Ok(())
}

/// Normaliza um caminho informado pelo usuário para relativo à raiz do worktree.
fn normalize_arg(prefix: &str, arg: &str) -> Result<String> {
    if arg.starts_with('/') {
        bail!("caminho absoluto recusado: {arg}");
    }
    if arg.contains('\0') {
        bail!("caminho inválido");
    }
    let mut parts: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
    for comp in arg.split('/') {
        match comp {
            "" | "." => {}
            ".." => bail!("caminho com '..' recusado: {arg}"),
            c => parts.push(c),
        }
    }
    Ok(parts.join("/"))
}

fn matches_filter(path: impl AsRef<[u8]>, filters: &[String]) -> bool {
    let path = path.as_ref();
    filters.is_empty()
        || filters.iter().any(|f| {
            let f = f.as_bytes();
            f.is_empty() || path == f || path.strip_prefix(f).is_some_and(|r| r.starts_with(b"/"))
        })
}

/// Confere que `rel` fica dentro do worktree: sem `..`, sem `.git` e sem link simbólico no
/// caminho. Recusa também diretório existente no lugar do arquivo.
fn check_dest(root: &Path, rel: &OsStr) -> Result<()> {
    let shown = rel.to_string_lossy();
    let bytes = rel.as_bytes();
    if bytes.is_empty() || bytes.starts_with(b"/") {
        bail!("caminho inválido no ponto: '{shown}'");
    }
    let comps: Vec<&[u8]> = bytes.split(|b| *b == b'/').collect();
    if comps
        .iter()
        .any(|c| c.is_empty() || *c == b"." || *c == b".." || c.eq_ignore_ascii_case(b".git"))
    {
        bail!("caminho recusado: '{shown}'");
    }
    let mut cur = root.to_path_buf();
    for (i, c) in comps.iter().enumerate() {
        cur.push(OsStr::from_bytes(c));
        let last = i + 1 == comps.len();
        match fs::symlink_metadata(&cur) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => bail!("falha ao ler '{}': {e}", cur.display()),
            Ok(meta) if last => {
                if meta.is_dir() {
                    bail!("já existe um diretório em '{shown}'; nada foi alterado");
                }
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!("'{shown}' passa por link simbólico; recusado");
                }
                if !meta.is_dir() {
                    bail!("'{shown}' passa por um arquivo comum; recusado");
                }
            }
        }
    }
    Ok(())
}

fn read_blob(repo: &Repo, sha: &str) -> Result<Vec<u8>> {
    let mut cmd = git_cmd(&repo.root);
    cmd.args(["cat-file", "blob", sha]);
    Ok(git_out(cmd, "cat-file")?.stdout)
}

/// Grava `rel` com o conteúdo do blob, por arquivo temporário e `rename`.
fn write_entry(repo: &Repo, ch: &Change, seq: usize) -> Result<()> {
    let dest = repo.root.join(&ch.raw);
    let parent = dest.parent().context("caminho sem diretório pai")?;
    fs::create_dir_all(parent).with_context(|| format!("falha ao criar '{}'", parent.display()))?;
    let data = read_blob(repo, &ch.sha)?;
    let tmp = parent.join(format!(".octryx-undo-{}-{seq}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        if ch.mode == "120000" {
            symlink(std::ffi::OsString::from_vec(data), &tmp)?;
        } else {
            let mode = if ch.mode == "100755" { 0o777 } else { 0o666 };
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&tmp)?;
            f.write_all(&data)?;
        }
        fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.with_context(|| format!("falha ao restaurar '{}'", ch.path))
}

/// Cria o ponto do estado atual antes de aplicar, na mesma sessão do ponto de origem.
fn create_checkpoint(repo: &Repo, session: &str, tree: &str, command: &str) -> Result<String> {
    let points = read_checkpoints(repo)?;
    let next = points
        .iter()
        .filter(|p| p.session == session)
        .map(|p| p.n)
        .max()
        .unwrap_or(0)
        + 1;
    let refname = format!("{UNDO_PREFIX}{session}/{next}");
    let mut head = git_cmd(&repo.root);
    head.args(["rev-parse", "--verify", "-q", "HEAD"]);
    let head_out = head.output().context("falha ao executar git rev-parse")?;
    let mut commit = git_cmd(&repo.root);
    commit.arg("commit-tree").arg(tree);
    if head_out.status.success() {
        let parent = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
        if !parent.is_empty() {
            commit.arg("-p").arg(parent);
        }
    }
    // Mesmo formato do daemon: o corpo guarda o worktree onde o estado foi capturado.
    let mut message = format!("octryx undo {session} #{next}: {command}").into_bytes();
    let origin = fs::canonicalize(&repo.root).unwrap_or_else(|_| repo.root.clone());
    if !origin.as_os_str().as_bytes().contains(&b'\n') {
        message.extend(b"\n\n");
        message.extend(UNDO_WORKTREE_KEY.as_bytes());
        message.extend(origin.as_os_str().as_bytes());
    }
    commit
        .arg("-m")
        .arg(OsString::from_vec(message))
        .env("GIT_AUTHOR_NAME", "Octryx")
        .env("GIT_AUTHOR_EMAIL", "octryx@example.com")
        .env("GIT_COMMITTER_NAME", "Octryx")
        .env("GIT_COMMITTER_EMAIL", "octryx@example.com");
    let out = git_out(commit, "commit-tree")?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut upd = git_cmd(&repo.root);
    upd.args(["update-ref", &refname, &sha]);
    git_out(upd, "update-ref")?;
    Ok(refname)
}

fn restore(
    cur: &Repo,
    target: &str,
    paths: &[String],
    apply: bool,
    here: bool,
    json: bool,
) -> Result<()> {
    let Some((session, n)) = target.rsplit_once('/') else {
        bail!("alvo inválido: use <sessão>/<n>");
    };
    let Ok(n) = n.parse::<u32>() else {
        bail!("alvo inválido: use <sessão>/<n>");
    };
    let points = read_checkpoints(cur)?;
    let Some(point) = points.iter().find(|p| p.session == session && p.n == n) else {
        bail!("ponto de retorno '{target}' não encontrado");
    };
    // O ponto vale para o worktree de onde saiu; `--here` escolhe o atual de propósito.
    let repo = &if here {
        cur.clone()
    } else {
        match &point.worktree_raw {
            Some(w) => origin_repo(cur, w).map_err(|e| anyhow::anyhow!("{target}: {e}"))?,
            None => bail!(
                "{target}: o ponto não registra o worktree de origem; use --here para aplicar no worktree atual ({})",
                cur.root.display()
            ),
        }
    };
    // Caminhos parciais são relativos à pasta atual só se ela está neste worktree.
    let same_tree = matches!(
        (fs::canonicalize(&repo.root), fs::canonicalize(&cur.root)),
        (Ok(a), Ok(b)) if a == b
    );
    let prefix = if same_tree { cur.prefix.as_str() } else { "" };
    let filters = paths
        .iter()
        .map(|p| normalize_arg(prefix, p))
        .collect::<Result<Vec<_>>>()?;

    let ckpt_tree = tree_of(repo, &point.refname)?;
    let cur_tree = current_tree(repo)?;
    let list: Vec<Change> = changes(repo, &ckpt_tree, &cur_tree)?
        .into_iter()
        .filter(|c| matches_filter(c.raw.as_bytes(), &filters))
        .collect();

    // Valida tudo antes de gravar qualquer coisa.
    if apply {
        for ch in &list {
            check_dest(&repo.root, &ch.raw)?;
        }
    }

    let mut checkpoint = None;
    if apply && !list.is_empty() {
        let command = format!("octryx undo {target} --apply");
        let r = create_checkpoint(repo, session, &cur_tree, &command)
            .context("não foi possível criar o ponto do estado atual; nada foi alterado")?;
        checkpoint = Some(r);
        for (i, ch) in list.iter().enumerate() {
            write_entry(repo, ch, i)?;
        }
    }

    if json {
        let mut obj = BTreeMap::new();
        obj.insert("target", serde_json::json!(target));
        obj.insert("worktree", serde_json::json!(repo.root.to_string_lossy()));
        obj.insert("applied", serde_json::json!(apply && !list.is_empty()));
        obj.insert("checkpoint", serde_json::json!(checkpoint));
        obj.insert("files", serde_json::to_value(&list)?);
        println!("{}", serde_json::to_string_pretty(&obj)?);
        return Ok(());
    }
    println!("destino: {}", clean_text(&repo.root.to_string_lossy()));
    if list.is_empty() {
        println!("nada a restaurar em {target}");
        return Ok(());
    }
    let verb = if apply { "restaurado" } else { "voltaria" };
    for ch in &list {
        let what = if ch.status == "removed" {
            "removido"
        } else {
            "modificado"
        };
        println!("{verb}  {}  ({what})", clean_text(&ch.path));
    }
    if let Some(r) = checkpoint {
        println!(
            "{} arquivo(s) restaurado(s). Estado anterior salvo em {r}; desfaça com: octryx undo {}",
            list.len(),
            r.strip_prefix(UNDO_PREFIX).unwrap_or(&r)
        );
    } else {
        println!(
            "{} arquivo(s) voltariam. Nada foi alterado; use --apply para restaurar.",
            list.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normaliza_caminhos() {
        assert_eq!(normalize_arg("sub/", "a/./b").unwrap(), "sub/a/b");
        assert_eq!(normalize_arg("", ".").unwrap(), "");
        assert!(normalize_arg("", "../x").is_err());
        assert!(normalize_arg("", "a/../x").is_err());
        assert!(normalize_arg("", "/etc/passwd").is_err());
    }

    #[test]
    fn filtro_casa_por_segmento() {
        let f = vec!["src".to_string()];
        assert!(matches_filter("src/a.rs", &f));
        assert!(matches_filter("src", &f));
        assert!(!matches_filter("src2/a.rs", &f));
        assert!(matches_filter("qualquer", &[]));
    }
}
