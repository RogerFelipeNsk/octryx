//! Evidências locais comuns à CLI e ao Desktop.
use serde::Serialize;
use std::{fs, path::Path};
#[derive(Debug, Serialize)]
pub struct Check {
    pub item: &'static str,
    pub estado: &'static str,
    pub evidencia: String,
    pub proximo: &'static str,
}
pub fn check(
    item: &'static str,
    ok: bool,
    evidence: impl Into<String>,
    next: &'static str,
) -> Check {
    Check {
        item,
        estado: if ok { "verificado" } else { "bloqueado" },
        evidencia: evidence.into(),
        proximo: if ok { "" } else { next },
    }
}

// Tratar os comandos como texto. Limitar a varredura a arquivos pequenos e
// registrar apenas origem e linha, sem trazer parâmetros do projeto para o relatório.
fn declared_test(dir: &Path, name: &str) -> Option<usize> {
    let path = dir.join(name);
    if path.metadata().ok()?.len() > 512 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let ci = name.starts_with(".github/");
    text.lines().enumerate().find_map(|(i, line)| {
        let mut line = line.trim();
        if ci {
            line = line
                .strip_prefix("- ")
                .unwrap_or(line)
                .strip_prefix("run:")?
                .trim();
        }
        [
            "cargo nextest run",
            "cargo test",
            "go test",
            "npm test",
            "npm run test",
            "pnpm test",
            "yarn test",
            "pytest",
            "python -m pytest",
            "python3 -m pytest",
            "make test",
            "scripts/check.sh",
            "./scripts/check.sh",
        ]
        .iter()
        .any(|cmd| {
            line.strip_prefix(cmd)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
        .then_some(i + 1)
    })
}

pub fn project(dir: &Path) -> Vec<Check> {
    let regular = |name: &str| {
        let path = dir.join(name);
        path.ancestors().take_while(|p| *p != dir).all(|p| {
            p.symlink_metadata().is_ok_and(|m| {
                if p == path {
                    m.is_file() && m.len() > 0
                } else {
                    m.is_dir()
                }
            })
        })
    };
    let inventory = |files: &[&str]| {
        files
            .iter()
            .copied()
            .filter(|f| regular(f))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let docs = inventory(&["README.md", "AGENTS.md", "docs/architecture.md"]);
    let manifests = inventory(&[
        "Cargo.toml",
        "package.json",
        "go.mod",
        "pyproject.toml",
        "pom.xml",
        "build.gradle",
        "Gemfile",
        ".tool-versions",
        ".nvmrc",
        "rust-toolchain.toml",
    ]);
    let mut validation = inventory(&["scripts/check.sh", "Makefile.test", "pytest.ini", "tox.ini"]);
    if regular("package.json")
        && dir
            .join("package.json")
            .metadata()
            .is_ok_and(|m| m.len() < 512 * 1024)
        && fs::read(dir.join("package.json"))
            .ok()
            .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
            .is_some_and(|v| {
                v["scripts"]["test"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))
            })
    {
        validation.push_str(" package.json#scripts.test");
    }
    if regular("octryx-playbook.md")
        && dir
            .join("octryx-playbook.md")
            .metadata()
            .is_ok_and(|m| m.len() < 512 * 1024)
        && fs::read_to_string(dir.join("octryx-playbook.md")).is_ok_and(|s| {
            s.lines().any(|l| {
                l.strip_prefix("Validação: ")
                    .is_some_and(|v| !v.trim().is_empty())
            })
        })
    {
        validation.push_str(" octryx-playbook.md");
    }
    if validation.is_empty() {
        for name in [
            ".github/workflows/ci.yml",
            ".github/workflows/ci.yaml",
            "CONTRIBUTING.md",
            "README.md",
        ] {
            if regular(name)
                && let Some(line) = declared_test(dir, name)
            {
                validation = format!("{name}#{line}");
                break;
            }
        }
    }
    let mut result = vec![
        check(
            "contexto",
            !docs.is_empty(),
            docs,
            "Documente o objetivo do projeto no README.md.",
        ),
        check(
            "validação declarada",
            !validation.is_empty(),
            validation.trim(),
            "Qual comando comprova a correção? Proponha com --validacao 'comando'.",
        ),
    ];
    let mut inventory_check = check("inventário", true, manifests, "");
    if inventory_check.evidencia.is_empty() {
        inventory_check.estado = "pendente";
        inventory_check.proximo = "Confirme a linguagem e o componente afetado."
    }
    result.push(inventory_check);
    let mut markers = vec![];
    for name in [
        "tests",
        "test",
        "src",
        ".github/workflows",
        "packages",
        "crates",
        "apps",
    ] {
        let path = dir.join(name);
        if path
            .ancestors()
            .take_while(|p| *p != dir)
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        {
            markers.push(name);
        }
    }
    if !markers.is_empty() {
        result.push(check(
            "diretórios encontrados",
            true,
            markers.join(", "),
            "",
        ));
    }
    let policies = inventory(&[
        "octryx.toml",
        "CONTRIBUTING.md",
        "SECURITY.md",
        ".gitlab-ci.yml",
    ]);
    if !policies.is_empty() {
        result.push(check("políticas e configuração", true, policies, ""));
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validation_alone_does_not_supply_project_context() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("octryx-playbook.md"),
            "# Verificação local\n\nValidação: cargo test\n",
        )
        .unwrap();
        let checks = project(tmp.path());
        assert_eq!(checks[0].estado, "bloqueado");
        assert_eq!(checks[1].estado, "verificado");
    }

    #[test]
    fn ci_uses_line_references_and_ignores_comments_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let ci = d.join(".github/workflows");
        fs::create_dir_all(&ci).unwrap();
        fs::write(ci.join("ci.yml"), "# run: cargo test\n- run: cargo testing").unwrap();
        assert_eq!(project(d)[1].estado, "bloqueado");
        fs::write(
            ci.join("ci.yml"),
            "steps:\n  - run: cargo nextest run --release",
        )
        .unwrap();
        assert_eq!(project(d)[1].evidencia, ".github/workflows/ci.yml#2");
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(d.join(".github"), other.path().join(".github")).unwrap();
        assert_eq!(project(other.path())[1].estado, "bloqueado");
    }
}
