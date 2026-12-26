use std::path::Path;

use octryx_core::OctryxConfig;

const EXAMPLE: &str = include_str!("../../../docs/workflows.example.toml");
const OPT_IN: &str = "workflow = \"entrega\"\n";

fn preview(global: &str, project: &str) -> Result<OctryxConfig, String> {
    OctryxConfig::preview(
        Path::new("/nonexistent/octryx-project"),
        Path::new("/nonexistent/octryx-home"),
        Some(global),
        Some(project),
    )
    .map(|(cfg, _)| cfg)
}

fn opted_in(extra: &str) -> Result<OctryxConfig, String> {
    preview(EXAMPLE, &format!("{OPT_IN}{extra}"))
}

fn rejected(result: Result<OctryxConfig, String>, expected: &str) {
    let err = result.expect_err("a configuração deveria ser recusada");
    assert!(err.contains(expected), "esperava `{expected}` em: {err}");
}

#[test]
fn example_stays_inactive_until_the_project_opts_in() {
    let cfg = preview(EXAMPLE, "").unwrap();
    assert!(cfg.workflows.contains_key("entrega"));
    assert!(cfg.workflow.is_none());
    assert!(cfg.active_workflow().is_none());
    assert!(cfg.lead_function().is_none());
    assert!(cfg.reviewer_function().is_none());
    assert!(cfg.function("coordenador").is_none());
}

#[test]
fn project_opt_in_activates_roles_and_attributes_sources() {
    let (cfg, sources) = OctryxConfig::preview(
        Path::new("/nonexistent/octryx-project"),
        Path::new("/nonexistent/octryx-home"),
        Some(EXAMPLE),
        Some(OPT_IN),
    )
    .unwrap();
    assert_eq!(cfg.active_workflow().unwrap().lead, "coordenador");
    assert_eq!(cfg.lead_function().unwrap().0, "coordenador");
    assert_eq!(cfg.reviewer_function().unwrap().0, "revisao");
    assert_eq!(cfg.qa_function().unwrap().0, "testes");
    assert!(cfg.function("gitflow").is_some());
    assert!(cfg.function("desconhecida").is_none());
    assert_eq!(cfg.roles.lead.as_ref().unwrap().profile, "codex");
    assert_eq!(cfg.roles.reviewer.profile, "claude");
    assert_eq!(sources["workflow"], "project");
    assert_eq!(sources["roles.reviewer.profile"], "global");
    assert_eq!(sources["functions.coordenador.profile"], "global");
}

#[test]
fn project_may_narrow_global_functions() {
    let cfg = opted_in(
        "[functions.testes]\nchecks = [\"unit\"]\n[functions.gitflow]\nbranches = [\"octryx/task\"]\n",
    )
    .unwrap();
    assert_eq!(cfg.function("testes").unwrap().checks, ["unit"]);
    assert!(
        cfg.function("gitflow")
            .unwrap()
            .allows_branch("octryx/task")
    );
    assert!(
        !cfg.function("gitflow")
            .unwrap()
            .allows_branch("octryx/other")
    );
}

#[test]
fn project_cannot_expand_global_function_ceilings() {
    for (project, function) in [
        (
            "[functions.implementacao]\nwrite = [\"src\", \"tests\", \"docs\"]\n",
            "implementacao",
        ),
        (
            "[functions.implementacao]\nread = [\"src\", \"tests\", \"docs\", \"scripts\"]\n",
            "implementacao",
        ),
        (
            "[functions.testes]\nallow = [\"message\", \"checks.run\", \"checks.report\", \"project.read\", \"artifact.verify\"]\n",
            "testes",
        ),
        (
            "[functions.implementacao]\nprofile = \"claude\"\n",
            "implementacao",
        ),
        (
            "[functions.gitflow]\nrequire = [\"checks.passed\"]\n",
            "gitflow",
        ),
        ("[functions.gitflow]\nbranches = [\"main\"]\n", "gitflow"),
    ] {
        rejected(
            opted_in(project),
            &format!("project cannot expand global functions.{function}"),
        );
    }
}

#[test]
fn project_cannot_weaken_global_sandbox_and_policy() {
    for project in [
        "[policy]\nchecks_network = \"allow\"\n",
        "[policy]\nlead_sandbox = \"none\"\n",
        "[policy]\nworker_sandbox = \"none\"\n",
        "[sandbox.strict]\ndomains = [\"example.org\"]\n",
    ] {
        let expected = if project.contains("_sandbox") {
            "workflow requires OS sandboxing"
        } else {
            "cannot weaken"
        };
        rejected(opted_in(project), expected);
    }
}

#[test]
fn project_cannot_escalate_functions_or_workflow() {
    // Sem a camada global, funções com delegação, comandos ou ações pedem política humana.
    rejected(
        preview("", &format!("{OPT_IN}{EXAMPLE}")),
        "declare privileged functions.",
    );
    rejected(
        opted_in(
            "[functions.extra]\nprofile = \"codex\"\nrole = \"gitflow\"\nallow = [\"github.ci\"]\n",
        ),
        "declare privileged functions.extra",
    );
    rejected(
        opted_in(
            "[workflows.entrega]\nroles = [\"implementacao\", \"testes\", \"revisao\", \"gitflow\", \"publicacao\", \"extra\"]\n[functions.extra]\nprofile = \"codex\"\nallow = [\"message\"]\n",
        ),
        "project cannot expand a global workflow",
    );
}

#[test]
fn delegation_belongs_to_the_lead_and_stays_inside_the_roles() {
    let cfg = opted_in("").unwrap();
    let (_, lead) = cfg.lead_function().unwrap();
    assert!(lead.permits("agent.delegate"));
    assert_eq!(
        lead.delegate,
        ["implementacao", "testes", "gitflow", "publicacao"]
    );
    assert!(!lead.delegate.iter().any(|role| role == "revisao"));
    for name in [
        "implementacao",
        "testes",
        "revisao",
        "gitflow",
        "publicacao",
    ] {
        let f = cfg.function(name).unwrap();
        assert!(f.delegate.is_empty(), "{name}");
        assert!(!f.permits("agent.delegate"), "{name}");
    }
    rejected(
        opted_in("[functions.implementacao]\ndelegate = [\"testes\"]\n"),
        "functions.implementacao.delegate",
    );
    rejected(
        opted_in("[functions.coordenador]\ndelegate = [\"revisao\"]\n"),
        "project cannot expand global functions.coordenador",
    );
    rejected(
        opted_in("[functions.coordenador]\ndelegate = [\"fora\"]\n"),
        "invalid workflows.entrega",
    );
}

#[test]
fn read_and_write_paths_are_project_relative_and_scoped() {
    let cfg = opted_in("").unwrap();
    let implementation = cfg.function("implementacao").unwrap();
    assert_eq!(implementation.read, ["src", "tests", "docs"]);
    assert_eq!(implementation.write, ["src", "tests"]);
    assert!(cfg.function("revisao").unwrap().write.is_empty());
    assert!(
        cfg.function("revisao")
            .unwrap()
            .read
            .iter()
            .any(|p| p == "Cargo.toml")
    );
    for bad in [
        "../x",
        "/abs",
        "~/x",
        ".git",
        "src/*",
        ".env",
        "a/.octryx/b",
    ] {
        let global = EXAMPLE.replacen(
            "write = [\"src\", \"tests\"]",
            &format!("write = [\"{bad}\"]"),
            1,
        );
        rejected(
            preview(&global, OPT_IN),
            "invalid functions.implementacao.read/write",
        );
    }
}

#[test]
fn registered_commands_are_absolute_and_controlled_by_the_global_layer() {
    let cfg = opted_in("").unwrap();
    let qa = cfg.function("testes").unwrap();
    assert_eq!(qa.commands["unit"], ["/bin/echo", "Dry run for unit tests"]);
    assert_eq!(qa.commands["lint"], ["/bin/echo", "Dry run for lint"]);
    let release = cfg.function("publicacao").unwrap();
    assert_eq!(
        release.commands["deploy.production"],
        ["/bin/echo", "Dry run for production"]
    );
    assert!(release.commands.contains_key("deploy.staging"));

    rejected(
        opted_in("[functions.testes.commands]\nunit = [\"/bin/echo\", \"other\"]\n"),
        "project cannot expand global functions.testes",
    );
    rejected(
        opted_in("[functions.testes.commands]\nextra = [\"/bin/echo\"]\n"),
        "project cannot expand global functions.testes",
    );

    let relative = EXAMPLE.replace(
        "[\"/bin/echo\", \"Dry run for lint\"]",
        "[\"echo\", \"lint\"]",
    );
    rejected(
        preview(&relative, OPT_IN),
        "invalid functions.testes.commands",
    );
    let missing = EXAMPLE.replace("lint = [\"/bin/echo\", \"Dry run for lint\"]\n", "");
    rejected(preview(&missing, OPT_IN), "missing registered argv");
    let no_deploy = EXAMPLE.replace(
        "\"deploy.production\" = [\"/bin/echo\", \"Dry run for production\"]\n",
        "",
    );
    rejected(preview(&no_deploy, OPT_IN), "missing registered argv");
}
