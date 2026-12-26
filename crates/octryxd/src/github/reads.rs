//! Leituras com rotas fixas. Não encaminhe logs, corpos ou URLs fornecidas pelo GitHub.
use crate::SessionError;
use serde_json::{Value, json};

type Response = Result<Value, SessionError>;

fn invalid() -> SessionError {
    SessionError::Guardrail("Resposta inesperada do GitHub".into())
}

fn number(value: &Value) -> Result<u64, SessionError> {
    value.as_u64().filter(|&n| n > 0).ok_or_else(invalid)
}

fn items(value: &Value) -> Result<impl Iterator<Item = &Value>, SessionError> {
    Ok(value.as_array().ok_or_else(invalid)?.iter().take(10))
}

fn title(value: &Value) -> Result<String, SessionError> {
    let text = value.as_str().ok_or_else(invalid)?;
    let sanitized = octryx_checks::sanitize_text(text);
    if sanitized.contains("github_pat_") {
        return Ok("[redacted]".into());
    }
    Ok(sanitized
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(96)
        .collect())
}

fn ticket(value: &Value, id: Option<u64>) -> Response {
    let n = number(&value["number"])?;
    if id.is_some_and(|expected| expected != n)
        || !matches!(value["state"].as_str(), Some("open" | "closed"))
    {
        return Err(invalid());
    }
    Ok(json!({"number":n,"state":value["state"],"untrusted_title":title(&value["title"])?}))
}

fn state(value: &Value, id: Option<u64>) -> Response {
    let n = number(&value["id"])?;
    let status = value["status"].as_str().ok_or_else(invalid)?;
    if id.is_some_and(|expected| expected != n)
        || !matches!(
            status,
            "queued" | "in_progress" | "completed" | "waiting" | "pending" | "requested"
        )
        || !value
            .as_object()
            .is_some_and(|obj| obj.contains_key("conclusion"))
    {
        return Err(invalid());
    }
    match value["conclusion"].as_str() {
        Some(
            "success" | "failure" | "cancelled" | "timed_out" | "action_required" | "neutral"
            | "skipped" | "stale" | "startup_failure" | "blocked",
        ) if status == "completed" => (),
        None if status != "completed" && value["conclusion"].is_null() => (),
        _ => return Err(invalid()),
    }
    Ok(json!({"id":n,"status":status,"conclusion":value["conclusion"]}))
}

// O identificador do check pode divergir do job. Só aproveitamos o número,
// nunca seguimos a URL da resposta nem aceitamos troca de repositório.
fn check_id(repo: &str, value: &Value) -> Option<u64> {
    let (prefix, id) = value.as_str()?.rsplit_once('/')?;
    if !prefix.eq_ignore_ascii_case(&format!("https://api.github.com/repos/{repo}/check-runs")) {
        return None;
    }
    id.parse().ok().filter(|&n| n > 0)
}

fn annotations(data: &Value) -> Response {
    let mut failures = Vec::new();
    for row in items(data)? {
        if row["annotation_level"] != "failure" {
            continue;
        }
        let path = row["path"].as_str().ok_or_else(invalid)?;
        if path.len() > 160
            || path.contains("github_pat_")
            || octryx_checks::sanitize_text(path) != path
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !path
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        {
            continue;
        }
        failures.push(json!({"untrusted_path":path,"line":number(&row["start_line"])?}));
    }
    Ok(Value::Array(failures))
}

async fn logs(repo: &str, id: u64) -> Response {
    let job = super::api(repo, "GET", &format!("/actions/jobs/{id}"), None).await?;
    let mut out = state(&job, Some(id))?;
    let run = number(&job["run_id"])?;
    out["url"] = json!(format!(
        "https://github.com/{repo}/actions/runs/{run}/job/{id}"
    ));
    let failed = job["steps"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|step| step["conclusion"] == "failure")
        .take(10)
        .map(|step| number(&step["number"]))
        .collect::<Result<Vec<_>, _>>()?;
    out["failed_steps"] = json!(failed);
    if let Some(check) = check_id(repo, &job["check_run_url"]) {
        let path = format!("/check-runs/{check}/annotations?per_page=10");
        out["annotations"] = annotations(&super::api(repo, "GET", &path, None).await?)?;
    }
    Ok(out)
}

pub(super) async fn read(repo: &str, action: &str, id: Option<u64>) -> Response {
    if id == Some(0) {
        return Err(SessionError::InvalidParams(
            "number deve ser positivo".into(),
        ));
    }
    match (action, id) {
        ("prs" | "issues", _) => {
            let path = if action == "prs" { "/pulls" } else { "/issues" };
            let suffix = match id {
                Some(n) => format!("{path}/{n}"),
                None => format!("{path}?state=open&per_page=10"),
            };
            let data = super::api(repo, "GET", &suffix, None).await?;
            let is_issue = |row: &Value| action != "issues" || row["pull_request"].is_null();
            if id.is_some() {
                if !is_issue(&data) {
                    return Err(SessionError::InvalidParams(
                        "O número informado é de um PR".into(),
                    ));
                }
                return ticket(&data, id);
            }
            let rows = items(&data)?
                .filter(|row| is_issue(row))
                .map(|row| ticket(row, None))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"items":rows}))
        }
        ("ci", None) => {
            let data = super::api(repo, "GET", "/actions/runs?per_page=10", None).await?;
            let runs = items(&data["workflow_runs"])?
                .map(|row| {
                    let mut run = state(row, None)?;
                    run["untrusted_name"] = json!(title(&row["name"])?);
                    Ok(run)
                })
                .collect::<Result<Vec<_>, SessionError>>()?;
            Ok(json!({"runs":runs}))
        }
        ("ci", Some(n)) => {
            let path = format!("/actions/runs/{n}");
            let data = super::api(repo, "GET", &path, None).await?;
            let mut run = state(&data, id)?;
            if run["status"] == "completed" && run["conclusion"] != "success" {
                let data =
                    super::api(repo, "GET", &format!("{path}/jobs?per_page=10"), None).await?;
                let jobs = items(&data["jobs"])?
                    .map(|job| {
                        if number(&job["run_id"])? != n {
                            return Err(invalid());
                        }
                        state(job, None)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                run["jobs"] = json!(jobs);
            }
            Ok(run)
        }
        ("logs", Some(n)) => logs(repo, n).await,
        _ => Err(SessionError::InvalidParams(
            "Leitura do GitHub inválida ou sem number".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_excludes_body_and_limits_user_text() {
        let pr = json!({"number":1,"state":"open","title":format!("\n\u{202e}{}", "a".repeat(150)), "body":"private"});
        let out = ticket(&pr, Some(1)).unwrap();
        assert_eq!(out["untrusted_title"], "a".repeat(96));
        assert!(!out.to_string().contains("private"));
        assert!(ticket(&pr, Some(2)).is_err());
    }

    #[test]
    fn watch_rejects_unexpected_or_inconsistent_status() {
        let mut run = json!({"id":7,"status":"in_progress","conclusion":null});
        assert!(state(&run, Some(7)).is_ok());
        assert!(state(&run, Some(8)).is_err());
        run["conclusion"] = json!("failure");
        assert!(state(&run, None).is_err());
        run["status"] = json!("completed");
        assert_eq!(state(&run, None).unwrap()["conclusion"], "failure");
        run["conclusion"] = json!("user content");
        assert!(state(&run, None).is_err());
    }

    #[test]
    fn annotations_stay_local_and_exclude_messages() {
        let url = json!("https://api.github.com/repos/one/repo/check-runs/5");
        assert_eq!(check_id("ONE/repo", &url), Some(5));
        assert_eq!(check_id("two/repo", &url), None);
        assert_eq!(
            check_id(
                "one/repo",
                &json!("https://elsewhere/repos/one/repo/check-runs/5")
            ),
            None
        );
        let data = json!([
            {"annotation_level":"failure","path":"src/lib.rs","start_line":8,"message":"private"},
            {"annotation_level":"failure","path":"../config","start_line":1},
            {"annotation_level":"warning","path":"x","start_line":1}
        ]);
        assert_eq!(
            annotations(&data).unwrap(),
            json!([{"untrusted_path":"src/lib.rs","line":8}])
        );
    }
}
