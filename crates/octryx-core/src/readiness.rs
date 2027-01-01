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

/// Requisitos de implementação. O operador pode criar e refinar rascunhos antes deles.
pub fn implementation(dir: &Path) -> Vec<Check> {
    let mut checks = project(dir);
    let source = [
        "AGENTS.md",
        "CLAUDE.md",
        "octryx-playbook.md",
        "CONTRIBUTING.md",
        "README.md",
    ]
    .into_iter()
    .find(|name| {
        let path = dir.join(name);
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024)
        {
            return false;
        }
        let Ok(text) = fs::read_to_string(path) else {
            return false;
        };
        let mut in_guide = *name != "README.md";
        let mut comment = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with("<!--") {
                comment = true
            }
            if comment {
                if line.contains("-->") {
                    comment = false
                }
                continue;
            }
            if line.starts_with('#') {
                if *name == "README.md" {
                    let heading = line.trim_start_matches('#').trim().to_lowercase();
                    in_guide = [
                        "instruções para agentes",
                        "agent instructions",
                        "contributing",
                        "contribuição",
                        "development",
                        "desenvolvimento",
                    ]
                    .contains(&heading.as_str());
                }
                continue;
            }
            if in_guide
                && !line.starts_with("Validação:")
                && !line.starts_with('`')
                && !line.starts_with('<')
                && line.split_whitespace().count() >= 3
            {
                return true;
            }
        }
        false
    });
    checks.insert(1,check("instruções do agente",source.is_some(),source.unwrap_or_default(),"Registre como trabalhar e quais limites respeitar em AGENTS.md, CLAUDE.md, octryx-playbook.md, CONTRIBUTING.md ou na seção Desenvolvimento do README.md."));
    checks
}
