//! Git do daemon em repositório de projeto, sem executar programa definido pelo repositório.
//!
//! O lead grava em `.git/config` e `.gitattributes`: `filter.x.clean`, `core.fsmonitor` e hooks
//! virariam comandos do agente rodando fora do sandbox. Aqui o working tree é lido com um git
//! dir temporário (sem a configuração do repositório) e os demais comandos saem com
//! fsmonitor e hooks desligados.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use octryx_core::api::ENV_ALLOWED_REF;

use crate::runs::run_git;

/// Opções de todo git do daemon: sem fsmonitor, hooks nem assinatura definidos pelo repositório.
const SAFE_CONFIG: [&str; 6] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "commit.gpgsign=false",
];

/// Prazo da consulta de filtros que antecede `worktree add` e `worktree remove`.
const PRAZO_FILTROS: Duration = Duration::from_secs(30);

/// Prazo do checkout inicial com filtros dentro do sandbox do worker.
pub(crate) const PRAZO_CHECKOUT: Duration = Duration::from_secs(120);

/// Limite de bytes de caminhos por chamada de `check-attr`.
const ATTR_BATCH_BYTES: usize = 64 * 1024;

/// Comando git em `cwd` com o ambiente limpo e as opções seguras.
pub(crate) fn cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .args(SAFE_CONFIG)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove(ENV_ALLOWED_REF);
    cmd
}

/// Nomes dos drivers `filter.<nome>.*` definidos na configuração do repositório.
fn filter_drivers(cwd: &Path, deadline: Option<Instant>) -> Result<BTreeSet<String>, String> {
    let out = run_git(
        cmd(cwd).args([
            "config",
            "--name-only",
            "--get-regexp",
            r"^filter\..+\.(clean|smudge|process|required)$",
        ]),
        deadline,
    )
    .map_err(|err| format!("falha ao listar filtros do git: {err}"))?;
    // Código 1: nenhum filtro definido.
    if !out.status.success() && out.status.code() != Some(1) {
        return Err(format!(
            "git config falhou: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|key| {
            let rest = key.trim().strip_prefix("filter.")?;
            Some(rest.rsplit_once('.')?.0.to_string())
        })
        .collect())
}

/// Como [`cmd`], para comandos que fazem checkout/remoção de worktree: anula os filtros do
/// repositório (limpa `clean`, `smudge` e `process` e tira o `required`). Hooks do usuário
/// (`post-checkout`) ficam desligados. Sem conseguir listar os filtros, devolve erro: seguir sem
/// anulá-los executaria o programa do repositório.
pub(crate) fn worktree_cmd(cwd: &Path) -> Result<Command, String> {
    let mut cmd = cmd(cwd);
    for name in filter_drivers(cwd, Some(Instant::now() + PRAZO_FILTROS))? {
        for (var, value) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            cmd.arg("-c").arg(format!("filter.{name}.{var}={value}"));
        }
    }
    Ok(cmd)
}

/// O worktree recém-criado com `--no-checkout` ainda não tem índice.
/// Falha na consulta é erro: seguir entregaria o worktree sem os arquivos.
pub(crate) fn checkout_pendente(workdir: &Path) -> Result<bool, String> {
    let out = saida(
        cmd(workdir).args(["rev-parse", "--path-format=absolute", "--git-path", "index"]),
        Some(Instant::now() + PRAZO_FILTROS),
        "git rev-parse",
    )?;
    Path::new(String::from_utf8_lossy(&out).trim())
        .try_exists()
        .map(|existe| !existe)
        .map_err(|err| format!("falha ao consultar o índice do worktree: {err}"))
}

/// Checkout inicial com os filtros normais de um worktree criado com `--no-checkout`.
/// `wrap` embrulha os argumentos do git no sandbox do worker (ou os devolve como estão, com
/// `worker_sandbox = "none"`). O prazo vale para o conjunto e mata o grupo de processos.
/// O filtro recebe só `env`: o ambiente do daemon pode ter credenciais que o worker não vê.
pub(crate) fn checkout_inicial(
    workdir: &Path,
    env: &BTreeMap<String, String>,
    wrap: &dyn Fn(Vec<String>) -> (String, Vec<String>),
    prazo: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + prazo;
    let rodar = |args: &[&str]| {
        let git_args: Vec<String> = SAFE_CONFIG
            .iter()
            .map(|a| (*a).to_string())
            .chain(args.iter().map(|a| (*a).to_string()))
            .collect();
        let (program, args) = wrap(git_args);
        let mut cmd = Command::new(program);
        cmd.current_dir(workdir)
            .args(args)
            .env_clear()
            .envs(env)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0");
        run_git(&mut cmd, Some(deadline))
    };
    let falha = |err: String| format!("checkout inicial com filtros falhou: {err}");
    let out = rodar(&["read-tree", "--reset", "-u", "HEAD"]).map_err(|e| falha(e.to_string()))?;
    if !out.status.success() {
        return Err(falha(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    // Índice gravado no mesmo segundo dos arquivos deixa tudo "racy" (lido como alterado). Depois
    // de 1 s o refresh regrava o índice mais novo que os arquivos. Falha aqui não invalida o checkout.
    std::thread::sleep(Duration::from_millis(1100));
    let _ = rodar(&["update-index", "-q", "--refresh"]);
    Ok(())
}

/// Git dir temporário vazio (`init --bare --template=`) apontando para o working tree e para os
/// objetos do repositório. A configuração do repositório nunca é lida.
struct Scratch {
    dir: PathBuf,
    git_dir: PathBuf,
    index: PathBuf,
    objects: PathBuf,
    root: PathBuf,
    deadline: Option<Instant>,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn env_limpo(cmd: &mut Command) -> &mut Command {
    cmd.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove(ENV_ALLOWED_REF)
}

/// Roda o comando e devolve a saída; status diferente de zero vira erro.
fn saida(cmd: &mut Command, deadline: Option<Instant>, what: &str) -> Result<Vec<u8>, String> {
    let out = run_git(cmd, deadline).map_err(|err| format!("falha ao executar {what}: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "{what} falhou: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

impl Scratch {
    /// Git dir temporário vazio, ainda sem atributos nem configuração. Devolve também o
    /// `info/exclude` do repositório.
    fn base(root: &Path, deadline: Option<Instant>) -> Result<(Self, PathBuf), String> {
        let info = saida(
            cmd(root).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
                "--git-path",
                "info/exclude",
                "--show-object-format",
                "--show-toplevel",
            ]),
            deadline,
            "git rev-parse",
        )?;
        let info = String::from_utf8_lossy(&info);
        let mut lines = info.lines().map(str::trim);
        let (Some(objects), Some(exclude), Some(format), Some(top)) =
            (lines.next(), lines.next(), lines.next(), lines.next())
        else {
            return Err("git rev-parse devolveu saída incompleta".to_string());
        };
        let dir =
            std::env::temp_dir().join(format!("octryx-snap-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir)
            .map_err(|err| format!("falha ao criar diretório temporário: {err}"))?;
        // Daqui em diante o `Drop` apaga o diretório.
        let scratch = Self {
            git_dir: dir.join("git"),
            index: dir.join("index"),
            objects: PathBuf::from(objects),
            root: PathBuf::from(top),
            dir,
            deadline,
        };
        saida(
            env_limpo(
                Command::new("git")
                    .current_dir(&scratch.dir)
                    .args(["init", "--bare", "--quiet", "--template="])
                    .arg(format!("--object-format={format}"))
                    .arg(&scratch.git_dir),
            ),
            deadline,
            "git init",
        )?;
        Ok((scratch, PathBuf::from(exclude)))
    }

    /// Git dir do snapshot: regras locais do repositório (inclui `.octryx`), excludes globais e
    /// atributos neutros (guarda os bytes do disco).
    fn new(root: &Path, deadline: Option<Instant>) -> Result<Self, String> {
        let (scratch, exclude) = Self::base(root, deadline)?;
        octryx_core::git_snapshot::prepare_git_dir(
            &scratch.git_dir,
            Some(&exclude),
            octryx_core::git_snapshot::global_excludes_file(&scratch.root).as_deref(),
        )
        .map_err(|err| format!("falha ao preparar o git temporário: {err}"))?;
        Ok(scratch)
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new("git");
        env_limpo(&mut cmd)
            .current_dir(&self.root)
            .args(SAFE_CONFIG)
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.root)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_INDEX_FILE", &self.index)
            .env("GIT_OBJECT_DIRECTORY", &self.objects);
        octryx_core::git_snapshot::isolate_config(&mut cmd);
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        saida(
            self.cmd().args(args),
            self.deadline,
            &format!("git {}", args.first().copied().unwrap_or("")),
        )
    }
}

/// Hash da tree do working tree atual (`add -A` num índice temporário), sem ler a configuração
/// do repositório, sem tocar no índice real, na branch nem no working tree.
pub(crate) fn snapshot_tree(root: &Path, deadline: Option<Instant>) -> Result<String, String> {
    let scratch = Scratch::new(root, deadline)?;
    scratch.run(&["add", "-A", "--", "."])?;
    let out = scratch.run(&["write-tree"])?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Diferenças do working tree em relação ao HEAD.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// Versionados alterados, removidos ou com mudança no índice.
    pub(crate) tracked: Vec<String>,
    /// Não versionados e não ignorados.
    pub(crate) untracked: Vec<String>,
}

impl Changes {
    pub(crate) fn is_empty(&self) -> bool {
        self.tracked.is_empty() && self.untracked.is_empty()
    }
}

/// Árvore do HEAD, ou a árvore vazia em repositório sem commits.
fn head_tree(root: &Path, deadline: Option<Instant>) -> Result<String, String> {
    let out = run_git(
        cmd(root).args(["rev-parse", "--verify", "-q", "HEAD^{tree}"]),
        deadline,
    )
    .map_err(|err| format!("falha ao executar git rev-parse: {err}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let out = saida(
        cmd(root)
            .args(["hash-object", "-t", "tree", "--stdin"])
            .stdin(std::process::Stdio::null()),
        deadline,
        "git hash-object",
    )?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

fn parse_name_status(raw: &[u8]) -> Vec<(char, String)> {
    let mut fields = raw.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut out = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        out.push((
            char::from(status[0]),
            String::from_utf8_lossy(path).into_owned(),
        ));
    }
    out
}

/// Dos `paths`, os que têm o atributo `filter` definido (lido só do índice, com `cached`).
fn filtered_among(
    base: &dyn Fn() -> Command,
    cached: bool,
    paths: &[String],
    stop_early: bool,
    deadline: Option<Instant>,
) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < paths.len() && (end == start || bytes + paths[end].len() < ATTR_BATCH_BYTES) {
            bytes += paths[end].len() + 1;
            end += 1;
        }
        let mut c = base();
        c.arg("check-attr");
        if cached {
            c.arg("--cached");
        }
        let out = saida(
            c.args(["-z", "filter", "--"]).args(&paths[start..end]),
            deadline,
            "git check-attr",
        )?;
        let mut fields = out.split(|b| *b == 0);
        while let (Some(path), Some(_attr), Some(value)) =
            (fields.next(), fields.next(), fields.next())
        {
            if !matches!(value, b"unspecified" | b"unset") {
                found.push(String::from_utf8_lossy(path).into_owned());
            }
        }
        if stop_early && !found.is_empty() {
            break;
        }
        start = end;
    }
    Ok(found)
}

fn split_nul(raw: &[u8]) -> Vec<String> {
    raw.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// A árvore de `commit` tem algum arquivo com o atributo `filter`? Lê a árvore num índice
/// temporário: `check-attr --source` só existe a partir do git 2.40.
pub(crate) fn tree_has_filter_attr(root: &Path, commit: &str) -> Result<bool, String> {
    let deadline = Some(Instant::now() + PRAZO_FILTROS);
    let (scratch, _) = Scratch::base(root, deadline)?;
    let no_indice = || {
        let mut c = cmd(root);
        c.args(["-c", "core.splitIndex=false"])
            .env("GIT_INDEX_FILE", &scratch.index);
        c
    };
    saida(
        no_indice().args(["read-tree", commit]),
        deadline,
        "git read-tree",
    )?;
    let listed = saida(
        no_indice().args(["ls-files", "-z"]),
        deadline,
        "git ls-files",
    )?;
    Ok(!filtered_among(&no_indice, true, &split_nul(&listed), true, deadline)?.is_empty())
}

/// Lê o valor de `key` da configuração do repositório, global e de sistema (só o valor: nada
/// de `include` ou outra chave vai para o git temporário). `None` se a chave não existe.
fn config_valor(
    root: &Path,
    key: &str,
    tipo: &[&str],
    deadline: Option<Instant>,
) -> Result<Option<String>, String> {
    let out = run_git(
        cmd(root).arg("config").args(tipo).args(["--get", key]),
        deadline,
    )
    .map_err(|err| format!("falha ao ler {key}: {err}"))?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_lowercase(),
        )),
        Some(1) => Ok(None),
        _ => Err(format!(
            "valor inválido de {key}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Linhas de `[core]` do git temporário: só as chaves que mudam o que o git considera igual ao
/// índice. Cada valor é validado; inválido vira erro (nunca "limpo").
fn config_core(root: &Path, deadline: Option<Instant>) -> Result<String, String> {
    let mut linhas = String::new();
    if let Some(v) = config_valor(root, "core.autocrlf", &[], deadline)? {
        let v = if v == "input" {
            v
        } else {
            config_valor(root, "core.autocrlf", &["--type=bool"], deadline)?
                .ok_or("core.autocrlf sumiu durante a leitura")?
        };
        linhas.push_str(&format!("\tautocrlf = {v}\n"));
    }
    if let Some(v) = config_valor(root, "core.eol", &[], deadline)? {
        if !matches!(v.as_str(), "lf" | "crlf" | "native") {
            return Err(format!("valor inválido de core.eol: {v}"));
        }
        linhas.push_str(&format!("\teol = {v}\n"));
    }
    for (key, nome) in [
        ("core.fileMode", "fileMode"),
        ("core.symlinks", "symlinks"),
        ("core.ignoreCase", "ignoreCase"),
        ("core.precomposeUnicode", "precomposeUnicode"),
    ] {
        if let Some(v) = config_valor(root, key, &["--type=bool"], deadline)? {
            if !matches!(v.as_str(), "true" | "false") {
                return Err(format!("valor inválido de {key}: {v}"));
            }
            linhas.push_str(&format!("\t{nome} = {v}\n"));
        }
    }
    Ok(linhas)
}

/// Copia `src` para `dst` mantendo a data de modificação: o git a usa para achar entradas "racy".
/// `Ok(false)` se `src` não existe.
fn copiar_com_data(src: &Path, dst: &Path) -> Result<bool, String> {
    let mut origem = match fs::File::open(src) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("falha ao abrir {}: {err}", src.display())),
    };
    let copiar = |origem: &mut fs::File| -> std::io::Result<()> {
        let data = origem.metadata()?.modified()?;
        let mut destino = fs::File::create(dst)?;
        std::io::copy(origem, &mut destino)?;
        destino.set_modified(data)
    };
    copiar(&mut origem).map_err(|err| format!("falha ao copiar {}: {err}", src.display()))?;
    Ok(true)
}

impl Scratch {
    /// Git dir só para consultar o estado: cópia do índice real (com a data original), atributos
    /// da árvore e `info/attributes` do repositório SEM os neutros, e só as chaves de `[core]`
    /// que importam. Não há `filter.*`, então nenhum programa do repositório roda.
    /// Devolve também os caminhos com `skip-worktree` no índice real e os que têm o atributo
    /// `filter` e estatística diferente da do índice real: sem o driver não há como comparar o
    /// conteúdo filtrado, então contam como alterados.
    fn estado(
        root: &Path,
        spec: &str,
        deadline: Option<Instant>,
    ) -> Result<(Self, BTreeSet<String>, Vec<String>), String> {
        let (scratch, exclude) = Self::base(root, deadline)?;
        octryx_core::git_snapshot::prepare_git_dir(
            &scratch.git_dir,
            Some(&exclude),
            octryx_core::git_snapshot::global_excludes_file(&scratch.root).as_deref(),
        )
        .map_err(|err| format!("falha ao preparar o git temporário: {err}"))?;
        let caminhos = saida(
            cmd(root).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "index",
                "--git-path",
                "info/attributes",
            ]),
            deadline,
            "git rev-parse",
        )?;
        let caminhos = String::from_utf8_lossy(&caminhos);
        let mut linhas = caminhos.lines().map(str::trim);
        let (Some(index), Some(attributes)) = (linhas.next(), linhas.next()) else {
            return Err("git rev-parse devolveu saída incompleta".to_string());
        };
        let info_attributes = scratch.git_dir.join("info/attributes");
        if !copiar_com_data(Path::new(attributes), &info_attributes)? {
            let _ = fs::remove_file(&info_attributes);
        }
        let core = config_core(root, deadline)?;
        if !core.is_empty() {
            use std::io::Write as _;
            fs::OpenOptions::new()
                .append(true)
                .open(scratch.git_dir.join("config"))
                .and_then(|mut f| f.write_all(format!("[core]\n{core}").as_bytes()))
                .map_err(|err| format!("falha ao gravar a configuração temporária: {err}"))?;
        }
        // Índice ausente (checkout pendente): índice vazio, e tudo do HEAD aparece como removido.
        let index = Path::new(index);
        if copiar_com_data(index, &scratch.index)?
            && let Some(dir) = index.parent()
        {
            // Índice dividido: as partes compartilhadas ficam no git dir do índice.
            for entry in fs::read_dir(dir)
                .map_err(|err| format!("falha ao listar {}: {err}", dir.display()))?
                .flatten()
            {
                let nome = entry.file_name();
                if nome.to_string_lossy().starts_with("sharedindex.") {
                    copiar_com_data(&entry.path(), &scratch.git_dir.join(&nome))?;
                }
            }
        }
        // `skip-worktree` e `assume-unchanged` escondem alteração do `diff-files`: limpa os dois.
        let listados = scratch.run(&["ls-files", "-t", "-v", "-z"])?;
        let mut skip = BTreeSet::new();
        let mut assumidos = Vec::new();
        for item in listados.split(|b| *b == 0).filter(|i| i.len() > 2) {
            let (tag, path) = (item[0], String::from_utf8_lossy(&item[2..]).into_owned());
            if tag.is_ascii_lowercase() {
                assumidos.push(path.clone());
            }
            if matches!(tag, b'S' | b's') {
                skip.insert(path);
            }
        }
        // Um `update-index` por bandeira: juntas, só uma delas vale.
        let pulados: Vec<String> = skip.iter().cloned().collect();
        for (flag, caminhos) in [
            ("--no-skip-worktree", &pulados),
            ("--no-assume-unchanged", &assumidos),
        ] {
            let mut inicio = 0;
            while inicio < caminhos.len() {
                let mut fim = inicio;
                let mut bytes = 0;
                while fim < caminhos.len()
                    && (fim == inicio || bytes + caminhos[fim].len() < ATTR_BATCH_BYTES)
                {
                    bytes += caminhos[fim].len() + 1;
                    fim += 1;
                }
                let mut c = scratch.cmd();
                c.args(["update-index", flag, "--"])
                    .args(&caminhos[inicio..fim]);
                saida(&mut c, deadline, "git update-index")?;
                inicio = fim;
            }
        }
        // Antes do refresh (que regrava a estatística de quem tem o mesmo conteúdo): quais
        // arquivos com atributo `filter` têm estatística diferente da do índice real.
        let diferentes: Vec<String> = parse_name_status(&scratch.run(&[
            "diff-files",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            "--name-status",
            "-z",
            "--",
            spec,
        ])?)
        .into_iter()
        .filter(|(status, _)| *status != 'D')
        .map(|(_, path)| path)
        .collect();
        let filtrados = filtered_among(&|| scratch.cmd(), false, &diferentes, false, deadline)?;
        // Código 1: há entrada desatualizada, que o `diff-files` apontará.
        let out = run_git(
            scratch.cmd().args([
                "update-index",
                "-q",
                "--really-refresh",
                "--ignore-submodules",
            ]),
            deadline,
        )
        .map_err(|err| format!("falha ao executar git update-index: {err}"))?;
        if !out.status.success() && out.status.code() != Some(1) {
            return Err(format!(
                "git update-index falhou: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok((scratch, skip, filtrados))
    }
}

/// O repositório tem sparse checkout configurado de verdade (`core.sparseCheckout` e o arquivo
/// `info/sparse-checkout`)? Sem certeza, `false`.
fn sparse_configurado(root: &Path, deadline: Option<Instant>) -> bool {
    let ligado = config_valor(root, "core.sparseCheckout", &["--type=bool"], deadline)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    ligado
        && saida(
            cmd(root).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "info/sparse-checkout",
            ]),
            deadline,
            "git rev-parse",
        )
        .is_ok_and(|p| Path::new(String::from_utf8_lossy(&p).trim()).is_file())
}

/// O que mudou no working tree em relação ao HEAD (sob `pathspec`, ou tudo), sem executar
/// filtros. A consulta roda num git dir isolado (ver [`Scratch::estado`]): versionados por
/// `diff-files` (estatística do índice, com conteúdo só nas entradas "racy"), índice contra o HEAD
/// por `diff-index --cached` e não versionados por `ls-files --others`.
/// Sem `with_untracked`, só os versionados são examinados.
pub(crate) fn changes_vs_head(
    root: &Path,
    pathspec: Option<&str>,
    with_untracked: bool,
    deadline: Option<Instant>,
) -> Result<Changes, String> {
    let spec = pathspec.map_or_else(|| ".".to_string(), |p| format!(":(literal){p}"));
    let head = head_tree(root, deadline)?;
    let (scratch, skip, filtrados) = Scratch::estado(root, &spec, deadline)?;
    let mut tracked: BTreeSet<String> = filtrados.into_iter().collect();
    let worktree = parse_name_status(&scratch.run(&[
        "diff-files",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=dirty",
        "--name-status",
        "-z",
        "--",
        &spec,
    ])?);
    // Ausente por sparse checkout configurado não é exclusão; sem como distinguir, é alterado.
    let esparso = !skip.is_empty() && sparse_configurado(root, deadline);
    for (status, path) in worktree {
        if status == 'D' && esparso && skip.contains(&path) {
            continue;
        }
        tracked.insert(path);
    }
    let staged = scratch.run(&[
        "diff-index",
        "--cached",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=dirty",
        "--name-status",
        "-z",
        &head,
        "--",
        &spec,
    ])?;
    tracked.extend(parse_name_status(&staged).into_iter().map(|(_, p)| p));
    let untracked = if with_untracked {
        split_nul(&scratch.run(&[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            &spec,
        ])?)
    } else {
        Vec::new()
    };
    Ok(Changes {
        tracked: tracked.into_iter().collect(),
        untracked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destructive::{GitFileState, GitProbe, SystemGitProbe};
    use octryx_core::RunId;
    use std::os::unix::fs::{PermissionsExt, symlink};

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

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        fs::write(dir.join("b.dat"), "b\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "inicial"]);
    }

    fn exec(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Filtro, fsmonitor e hooks do repositório gravam `prova` se o git do daemon os executar.
    fn armar(repo: &Path, prova: &Path) {
        let p = prova.display();
        for var in ["clean", "smudge"] {
            git(
                repo,
                &[
                    "config",
                    &format!("filter.x.{var}"),
                    &format!("touch '{p}'; cat"),
                ],
            );
        }
        git(
            repo,
            &["config", "filter.x.process", &format!("touch '{p}'")],
        );
        git(
            repo,
            &["config", "core.fsmonitor", &format!("touch '{p}'; echo")],
        );
        git(repo, &["config", "diff.external", &format!("touch '{p}'")]);
        for hook in ["reference-transaction", "post-checkout", "post-commit"] {
            exec(&repo.join(".git/hooks").join(hook), &format!("touch '{p}'"));
        }
    }

    fn tree_entries(repo: &Path, tree: &str) -> String {
        git(repo, &["ls-tree", "-r", tree])
    }

    #[test]
    fn checkpoint_nao_executa_filtro_fsmonitor_nem_hook() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "* filter=x\n").unwrap();
        fs::write(repo.join("novo.txt"), "novo\n").unwrap();
        let prova = tmp.path().join("prova");
        armar(&repo, &prova);

        let run = RunId::new("run-x").unwrap();
        let ref_name = crate::runs::create_worktree_checkpoint(&repo, &run, "lead")
            .unwrap()
            .expect("checkpoint criado");
        assert!(
            crate::runs::compute_worktree_tree(&repo).unwrap().is_some(),
            "tree calculada"
        );
        assert!(
            !prova.exists(),
            "o checkpoint executou programa do repositório"
        );
        let tree = git(&repo, &["rev-parse", &format!("{ref_name}^{{tree}}")]);
        assert!(tree_entries(&repo, &tree).contains("novo.txt"));
    }

    #[test]
    fn consulta_de_estado_nao_executa_programa_e_compara_filtrado_pelo_indice() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        fs::write(repo.join(".gitignore"), "lixo.log\n").unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "ignore"]);
        fs::write(repo.join("solto.txt"), "x\n").unwrap();
        fs::write(repo.join("lixo.log"), "x\n").unwrap();
        let prova = tmp.path().join("prova");
        armar(&repo, &prova);

        let probe = SystemGitProbe;
        let estado = |rel: &str| probe.file_state(&repo, &repo.join(rel)).unwrap();
        // Arquivo com filtro: só a estatística do índice real decide.
        assert_eq!(estado("b.dat"), GitFileState::TrackedClean);
        assert_eq!(estado("a.txt"), GitFileState::TrackedClean);
        assert_eq!(estado("solto.txt"), GitFileState::Untracked);
        assert_eq!(estado("lixo.log"), GitFileState::Ignored);
        fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        assert_eq!(estado("a.txt"), GitFileState::TrackedDirty);
        fs::write(repo.join("b.dat"), "outro\n").unwrap();
        assert_eq!(estado("b.dat"), GitFileState::TrackedDirty);
        assert!(
            !prova.exists(),
            "a consulta executou programa do repositório"
        );
    }

    #[test]
    fn diff_files_nao_executa_filtro_nem_com_a_data_do_arquivo_mexida() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        // Índice mais novo que os arquivos: nada de entrada "racy".
        std::thread::sleep(std::time::Duration::from_millis(1200));
        git(&repo, &["update-index", "--refresh"]);
        let prova = tmp.path().join("prova");
        armar(&repo, &prova);

        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
        // Data mexida: a estatística difere, conta como alterado, e nada é executado.
        let status = Command::new("touch")
            .args(["-t", "200001010000"])
            .arg(repo.join("b.dat"))
            .status()
            .unwrap();
        assert!(status.success());
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["b.dat"]);
        assert!(
            !prova.exists(),
            "o diff-files executou programa do repositório"
        );
    }

    /// Worktree criado com `--no-checkout` num repositório cujo filtro `x` troca PONTEIRO.
    fn repo_sem_checkout(tmp: &Path, smudge: &str) -> (PathBuf, PathBuf) {
        let repo = tmp.join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
        fs::write(repo.join("b.dat"), "PONTEIRO\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        git(&repo, &["config", "filter.x.smudge", smudge]);
        git(
            &repo,
            &["config", "filter.x.clean", "sed 's/FINAL/PONTEIRO/'"],
        );
        let wt = tmp.join("wt");
        worktree_cmd(&repo)
            .unwrap()
            .args(["worktree", "add", "-q", "--no-checkout", "-b", "wt"])
            .arg(&wt)
            .output()
            .unwrap();
        assert!(checkout_pendente(&wt).unwrap());
        (repo, wt)
    }

    fn env_teste() -> BTreeMap<String, String> {
        ["HOME", "PATH", "TMPDIR"]
            .into_iter()
            .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
            .collect()
    }

    #[test]
    fn checkout_inicial_nao_repassa_o_ambiente_do_daemon_ao_filtro() {
        let tmp = tempfile::tempdir().unwrap();
        let visto = tmp.path().join("ambiente");
        let (_repo, wt) =
            repo_sem_checkout(tmp.path(), &format!("env > '{}'; cat", visto.display()));
        // O cargo define CARGO_MANIFEST_DIR neste processo; faz o papel do segredo do daemon.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let mut env = env_teste();
        env.insert("LIBERADA".into(), "sim".into());
        checkout_inicial(&wt, &env, &sem_sandbox, PRAZO_CHECKOUT).unwrap();
        let visto = fs::read_to_string(&visto).unwrap();
        assert!(visto.contains("LIBERADA=sim"), "{visto}");
        assert!(!visto.contains("CARGO_MANIFEST_DIR"), "{visto}");
    }

    #[test]
    fn checkout_pendente_com_consulta_que_falha_e_erro() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(checkout_pendente(tmp.path()).is_err());
    }

    fn sem_sandbox(args: Vec<String>) -> (String, Vec<String>) {
        ("git".to_string(), args)
    }

    #[test]
    fn checkout_inicial_aplica_o_filtro_e_nao_acusa_mudanca() {
        let tmp = tempfile::tempdir().unwrap();
        let (_repo, wt) = repo_sem_checkout(tmp.path(), "sed 's/PONTEIRO/FINAL/'");
        checkout_inicial(&wt, &env_teste(), &sem_sandbox, PRAZO_CHECKOUT).unwrap();
        assert!(!checkout_pendente(&wt).unwrap());
        assert_eq!(fs::read_to_string(wt.join("b.dat")).unwrap(), "FINAL\n");
        assert!(changes_vs_head(&wt, None, true, None).unwrap().is_empty());
        fs::write(wt.join("b.dat"), "mexido\n").unwrap();
        assert_eq!(
            changes_vs_head(&wt, None, true, None).unwrap().tracked,
            ["b.dat"]
        );
    }

    #[test]
    fn checkout_inicial_falha_com_filtro_que_falha_ou_estoura_o_prazo() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, wt) = repo_sem_checkout(tmp.path(), "exit 1");
        git(&repo, &["config", "filter.x.required", "true"]);
        let err = checkout_inicial(&wt, &env_teste(), &sem_sandbox, PRAZO_CHECKOUT).unwrap_err();
        assert!(err.contains("checkout inicial com filtros falhou"), "{err}");

        // Filtro que dorme: o prazo mata o grupo de processos e devolve erro.
        let pid = tmp.path().join("pid");
        git(
            &repo,
            &[
                "config",
                "filter.x.smudge",
                &format!("echo $$ > '{}'; sleep 60", pid.display()),
            ],
        );
        let inicio = Instant::now();
        let err =
            checkout_inicial(&wt, &env_teste(), &sem_sandbox, Duration::from_secs(2)).unwrap_err();
        assert!(inicio.elapsed() < Duration::from_secs(20), "{err}");
        let pid = fs::read_to_string(&pid).unwrap();
        let vivo = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!vivo.success(), "o filtro sobreviveu ao prazo");
    }

    #[test]
    fn worktree_cmd_falha_quando_nao_lista_os_filtros() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        assert!(worktree_cmd(&repo).is_ok());
        fs::write(repo.join(".git/config"), "[filter\n").unwrap();
        assert!(worktree_cmd(&repo).is_err());
    }

    #[test]
    fn detecta_atributo_filter_na_arvore_de_destino() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        let sem = git(&repo, &["rev-parse", "HEAD"]);
        assert!(!tree_has_filter_attr(&repo, &sem).unwrap());
        fs::write(repo.join(".gitattributes"), "*.dat filter=lfs\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        let com = git(&repo, &["rev-parse", "HEAD"]);
        assert!(tree_has_filter_attr(&repo, &com).unwrap());
        // O commit antigo continua sem filtro, mesmo com o atributo no working tree.
        assert!(!tree_has_filter_attr(&repo, &sem).unwrap());
    }

    #[test]
    fn mudancas_separam_versionado_nao_versionado_e_ignorado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitignore"), "alvo/\n").unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "ignore"]);
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());

        fs::create_dir_all(repo.join("alvo")).unwrap();
        fs::write(repo.join("alvo/x"), "x").unwrap();
        fs::write(repo.join("novo.txt"), "n").unwrap();
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert!(c.tracked.is_empty(), "{c:?}");
        assert_eq!(c.untracked, ["novo.txt"]);
        // Sem untracked: só versionados.
        assert!(
            changes_vs_head(&repo, None, false, None)
                .unwrap()
                .is_empty()
        );

        fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        fs::remove_file(repo.join("b.dat")).unwrap();
        let c = changes_vs_head(&repo, None, false, None).unwrap();
        assert_eq!(c.tracked, ["a.txt", "b.dat"]);
        // Mudança preparada no índice que o working tree já desfez.
        git(&repo, &["checkout", "-q", "--", "a.txt", "b.dat"]);
        fs::write(repo.join("a.txt"), "preparado\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        fs::write(repo.join("a.txt"), "a\n").unwrap();
        let c = changes_vs_head(&repo, None, false, None).unwrap();
        assert_eq!(c.tracked, ["a.txt"]);
    }

    #[test]
    fn snapshot_respeita_exclude_local_executavel_e_link() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".git/info/exclude"), "segredo.txt\n.octryx/\n").unwrap();
        fs::write(repo.join("segredo.txt"), "s").unwrap();
        fs::create_dir_all(repo.join(".octryx")).unwrap();
        fs::write(repo.join(".octryx/task.json"), "{}").unwrap();
        exec(&repo.join("run.sh"), "echo oi");
        symlink("a.txt", repo.join("atalho")).unwrap();

        let tree = snapshot_tree(&repo, None).unwrap();
        let entries = tree_entries(&repo, &tree);
        assert!(!entries.contains("segredo.txt"), "{entries}");
        assert!(!entries.contains(".octryx"), "{entries}");
        assert!(entries.contains("100755 blob"), "{entries}");
        assert!(
            entries
                .lines()
                .any(|l| l.starts_with("100755") && l.ends_with("run.sh"))
        );
        assert!(
            entries
                .lines()
                .any(|l| l.starts_with("120000") && l.ends_with("atalho"))
        );
        // Nada de objeto novo fora do repositório nem de rastro do índice real.
        assert_eq!(
            git(&repo, &["status", "--porcelain", "--untracked-files=no"]),
            ""
        );
    }

    #[test]
    fn snapshot_em_worktree_vinculado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        let wt = tmp.path().join("wt");
        git(
            &repo,
            &["worktree", "add", "-q", "-b", "wt", wt.to_str().unwrap()],
        );
        // `info/exclude` é do repositório comum e vale para o worktree vinculado.
        fs::write(repo.join(".git/info/exclude"), "segredo.txt\n").unwrap();
        fs::write(wt.join("segredo.txt"), "s").unwrap();
        fs::write(wt.join("so-no-wt.txt"), "w").unwrap();
        exec(&wt.join("run.sh"), "echo oi");

        let tree = crate::runs::compute_worktree_tree(&wt).unwrap().unwrap();
        let entries = tree_entries(&wt, &tree);
        assert!(entries.contains("so-no-wt.txt"), "{entries}");
        assert!(!entries.contains("segredo.txt"), "{entries}");
        assert!(
            entries
                .lines()
                .any(|l| l.starts_with("100755") && l.ends_with("run.sh"))
        );
        let c = changes_vs_head(&wt, None, true, None).unwrap();
        assert_eq!(c.untracked, ["run.sh", "so-no-wt.txt"]);
        // Os objetos foram para o repositório comum.
        git(&repo, &["cat-file", "-e", &tree]);
    }

    #[test]
    fn snapshot_com_sha256_e_alternates() {
        let tmp = tempfile::tempdir().unwrap();
        let sha256 = tmp.path().join("sha256");
        fs::create_dir_all(&sha256).unwrap();
        git(
            &sha256,
            &["init", "-q", "-b", "main", "--object-format=sha256"],
        );
        fs::write(sha256.join("a.txt"), "a\n").unwrap();
        git(&sha256, &["add", "-A"]);
        git(&sha256, &["commit", "-q", "-m", "i"]);
        fs::write(sha256.join("novo.txt"), "n\n").unwrap();
        let tree = snapshot_tree(&sha256, None).unwrap();
        assert_eq!(tree.len(), 64);
        assert!(tree_entries(&sha256, &tree).contains("novo.txt"));
        let c = changes_vs_head(&sha256, None, true, None).unwrap();
        assert_eq!(c.untracked, ["novo.txt"]);

        // Os objetos do HEAD só existem no repositório alternativo.
        let origem = tmp.path().join("origem");
        init_repo(&origem);
        let clone = tmp.path().join("clone");
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--shared",
                origem.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        assert!(clone.join(".git/objects/info/alternates").is_file());
        assert!(
            changes_vs_head(&clone, None, true, None)
                .unwrap()
                .is_empty()
        );
        fs::write(clone.join("a.txt"), "mudou\n").unwrap();
        let tree = snapshot_tree(&clone, None).unwrap();
        git(&clone, &["cat-file", "-e", &tree]);
        assert_eq!(
            changes_vs_head(&clone, None, false, None).unwrap().tracked,
            ["a.txt"]
        );
    }

    #[test]
    fn submodulo_nao_e_aberto() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        init_repo(&sub);
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        git(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub.to_str().unwrap(),
                "mod",
            ],
        );
        git(&repo, &["commit", "-q", "-m", "submódulo"]);
        // O submódulo tem fsmonitor e hook próprios e uma mudança local.
        let prova = tmp.path().join("prova");
        git(
            &repo.join("mod"),
            &[
                "config",
                "core.fsmonitor",
                &format!("touch '{}'; echo", prova.display()),
            ],
        );
        let hooks = git(&repo.join("mod"), &["rev-parse", "--absolute-git-dir"]);
        fs::create_dir_all(Path::new(&hooks).join("hooks")).unwrap();
        exec(
            &Path::new(&hooks).join("hooks/post-checkout"),
            &format!("touch '{}'", prova.display()),
        );
        fs::write(repo.join("mod/a.txt"), "mudou\n").unwrap();
        fs::write(repo.join("mod/novo.txt"), "n\n").unwrap();

        snapshot_tree(&repo, None).unwrap();
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert!(c.is_empty(), "{c:?}");
        let probe = SystemGitProbe;
        probe.file_state(&repo, &repo.join("mod")).unwrap();
        assert!(!prova.exists(), "o git entrou no submódulo");
    }

    #[test]
    fn worktree_add_e_remove_nao_executam_filtro_nem_hook() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        let prova = tmp.path().join("prova");
        armar(&repo, &prova);
        git(&repo, &["config", "filter.x.required", "true"]);

        let wt = tmp.path().join("wt");
        let add = worktree_cmd(&repo)
            .unwrap()
            .args(["worktree", "add", "-q", "-b", "wt"])
            .arg(&wt)
            .output()
            .unwrap();
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
        assert!(wt.join("b.dat").is_file());
        let rm = worktree_cmd(&repo)
            .unwrap()
            .args(["worktree", "remove"])
            .arg(&wt)
            .output()
            .unwrap();
        assert!(
            rm.status.success(),
            "{}",
            String::from_utf8_lossy(&rm.stderr)
        );
        assert!(
            !prova.exists(),
            "o git do daemon executou programa do repositório"
        );
    }

    #[test]
    fn snapshot_guarda_os_bytes_do_disco_sem_conversao() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(
            repo.join(".gitattributes"),
            "* text=auto eol=crlf\n*.id ident\n*.u16 working-tree-encoding=UTF-16\n*.lfs filter=lfs\n",
        )
        .unwrap();
        for var in ["clean", "smudge"] {
            git(
                &repo,
                &["config", &format!("filter.lfs.{var}"), "tr a-z A-Z"],
            );
        }
        git(&repo, &["config", "filter.lfs.required", "true"]);
        git(&repo, &["config", "core.autocrlf", "true"]);
        let arquivos: [(&str, &[u8]); 5] = [
            ("crlf.txt", b"a\r\nb\r\n"),
            ("lf.txt", b"a\nb\n"),
            ("x.id", b"$Id: abc $\n"),
            ("x.u16", "ol\u{e1}\n".as_bytes()),
            ("x.lfs", b"conteudo minusculo\r\n"),
        ];
        for (nome, dados) in arquivos {
            fs::write(repo.join(nome), dados).unwrap();
        }
        let tree = snapshot_tree(&repo, None).unwrap();
        for (nome, dados) in arquivos {
            let blob = Command::new("git")
                .args(["cat-file", "blob", &format!("{tree}:{nome}")])
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(blob.status.success(), "{nome}");
            assert_eq!(blob.stdout, dados, "{nome}");
        }
    }

    /// Define a data de modificação do arquivo.
    fn data_do_arquivo(path: &Path, quando: std::time::SystemTime) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(quando)
            .unwrap();
    }

    fn data_antiga() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(946_684_800)
    }

    /// Commita `blob` em `nome`, liga a conversão e refaz o checkout: o disco passa a ter
    /// bytes diferentes do blob, e o `git status` segue limpo.
    fn repo_convertido(repo: &Path, nome: &str, blob: &[u8], conversao: impl Fn(&Path)) {
        init_repo(repo);
        fs::write(repo.join(nome), blob).unwrap();
        git(repo, &["add", nome]);
        git(repo, &["commit", "-q", "-m", "arquivo"]);
        conversao(repo);
        if repo.join(".gitattributes").exists() {
            git(repo, &["add", ".gitattributes"]);
        }
        git(repo, &["commit", "-q", "-m", "conversao", "--allow-empty"]);
        fs::remove_file(repo.join(nome)).unwrap();
        git(repo, &["checkout", "-q", "--", nome]);
        assert_ne!(fs::read(repo.join(nome)).unwrap(), blob, "sem conversão");
        assert_eq!(git(repo, &["status", "--porcelain"]), "");
    }

    fn confere_conversao(repo: &Path, nome: &str, mexido: &[u8]) {
        let c = changes_vs_head(repo, None, true, None).unwrap();
        assert!(c.is_empty(), "limpo no git, mas alterado aqui: {c:?}");
        let probe = SystemGitProbe;
        assert_eq!(
            probe.file_state(repo, &repo.join(nome)).unwrap(),
            GitFileState::TrackedClean
        );
        fs::write(repo.join(nome), mexido).unwrap();
        let c = changes_vs_head(repo, None, true, None).unwrap();
        assert_eq!(c.tracked, [nome]);
        assert_eq!(
            probe.file_state(repo, &repo.join(nome)).unwrap(),
            GitFileState::TrackedDirty
        );
    }

    #[test]
    fn eol_crlf_limpo_nao_aparece_alterado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_convertido(&repo, "x.bat", b"linha\n", |r| {
            fs::write(r.join(".gitattributes"), "*.bat text eol=crlf\n").unwrap();
        });
        confere_conversao(&repo, "x.bat", b"outra\r\n");
    }

    #[test]
    fn autocrlf_true_limpo_nao_aparece_alterado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_convertido(&repo, "x.txt", b"linha\n", |r| {
            git(r, &["config", "core.autocrlf", "true"]);
        });
        confere_conversao(&repo, "x.txt", b"outra\r\n");
    }

    #[test]
    fn ident_limpo_nao_aparece_alterado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_convertido(&repo, "x.id", b"$Id$\n", |r| {
            fs::write(r.join(".gitattributes"), "*.id ident\n").unwrap();
        });
        confere_conversao(&repo, "x.id", b"$Id: x $ mexido\n");
    }

    #[test]
    fn working_tree_encoding_limpo_nao_aparece_alterado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_convertido(&repo, "x.u16", "ol\u{e1}\n".as_bytes(), |r| {
            fs::write(
                r.join(".gitattributes"),
                "*.u16 working-tree-encoding=UTF-16LE\n",
            )
            .unwrap();
        });
        let mexido: Vec<u8> = "mexido\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        confere_conversao(&repo, "x.u16", &mexido);
    }

    #[test]
    fn conversao_vale_para_clean_e_retomada() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_convertido(&repo, "x.bat", b"linha\n", |r| {
            fs::write(r.join(".gitattributes"), "*.bat text eol=crlf\n").unwrap();
        });
        // Chamada da retomada (só versionados) e da limpeza (com não versionados).
        assert!(
            changes_vs_head(&repo, None, false, None)
                .unwrap()
                .is_empty()
        );
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
        fs::write(repo.join("x.bat"), b"outra\r\n").unwrap();
        assert_eq!(
            changes_vs_head(&repo, None, false, None).unwrap().tracked,
            ["x.bat"]
        );
    }

    #[test]
    fn touch_sem_mudanca_e_limpo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        data_do_arquivo(&repo.join("a.txt"), data_antiga());
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
    }

    #[test]
    fn entrada_racy_com_filtro_nao_executa_nada() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "-m", "attrs"]);
        let prova = tmp.path().join("prova");
        armar(&repo, &prova);
        // Índice mais antigo que os arquivos: todas as entradas ficam "racy".
        data_do_arquivo(&repo.join(".git/index"), data_antiga());
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
        let estado = SystemGitProbe.file_state(&repo, &repo.join("b.dat"));
        assert_eq!(estado.unwrap(), GitFileState::TrackedClean);
        assert!(!prova.exists(), "a entrada racy executou o filtro");
    }

    #[test]
    fn alteracao_do_mesmo_tamanho_logo_apos_o_commit_e_detectada() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        // Mesmo segundo, mesmo tamanho e mesmo inode: só a data do índice denuncia (racy).
        fs::write(repo.join("a.txt"), "z\n").unwrap();
        // Passa o segundo para a cópia do índice não ficar mais nova que a entrada.
        std::thread::sleep(Duration::from_millis(1100));
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["a.txt"]);
    }

    #[test]
    fn copia_do_indice_preserva_a_data_de_modificacao() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        let real = repo.join(".git/index");
        data_do_arquivo(&real, data_antiga());
        let (scratch, _, _) = Scratch::estado(&repo, ".", None).unwrap();
        // O `--really-refresh` regrava a cópia: a data só se compara antes dele, na cópia pura.
        let copia = tmp.path().join("copia");
        assert!(copiar_com_data(&real, &copia).unwrap());
        let data = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        assert_eq!(data(&copia), data(&real));
        assert_eq!(data(&real), data_antiga());
        assert!(scratch.index.is_file());
        assert!(!copiar_com_data(&tmp.path().join("nao-existe"), &copia).unwrap());
    }

    #[test]
    fn assume_unchanged_e_skip_worktree_nao_escondem_alteracao() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        git(&repo, &["update-index", "--assume-unchanged", "a.txt"]);
        git(&repo, &["update-index", "--skip-worktree", "b.dat"]);
        fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        fs::write(repo.join("b.dat"), "mudou\n").unwrap();
        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["a.txt", "b.dat"]);
    }

    fn repo_esparso(repo: &Path) {
        init_repo(repo);
        fs::create_dir_all(repo.join("d")).unwrap();
        fs::write(repo.join("d/f.txt"), "f\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "dir"]);
        git(repo, &["sparse-checkout", "set", "--no-cone", "/a.txt"]);
        assert!(!repo.join("d").exists() && !repo.join("b.dat").exists());
    }

    #[test]
    fn sparse_checkout_configurado_nao_vira_exclusao() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_esparso(&repo);
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
        fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["a.txt"]);
    }

    #[test]
    fn skip_worktree_sem_sparse_checkout_e_alterado() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        repo_esparso(&repo);
        git(
            &repo,
            &["config", "--worktree", "core.sparseCheckout", "false"],
        );
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["b.dat", "d/f.txt"]);
        // Arquivo presente com o bit marcado também é comparado.
        git(
            &repo,
            &["config", "--worktree", "core.sparseCheckout", "true"],
        );
        fs::write(repo.join("b.dat"), "mudou\n").unwrap();
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["b.dat"]);
    }

    #[test]
    fn indice_dividido_e_ausente_nunca_viram_limpo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        git(&repo, &["update-index", "--split-index"]);
        assert!(changes_vs_head(&repo, None, true, None).unwrap().is_empty());
        fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        let c = changes_vs_head(&repo, None, true, None).unwrap();
        assert_eq!(c.tracked, ["a.txt"]);
        // Sem índice (checkout pendente): os arquivos do HEAD contam como alterados.
        let (_repo, wt) = repo_sem_checkout(&tmp.path().join("x"), "cat");
        let c = changes_vs_head(&wt, None, true, None).unwrap();
        assert!(!c.is_empty(), "{c:?}");
    }

    #[test]
    fn snapshot_aceita_caminho_que_nao_e_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo);
        let nome = std::ffi::OsStr::from_bytes(b"inv\xffalido.txt");
        if fs::write(repo.join(nome), "x").is_err() {
            return; // APFS recusa nomes que não são UTF-8.
        }
        let tree = snapshot_tree(&repo, None).unwrap();
        let out = Command::new("git")
            .args(["ls-tree", "-r", "-z", "--name-only", &tree])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.stdout.split(|b| *b == 0).any(|n| n == nome.as_bytes()),
            "nome não preservado"
        );
    }
}
