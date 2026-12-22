//! Preparo do git dir temporário dos snapshots do worktree (daemon e `octryx undo`).
//!
//! O snapshot precisa guardar os bytes que estão no disco: nenhuma conversão de Git LFS,
//! `core.autocrlf`, `eol`, `ident` ou `working-tree-encoding`. O git temporário ignora a
//! configuração global e de sistema; só o `core.excludesFile` global é preservado.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write as _};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Linha do corpo da mensagem do ponto de retorno com o worktree de origem.
pub const UNDO_WORKTREE_KEY: &str = "Octryx-Worktree: ";

/// Atributos de maior precedência (`info/attributes`): anulam os do repositório e da árvore.
const NEUTRAL_ATTRIBUTES: &str = "* -text -eol -ident -filter -working-tree-encoding\n";

/// Valor de `core.excludesFile` da configuração global (ou de sistema), com `~` expandido; sem
/// ele, o padrão do git (`$XDG_CONFIG_HOME/git/ignore` ou `~/.config/git/ignore`).
///
/// `cwd` é qualquer pasta do repositório (vale para `includeIf`). Devolve `None` se não há
/// arquivo para usar.
pub fn global_excludes_file(cwd: &Path) -> Option<PathBuf> {
    for scope in ["--global", "--system"] {
        let out = Command::new("git")
            .current_dir(cwd)
            .args([
                "config",
                scope,
                "--path",
                "--null",
                "--get",
                "core.excludesFile",
            ])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .ok()?;
        if out.status.success() {
            let mut value = out.stdout;
            if value.last() == Some(&0) {
                value.pop();
            }
            if !value.is_empty() {
                return Some(PathBuf::from(OsString::from_vec(value)));
            }
        }
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?).join(".config"),
    };
    let default = base.join("git/ignore");
    default.is_file().then_some(default)
}

/// Escapa o valor para a configuração do git (entre aspas).
fn quote_config(value: &OsStr) -> Vec<u8> {
    let mut out = vec![b'"'];
    for &b in value.as_bytes() {
        match b {
            b'\\' | b'"' => out.extend([b'\\', b]),
            b'\n' => out.extend(b"\\n"),
            _ => out.push(b),
        }
    }
    out.push(b'"');
    out
}

/// Grava no git dir temporário o `info/exclude` do repositório (se houver), os atributos
/// neutros e acrescenta à configuração local com o `core.excludesFile` global.
pub fn prepare_git_dir(
    git_dir: &Path,
    info_exclude: Option<&Path>,
    excludes_file: Option<&Path>,
) -> io::Result<()> {
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info)?;
    if let Some(src) = info_exclude.filter(|p| p.is_file()) {
        std::fs::copy(src, info.join("exclude"))?;
    }
    std::fs::write(info.join("attributes"), NEUTRAL_ATTRIBUTES)?;
    let mut config = b"[core]\n\tautocrlf = false\n\tsafecrlf = false\n".to_vec();
    if let Some(file) = excludes_file {
        config.extend(b"\texcludesFile = ");
        config.extend(quote_config(file.as_os_str()));
        config.push(b'\n');
    }
    // O `git init` já gravou a configuração do repositório (formato de objetos): só acrescenta.
    std::fs::OpenOptions::new()
        .append(true)
        .open(git_dir.join("config"))?
        .write_all(&config)
}

/// Ambiente do git que lê o worktree: sem configuração global nem de sistema.
pub fn isolate_config(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapa_valor_de_configuracao() {
        assert_eq!(quote_config(OsStr::new("a\"b\\c")), b"\"a\\\"b\\\\c\"");
    }
}
