pub use octryx_core::readiness::*;
#[cfg(test)]
use std::fs;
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

#[cfg(test)]
mod implementation_tests {
    use super::*;
    #[test]
    fn empty_guide_or_external_link_cannot_unlock_a_task() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        fs::write(dir.join("README.md"), "Projeto de exemplo\ncargo test").unwrap();
        let guide = dir.join("AGENTS.md");
        let ready = || implementation(dir).iter().all(|c| c.estado != "bloqueado");
        assert!(!ready());
        fs::write(&guide, "# Guia do agente\n<!-- completar depois -->").unwrap();
        assert!(!ready());
        fs::remove_file(&guide).unwrap();
        std::os::unix::fs::symlink("README.md", &guide).unwrap();
        assert!(!ready());
        fs::remove_file(&guide).unwrap();
        fs::write(&guide, "Modifique apenas o componente solicitado.").unwrap();
        assert!(ready());
    }
}
