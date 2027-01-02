//! Provas de uma tarefa, lidas quando a pessoa abre uma etapa: testes, parecer e código.
//!
//! Só leitura. O agente grava em `.git/config` e `.gitattributes`, então o Git roda sem
//! diff externo, textconv, fsmonitor nem hooks, e compara commits sem tocar nos arquivos.
use super::*;
use octryx_core::{
    Event, Participant,
    api::{TaskChecksPayload, TaskVerdictPayload},
    domain::{Severity, VerdictKind},
};
use serde_json::{Value, json};
use std::{
    io::Read,
    process::{Command, Stdio},
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 200;
const MAX_LINES: usize = 400;
const MAX_COLUMNS: usize = 400;
const MAX_TEXT: usize = 32 * 1024;

#[derive(Serialize, Default, Debug)]
pub(super) struct Evidence {
    commit: Option<String>,
    subject: Option<String>,
    /// Ausente quando o Git não conseguiu ler a alteração.
    files: Option<Vec<File>>,
    hidden_files: usize,
    rounds: Vec<Round>,
}
#[derive(Serialize, Debug, PartialEq)]
struct File {
    path: String,
    added: Option<u64>,
    removed: Option<u64>,
    patch: String,
    hidden_lines: usize,
}
#[derive(Serialize, Debug)]
struct Round {
    round: u32,
    passed: bool,
    tests: Vec<Test>,
    outside: Vec<String>,
    sensitive: Vec<String>,
    review: Option<Review>,
}
#[derive(Serialize, Debug)]
struct Test {
    command: String,
    ok: bool,
    code: Option<i32>,
    ms: u64,
    timed_out: bool,
    output: String,
}
#[derive(Serialize, Debug)]
struct Review {
    by: String,
    approved: bool,
    summary: String,
    items: Vec<Item>,
}
#[derive(Serialize, Debug)]
struct Item {
    criterion: u32,
    severity: Severity,
    file: Option<String>,
    issue: String,
    suggestion: Option<String>,
}

/// Texto vindo de agente ou de arquivo: nada invisível ou que inverta a leitura na tela.
fn visible(raw: &str, max: usize) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if out.len() >= max {
            out.push('…');
            break;
        }
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => {}
            '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}' => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

fn is_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["--no-pager", "-c", "core.fsmonitor=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "log.showSignature=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_EXTERNAL_DIFF",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

/// Saída limitada. Passou do limite, o processo para e a parte lida é usada.
fn output(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut child = git(root, args).stdout(Stdio::piped()).spawn().ok()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .is_ok();
    let cut = bytes.len() as u64 == MAX_BYTES;
    if cut || !read {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (read && (cut || status.success())).then_some(bytes)
}

/// `None` quando o Git não sabe responder, por exemplo sem o commit na pasta.
fn integrated(root: &Path, commit: &str) -> Option<bool> {
    if !is_hash(commit) {
        return None;
    }
    let status = git(root, &["merge-base", "--is-ancestor", commit, "HEAD"])
        .stdout(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn changes(root: &Path, base: &str, commit: &str) -> Option<(Vec<File>, usize)> {
    if !is_hash(base) || !is_hash(commit) {
        return None;
    }
    let compare = |format: &[&str]| {
        let mut args = vec!["diff-tree", "-r", "--no-renames", "--no-ext-diff"];
        args.extend(["--no-textconv", "--no-color"]);
        args.extend(format);
        args.extend([base, commit, "--"]);
        output(root, &args)
    };
    let stat = compare(&["--numstat", "-z"])?;
    let patch = compare(&["-p", "-U3"])?;
    let patch = String::from_utf8_lossy(&patch);
    // Linhas de conteúdo começam com espaço, `+`, `-` ou `\`: só cabeçalhos começam com `diff`.
    let mut patches: Vec<Vec<&str>> = Vec::new();
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            patches.push(Vec::new());
        } else if let Some(last) = patches.last_mut() {
            last.push(line);
        }
    }
    let mut patches = patches.into_iter();
    let mut files: Vec<File> = String::from_utf8_lossy(&stat)
        .split('\0')
        .filter_map(|entry| {
            let mut parts = entry.splitn(3, '\t');
            let (added, removed, path) = (parts.next()?, parts.next()?, parts.next()?);
            let lines: Vec<&str> = patches
                .next()
                .unwrap_or_default()
                .into_iter()
                .skip_while(|l| !l.starts_with("@@"))
                .collect();
            let end = lines.len() - usize::from(lines.last() == Some(&""));
            let shown: Vec<String> = lines[..end]
                .iter()
                .take(MAX_LINES)
                .map(|l| visible(l, MAX_COLUMNS))
                .collect();
            Some(File {
                path: visible(path, MAX_COLUMNS),
                added: added.parse().ok(),
                removed: removed.parse().ok(),
                patch: shown.join("\n"),
                hidden_lines: end.saturating_sub(MAX_LINES),
            })
        })
        .collect();
    let hidden = files.len().saturating_sub(MAX_FILES);
    files.truncate(MAX_FILES);
    Some((files, hidden))
}

/// Cada verificação abre uma rodada, e o parecer seguinte pertence a ela.
fn rounds(events: &[Event]) -> (Option<String>, Vec<Round>) {
    let mut commit = None;
    let mut list: Vec<Round> = Vec::new();
    for event in events.iter().filter(|e| e.source == Participant::Core) {
        let payload = event.payload.clone();
        match event.event_type.as_str() {
            "submitted" => {
                if let Some(sent) = payload["commit"].as_str() {
                    commit = Some(sent.to_owned());
                }
            }
            kind @ ("checks.passed" | "checks.failed") => {
                let Ok(p) = serde_json::from_value::<TaskChecksPayload>(payload) else {
                    continue;
                };
                commit = Some(p.commit);
                let text = |l: Vec<String>| l.iter().map(|s| visible(s, MAX_COLUMNS)).collect();
                list.push(Round {
                    round: p.round,
                    passed: kind == "checks.passed",
                    tests: p
                        .results
                        .into_iter()
                        .map(|r| Test {
                            command: visible(&r.command, MAX_TEXT),
                            ok: r.ok,
                            code: r.exit_code,
                            ms: r.duration_ms,
                            timed_out: r.timed_out,
                            output: visible(r.output_tail.trim_matches('\n'), MAX_TEXT),
                        })
                        .collect(),
                    outside: text(p.scope_violations),
                    sensitive: text(p.sensitive_findings),
                    review: None,
                });
            }
            "approved" | "changes_requested" => {
                let Ok(p) = serde_json::from_value::<TaskVerdictPayload>(payload) else {
                    continue;
                };
                if let Some(last) = list.last_mut().filter(|r| r.round == p.round) {
                    last.review = Some(Review {
                        by: visible(&p.reviewer_profile, MAX_COLUMNS),
                        approved: p.verdict.verdict == VerdictKind::Approved,
                        summary: visible(&p.verdict.summary, MAX_TEXT),
                        items: p
                            .verdict
                            .items
                            .into_iter()
                            .map(|i| Item {
                                criterion: i.acceptance_ref,
                                severity: i.severity,
                                file: i.file.map(|f| visible(&f, MAX_COLUMNS)),
                                issue: visible(&i.issue, MAX_TEXT),
                                suggestion: i.suggestion.map(|s| visible(&s, MAX_TEXT)),
                            })
                            .collect(),
                    });
                }
            }
            _ => {}
        }
    }
    (commit, list)
}

fn collect(root: &Path, base: Option<&str>, events: &[Event]) -> Evidence {
    let (commit, rounds) = rounds(events);
    let sent = commit.as_deref().filter(|c| is_hash(c));
    let read = sent.zip(base).and_then(|(c, b)| changes(root, b, c));
    let subject = sent.and_then(|c| output(root, &["show", "-s", "--format=%s", c]));
    let (files, hidden_files) = read.map_or((None, 0), |(f, n)| (Some(f), n));
    Evidence {
        subject: subject.map(|s| visible(String::from_utf8_lossy(&s).trim(), MAX_COLUMNS)),
        commit,
        files,
        hidden_files,
        rounds,
    }
}

/// Marca as tarefas aprovadas cujo commit já está na branch aberta na pasta da execução.
pub(super) async fn mark_integrated(client: &mut ControlClient, mut plan: Value) -> Option<Value> {
    let waiting = |n: &Value| n["ready"] == true && n["commit"].is_string();
    if !plan["nodes"].as_array()?.iter().any(waiting) {
        return None;
    }
    let roots: std::collections::HashMap<String, PathBuf> = list_runs(client)
        .await
        .ok()?
        .into_iter()
        .map(|r| (r.run_id.to_string(), r.workdir))
        .collect();
    let run = plan["run"].as_str().unwrap_or_default().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        for node in plan["nodes"].as_array_mut().into_iter().flatten() {
            if !waiting(node) {
                continue;
            }
            let owner = node["run_id"].as_str().unwrap_or(&run);
            let found = roots
                .get(owner)
                .zip(node["commit"].as_str())
                .and_then(|(root, commit)| integrated(root, commit));
            node["integrated"] = json!(found);
        }
        plan
    })
    .await
    .ok()
}

#[tauri::command]
pub(super) async fn evidence<R: tauri::Runtime>(
    window: tauri::Window<R>,
    run: String,
    task: String,
) -> Result<Evidence, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    timeout(LIMIT, read(&dir, &run, &task))
        .await
        .map_err(|_| "tempo excedido")?
        .map_err(str::to_owned)
}

/// O que um agente pediu para fazer. O registro é anterior à execução: permitido não quer
/// dizer concluído.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Step {
    at: String,
    tool: String,
    text: String,
    action: String,
}
const STEPS: usize = 8;

fn steps(events: &[Event]) -> Vec<Step> {
    events
        .iter()
        .rev()
        .filter(|e| e.source == Participant::Core)
        .filter_map(|e| {
            let text = e.payload["summary"].as_str()?.trim();
            (!text.is_empty()).then(|| Step {
                at: e.ts.to_rfc3339(),
                tool: visible(e.payload["tool"].as_str().unwrap_or_default(), 60),
                text: visible(text, MAX_COLUMNS),
                action: visible(
                    e.payload["decision"]["action"].as_str().unwrap_or_default(),
                    20,
                ),
            })
        })
        .take(STEPS)
        .collect()
}

#[tauri::command]
pub(super) async fn activity<R: tauri::Runtime>(
    window: tauri::Window<R>,
    run: String,
    session: String,
) -> Result<Vec<Step>, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    timeout(LIMIT, recent(&dir, &run, &session))
        .await
        .map_err(|_| "tempo excedido")?
        .map_err(str::to_owned)
}

/// Comando que abre o terminal do agente. A instalação isolada guarda o binário ao lado dos
/// dados, e o `octryx` do PATH pode ser de outra versão.
#[tauri::command]
pub(super) fn attach_command<R: tauri::Runtime>(
    window: tauri::Window<R>,
    session: octryx_core::SessionId,
) -> Result<String, String> {
    let dir = actions::operator(&window).map_err(|_| "operação restrita")?;
    Ok(attach(&dir, session.as_str()))
}

fn attach(dir: &Path, session: &str) -> String {
    let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"));
    let own = dir.parent().map(|p| p.join("bin/octryx"));
    let program = own
        .filter(|p| p.is_file())
        .map_or("octryx".into(), |p| quote(&p));
    format!("{program} attach {session} --data-dir {}", quote(dir))
}

async fn recent(dir: &Path, run: &str, session: &str) -> Result<Vec<Step>, &'static str> {
    let mut client = connect(dir).await.map_err(|_| "daemon indisponível")?;
    // O ID só entra na consulta de eventos depois de encontrado na execução.
    list_runs(&mut client)
        .await
        .map_err(|_| "execuções indisponíveis")?
        .iter()
        .find(|r| r.run_id.as_str() == run)
        .and_then(|r| r.sessions.iter().find(|s| s.as_str() == session))
        .ok_or("agente desconhecido")?;
    let filter = format!("agents.{session}.command_decision");
    let events: Vec<Event> = client
        .call("events.list", json!({"filter":filter,"limit":10_000}))
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or("atividade indisponível")?;
    Ok(steps(&events))
}

async fn read(dir: &Path, run: &str, task: &str) -> Result<Evidence, &'static str> {
    let mut client = connect(dir).await.map_err(|_| "daemon indisponível")?;
    let plan = octryx_client::delivery_plan(&mut client, run, None)
        .await
        .map_err(|_| "execução indisponível")?;
    // O ID só entra na consulta de eventos depois de encontrado no plano da execução.
    let node = plan["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|n| n["id"] == task))
        .ok_or("tarefa desconhecida")?;
    let base = node["base"].as_str().map(str::to_owned);
    let root = list_runs(&mut client)
        .await
        .map_err(|_| "execuções indisponíveis")?
        .into_iter()
        .find(|r| r.run_id.as_str() == run)
        .ok_or("execução indisponível")?
        .workdir;
    let filter = format!("tasks.{task}.>");
    let events: Vec<Event> = client
        .call("events.list", json!({"filter":filter,"limit":10_000}))
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or("provas indisponíveis")?;
    tauri::async_runtime::spawn_blocking(move || collect(&root, base.as_deref(), &events))
        .await
        .map_err(|_| "falha ao ler as provas")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn commit(root: &Path, subject: &str) -> String {
        run(root, &["add", "-A"]);
        run(root, &["commit", "-qm", subject]);
        run(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn reads_changes_without_running_repository_programs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let trap = root.join("executou");
        run(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a b.txt"), "um\n").unwrap();
        let base = commit(root, "base");
        let program = format!("sh -c 'touch \"{}\"'", trap.display());
        for key in ["diff.external", "diff.armadilha.textconv", "core.fsmonitor"] {
            run(root, &["config", key, &program]);
        }
        std::fs::write(root.join(".gitattributes"), "*.txt diff=armadilha\n").unwrap();
        std::fs::write(root.join("a b.txt"), "um\ndois\u{202e}\ndiff --git x\n").unwrap();
        std::fs::write(root.join("bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(root.join("grande.rs"), "x\n".repeat(MAX_LINES + 50)).unwrap();
        let env = ["-c", "core.fsmonitor=false"];
        run(root, &[&env[..], &["add", "-A"]].concat());
        run(root, &[&env[..], &["commit", "-qm", "mudança"]].concat());
        let head = run(root, &["rev-parse", "HEAD"]);
        let _ = std::fs::remove_file(&trap);

        let (files, hidden) = changes(root, &base, &head).unwrap();
        assert!(!trap.exists(), "o repositório executou um programa");
        assert_eq!(hidden, 0);
        let find = |p: &str| files.iter().find(|f| f.path == p).unwrap();
        let text = find("a b.txt");
        assert_eq!((text.added, text.removed), (Some(2), Some(0)));
        assert!(text.patch.starts_with("@@"));
        assert!(text.patch.contains("+dois\\u{202e}"));
        assert!(text.patch.contains("+diff --git x"));
        assert_eq!(find("bin").added, None);
        let long = find("grande.rs");
        assert_eq!(long.patch.lines().count(), MAX_LINES);
        assert_eq!(long.hidden_lines, 51);

        assert_eq!(integrated(root, &head), Some(true));
        run(root, &["checkout", "-q", "-b", "outra", &base]);
        assert_eq!(integrated(root, &head), Some(false));
        assert_eq!(integrated(root, &"0".repeat(40)), None);
        assert_eq!(integrated(root, "--help"), None);
        assert!(changes(root, "--output=x", &head).is_none());
    }

    fn event(source: &str, kind: &str, payload: Value) -> Event {
        serde_json::from_value(json!({
            "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","subject":format!("tasks.t-1.{kind}"),
            "type":kind,"source":source,"ts":"2027-01-01T10:00:00Z","payload":payload
        }))
        .unwrap()
    }

    #[test]
    fn attach_uses_the_installation_that_owns_the_data() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("d'água");
        let text = attach(&data, "sess-1");
        assert!(text.starts_with("octryx attach sess-1 --data-dir '"));
        assert!(text.ends_with(r"d'\''água'"));
        std::fs::create_dir(home.path().join("bin")).unwrap();
        std::fs::write(home.path().join("bin/octryx"), "").unwrap();
        assert!(attach(&data, "sess-1").contains("/bin/octryx' attach sess-1"));
    }

    #[test]
    fn recent_steps_come_from_the_daemon_newest_first() {
        let step = |source: &str, text: &str, action: &str| {
            event(
                source,
                "command_decision",
                json!({"tool":"run_command","summary":text,"decision":{"action":action}}),
            )
        };
        let mut list: Vec<Event> = (0..20)
            .map(|i| step("core", &format!("passo {i}"), "allow"))
            .collect();
        list.push(step("core", "git checkout a\u{202e} -- b", "ask"));
        list.push(step("core", " ", "allow"));
        list.push(step("sess-w", "forjado", "allow"));
        let found = steps(&list);
        assert_eq!(found.len(), STEPS);
        assert_eq!(found[0].text, "git checkout a\\u{202e} -- b");
        assert_eq!(found[0].action, "ask");
        assert_eq!(found[1].text, "passo 19");
    }

    #[test]
    fn each_round_keeps_its_own_tests_and_review() {
        let checks = |round: u32, commit: &str, ok: bool| {
            json!({"round":round,"commit":commit,"scope_violations":[],"sensitive_findings":[],
                "diff_hash":"h","failure_signature":null,"results":[{"command":"cargo test",
                "ok":ok,"exit_code":i32::from(!ok),"duration_ms":12,"output_tail":"fim\u{7}"}]})
        };
        let verdict = |round: u32, kind: &str| {
            json!({"round":round,"reviewer_profile":"auditor","attempts":1,
                "verdict":{"verdict":kind,"summary":"ok","items":[]}})
        };
        let list = [
            event("core", "checks.failed", checks(1, "aaa", false)),
            event("core", "checks.passed", checks(2, "bbb", true)),
            event("core", "changes_requested", verdict(2, "changes_requested")),
            event("core", "checks.passed", checks(3, "ccc", true)),
            // Um agente não pode aprovar o próprio trabalho publicando um evento parecido.
            event("sess-w", "approved", verdict(3, "approved")),
        ];
        let (commit, rounds) = rounds(&list);
        assert_eq!(commit.as_deref(), Some("ccc"));
        assert_eq!(rounds.len(), 3);
        assert!(!rounds[0].passed && rounds[0].review.is_none());
        assert_eq!(rounds[0].tests[0].output, "fim\u{fffd}");
        assert!(!rounds[1].review.as_ref().unwrap().approved);
        assert!(rounds[2].passed && rounds[2].review.is_none());
    }
}
