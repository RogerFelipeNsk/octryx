//! `octryx shell-init`: funções que interceptam `--octryx` sem alterar o resto.

use anyhow::{Result, bail};

const PROFILES: &[(&str, &str)] = &[("claude", "claude"), ("codex", "codex"), ("agy", "agy")];

/// Imprime as funções para `zsh`, `bash` ou `fish`.
pub fn run(shell: Option<String>) -> Result<()> {
    let name = match shell {
        Some(s) => s,
        None => std::env::var("SHELL")
            .ok()
            .and_then(|p| {
                std::path::Path::new(&p)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "zsh".to_string()),
    };
    let script = match name.as_str() {
        "zsh" => zsh(),
        "bash" => bash(),
        "fish" => fish(),
        other => bail!("shell não suportado '{other}' (use zsh, bash ou fish)"),
    };
    print!("{script}");
    Ok(())
}

fn zsh() -> String {
    let mut out = String::from("# octryx shell-init zsh\n");
    for (fn_name, profile) in PROFILES {
        out.push_str(&format!(
            "{fn_name}() {{\n  if [[ \"$1\" == \"--octryx\" ]]; then shift; octryx {profile} \"$@\"\n  else command {fn_name} \"$@\"; fi\n}}\n"
        ));
    }
    out
}

fn bash() -> String {
    let mut out = String::from("# octryx shell-init bash\n");
    for (fn_name, profile) in PROFILES {
        out.push_str(&format!(
            "{fn_name}() {{\n  if [ \"$1\" = \"--octryx\" ]; then shift; octryx {profile} \"$@\"\n  else command {fn_name} \"$@\"; fi\n}}\n"
        ));
    }
    out
}

fn fish() -> String {
    let mut out = String::from("# octryx shell-init fish\n");
    for (fn_name, profile) in PROFILES {
        out.push_str(&format!(
            "function {fn_name}\n  if test (count $argv) -gt 0; and test $argv[1] = '--octryx'\n    octryx {profile} $argv[2..-1]\n  else\n    command {fn_name} $argv\n  end\nend\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_and_bash_wrap_only_octryx_flag() {
        let z = zsh();
        assert!(z.contains("octryx claude"));
        assert!(z.contains("command claude"));
        assert!(z.contains("octryx codex"));
        assert!(z.contains("octryx agy"));
        let b = bash();
        assert!(b.contains("[ \"$1\" = \"--octryx\" ]"));
        assert!(b.contains("command claude"));
    }
}
