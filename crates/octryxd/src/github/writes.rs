use super::{
    Request, Result, api, denied, invalid, origin,
    transport::{git, push},
    unavailable,
};
use serde::Serialize;
use serde_json::json;
use std::path::Path;

#[derive(Serialize, PartialEq, Debug)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Operation {
    Push {
        branch: String,
        sha: String,
    },
    CreatePr {
        branch: String,
        sha: String,
        base: String,
        title: String,
        body: String,
    },
    Merge {
        number: u64,
        sha: String,
        base: String,
    },
    Tag {
        tag: String,
        sha: String,
    },
    Release {
        tag: String,
        sha: String,
        title: String,
        body: String,
    },
}

pub(super) fn hash(s: &str) -> Result<String> {
    if s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(s.to_ascii_lowercase())
    } else {
        Err(invalid("informe SHA completo de 40 caracteres"))
    }
}

pub(super) fn reference(name: &str) -> Result<String> {
    if name.len() > 128
        || name.starts_with('-')
        || name.contains("..")
        || name
            .split('/')
            .any(|s| s.is_empty() || s.starts_with('.') || s.ends_with('.') || s.ends_with(".lock"))
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
    {
        return Err(invalid("nome de referência Git inválido"));
    }
    Ok(name.into())
}

pub(super) fn safe(text: &str) -> bool {
    !text.chars().any(|c| {
        (c.is_control() && c != '\n') || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }) && octryx_checks::sanitize_text(text) == text
        && !text.contains("github_pat_")
}

fn description(p: &Request) -> Result<(String, String)> {
    let title = p.title.as_deref().unwrap_or_default();
    let body = p.body.as_deref().unwrap_or_default();
    if title.trim().is_empty()
        || title.contains('\n')
        || title.len() > 200
        || body.len() > 4096
        || !safe(title)
        || !safe(body)
    {
        return Err(invalid(
            "revise título e descrição, tamanho ou possível dado sensível",
        ));
    }
    Ok((title.into(), body.into()))
}

pub(super) async fn local(dir: &Path) -> Result<(String, String)> {
    let branch = git(dir, &["symbolic-ref", "--short", "HEAD"]).await?;
    let sha = git(dir, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    Ok((reference(&branch)?, hash(&sha)?))
}

async fn default_branch(repo: &str) -> Result<String> {
    let data = api(repo, "GET", "", None).await?;
    if !data["full_name"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(repo))
    {
        return Err(denied());
    }
    reference(data["default_branch"].as_str().ok_or_else(unavailable)?)
}

async fn merge_request(repo: &str, number: u64) -> Result<Operation> {
    let pr = api(repo, "GET", &format!("/pulls/{number}"), None).await?;
    if pr["number"] != number || pr["state"] != "open" || pr["draft"] != false {
        return Err(denied());
    }
    Ok(Operation::Merge {
        number,
        sha: hash(pr["head"]["sha"].as_str().ok_or_else(unavailable)?)?,
        base: reference(pr["base"]["ref"].as_str().ok_or_else(unavailable)?)?,
    })
}

pub(super) async fn prepare(p: &Request, dir: &Path, repo: &str) -> Result<Operation> {
    let action = p.action.as_str();
    if (action != "merge" && p.number.is_some())
        || (!matches!(action, "tag" | "release") && (p.tag.is_some() || p.target.is_some()))
        || (!matches!(action, "create_pr" | "release") && (p.title.is_some() || p.body.is_some()))
    {
        return Err(invalid("campos incompatíveis com a operação"));
    }
    match action {
        "push" | "create_pr" => {
            let (branch, sha) = local(dir).await?;
            if matches!(branch.as_str(), "main" | "master" | "HEAD") {
                return Err(denied());
            }
            let base = default_branch(repo).await?;
            if branch == base {
                return Err(denied());
            }
            if action == "push" {
                Ok(Operation::Push { branch, sha })
            } else {
                let (title, body) = description(p)?;
                Ok(Operation::CreatePr {
                    branch,
                    sha,
                    base,
                    title,
                    body,
                })
            }
        }
        "merge" => {
            merge_request(
                repo,
                p.number
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("informe number da PR"))?,
            )
            .await
        }
        "tag" | "release" => {
            let tag = reference(p.tag.as_deref().unwrap_or_default())?;
            if tag.contains('/') {
                return Err(invalid("tag inválida"));
            }
            let sha = hash(p.target.as_deref().unwrap_or_default())?;
            if action == "tag" {
                Ok(Operation::Tag { tag, sha })
            } else {
                let (title, body) = description(p)?;
                Ok(Operation::Release {
                    tag,
                    sha,
                    title,
                    body,
                })
            }
        }
        _ => Err(invalid("operação GitHub desconhecida")),
    }
}

impl Operation {
    pub(super) fn preview(&self, repo: &str) -> Result<String> {
        let data = json!({"repository":repo,"operation":self}).to_string();
        if data.len() > 12000 || !safe(&data) {
            return Err(denied());
        }
        Ok(data)
    }

    pub(super) async fn execute(
        &self,
        dir: &Path,
        repo: &str,
        guard: impl Fn() -> Result<()>,
    ) -> Result<String> {
        origin(dir, repo).await?;
        guard()?;
        match self {
            Self::Push { branch, sha } => {
                if &default_branch(repo).await? == branch
                    || local(dir).await? != (branch.clone(), sha.clone())
                {
                    return Err(denied());
                }
                guard()?;
                push(dir, repo, sha, branch).await?;
                Ok(format!("push confirmado · {sha}"))
            }
            Self::CreatePr {
                branch,
                sha,
                base,
                title,
                body,
            } => {
                let head = api(repo, "GET", &format!("/git/ref/heads/{branch}"), None).await?;
                if head["object"]["sha"].as_str() != Some(sha.as_str()) {
                    return Err(denied());
                }
                guard()?;
                let pr = api(
                    repo,
                    "POST",
                    "/pulls",
                    Some(json!({"head":branch,"base":base,"title":title,"body":body})),
                )
                .await?;
                Ok(format!(
                    "PR #{} criada",
                    pr["number"].as_u64().ok_or_else(unavailable)?
                ))
            }
            Self::Merge { number, sha, .. } => {
                if &merge_request(repo, *number).await? != self {
                    return Err(denied());
                }
                guard()?;
                let response = api(
                    repo,
                    "PUT",
                    &format!("/pulls/{number}/merge"),
                    Some(json!({"sha":sha,"merge_method":"merge"})),
                )
                .await?;
                if response["merged"] != true {
                    return Err(unavailable());
                }
                Ok(format!("PR #{number} integrada"))
            }
            Self::Tag { tag, sha } => {
                let reference = format!("refs/tags/{tag}");
                let res = api(
                    repo,
                    "POST",
                    "/git/refs",
                    Some(json!({"ref":reference,"sha":sha})),
                )
                .await?;
                if res["ref"] != reference || res["object"]["sha"].as_str() != Some(sha) {
                    return Err(unavailable());
                }
                Ok(format!("tag {tag} criada"))
            }
            Self::Release {
                tag,
                sha,
                title,
                body,
            } => {
                let reference = api(repo, "GET", &format!("/git/ref/tags/{tag}"), None).await?;
                let mut object = &reference["object"];
                let annotated;
                if object["type"] == "tag" {
                    let tag_sha = hash(object["sha"].as_str().ok_or_else(denied)?)?;
                    annotated = api(repo, "GET", &format!("/git/tags/{tag_sha}"), None).await?;
                    object = &annotated["object"];
                }
                if object["type"] != "commit" || object["sha"].as_str() != Some(sha) {
                    return Err(denied());
                }
                guard()?;
                let result = api(
                    repo,
                    "POST",
                    "/releases",
                    Some(json!({"tag_name":tag,"target_commitish":sha,"name":title,"body":body})),
                )
                .await?;
                if result["id"].as_u64().is_none() {
                    return Err(unavailable());
                }
                Ok(format!("release {tag} publicada"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_ref_and_sha() {
        for bad in [
            "-f",
            "a..b",
            "a//b",
            "test.lock",
            "bad\nref",
            "/main",
            "feature?x",
            "feature#1",
            "a@{b}",
        ] {
            assert!(reference(bad).is_err())
        }
        assert!(reference("feat/issue-4").is_ok());
        assert!(hash("main").is_err());
        assert!(hash(&"a".repeat(40)).is_ok());
        assert!(!safe("fake\u{1b}control"));
        assert!(!safe(&format!("ghp_{}", "z".repeat(38))));
    }
    #[test]
    fn approval_pins_operation() {
        let op = Operation::Tag {
            tag: "v1".into(),
            sha: "a".repeat(40),
        };
        let value: serde_json::Value =
            serde_json::from_str(&op.preview("example/repo").unwrap()).unwrap();
        assert_eq!(value["operation"]["sha"], "a".repeat(40));
        assert_eq!(value["repository"], "example/repo");
    }
}
