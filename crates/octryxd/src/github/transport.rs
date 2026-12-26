use super::{Result, denied, unavailable};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

// O ambiente não vem do cliente nem do diretório do projeto.
pub(super) fn command(program: &str, dir: &Path, authenticated: bool) -> Command {
    let mut c = Command::new(program);
    c.env_clear()
        .current_dir(dir)
        .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if authenticated {
        for key in [
            "HOME",
            "XDG_CONFIG_HOME",
            "GH_CONFIG_DIR",
            "GH_TOKEN",
            "GITHUB_TOKEN",
        ] {
            if let Some(value) = std::env::var_os(key) {
                c.env(key, value);
            }
        }
    }
    c
}

pub(super) async fn run(c: &mut Command, body: Option<Value>, secs: u64) -> Result<Vec<u8>> {
    if body.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.spawn().map_err(|_| unavailable())?;
    let operation = async {
        if let Some(value) = body {
            let mut input = child.stdin.take().ok_or_else(unavailable)?;
            input
                .write_all(value.to_string().as_bytes())
                .await
                .map_err(|_| unavailable())?;
        }
        let mut bytes = Vec::new();
        const LIMIT: u64 = 2 * 1024 * 1024;
        child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| unavailable())?;
        if bytes.len() as u64 > LIMIT || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(unavailable());
        }
        Ok(bytes)
    };
    tokio::time::timeout(Duration::from_secs(secs), operation)
        .await
        .map_err(|_| unavailable())?
}

pub(super) async fn api(
    repo: &str,
    method: &str,
    suffix: &str,
    body: Option<Value>,
) -> Result<Value> {
    #[cfg(test)]
    if let Ok(response) = super::tests::EXCHANGES.try_with(|queue| {
        let mut q = queue.borrow_mut();
        let (expected, response) = q.pop_front().expect("unexpected GitHub request");
        assert_eq!(expected, serde_json::json!([repo, method, suffix, body]));
        response
    }) {
        return Ok(response);
    }
    let mut c = command("gh", Path::new("/"), true);
    c.args(["api", "--hostname", "github.com", "--method", method]);
    if body.is_some() {
        c.args(["--input", "-"]);
    }
    c.arg(format!("/repos/{repo}{suffix}"));
    serde_json::from_slice(&run(&mut c, body, 25).await?).map_err(|_| unavailable())
}

pub(super) async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut c = command("git", dir, false);
    c.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ])
    .args(args);
    let mut s = String::from_utf8(run(&mut c, None, 10).await?).map_err(|_| denied())?;
    if s.ends_with('\n') {
        s.pop();
    }
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(denied());
    }
    Ok(s)
}

fn matches_remote(url: &str, repo: &str) -> bool {
    [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .any(|prefix| {
        url.strip_prefix(prefix).is_some_and(|path| {
            path.strip_suffix(".git")
                .unwrap_or(path)
                .eq_ignore_ascii_case(repo)
        })
    })
}

pub(super) async fn origin(dir: &Path, repo: &str) -> Result<()> {
    let url = git(
        dir,
        &[
            "config",
            "--local",
            "--no-includes",
            "--get-all",
            "remote.origin.url",
        ],
    )
    .await
    .map_err(|_| denied())?;
    if !matches_remote(&url, repo) {
        return Err(denied());
    }
    Ok(())
}

// A configuração local (helpers, pushUrl, hooks e regras insteadOf) nunca
// participa do transporte autenticado. O repositório temporário só lê objetos.
pub(super) async fn push(dir: &Path, repo: &str, sha: &str, branch: &str) -> Result<()> {
    let objects = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )
    .await?;
    if !Path::new(&objects).is_absolute() || objects.contains(':') {
        return Err(denied());
    }
    let temp = tempfile::tempdir().map_err(|_| unavailable())?;
    run(
        command("git", temp.path(), false).args(["init", "--bare", "--template="]),
        None,
        10,
    )
    .await?;
    let mut c = command("git", temp.path(), true);
    c.env("GIT_ALTERNATE_OBJECT_DIRECTORIES",objects)
        .args(["-c","core.hooksPath=/dev/null","-c","http.followRedirects=false","-c","credential.helper=",
            "-c","credential.helper=!f() { if test \"$1\" = get; then gh auth git-credential get; fi; }; f",
            "push","--no-follow-tags","--"])
        .arg(format!("https://github.com/{repo}.git")).arg(format!("{sha}:refs/heads/{branch}"));
    run(&mut c, None, 90).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_is_exact() {
        for url in [
            "git@github.com:Org/repo.git",
            "https://github.com/org/repo",
            "ssh://git@github.com/org/repo.git",
        ] {
            assert!(matches_remote(url, "org/repo"))
        }
        for url in [
            "https://github.com.evil/org/repo",
            "git@github.com:org/other.git",
            "https://github.com/org/repo.git?x",
            "file:///org/repo",
        ] {
            assert!(!matches_remote(url, "org/repo"))
        }
    }
    #[tokio::test]
    async fn closed_errors_and_bounded_output() {
        for args in [
            vec!["-c", "echo private >&2; exit 1"],
            vec!["-c", "head -c 2097153 /dev/zero"],
        ] {
            let mut c = command("sh", Path::new("/"), false);
            let err = run(c.args(args), None, 5).await.unwrap_err().to_string();
            assert!(!err.contains("private"));
        }
    }
}
