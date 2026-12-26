use super::{writes::Operation, *};
use std::{cell::RefCell, collections::VecDeque};

tokio::task_local! {
    pub(super) static EXCHANGES:RefCell<VecDeque<(Value,Value)>>;
}

#[test]
fn reject_unscoped_repositories() {
    for text in [
        "",
        "owner/",
        "owner/..",
        "owner/repo.git",
        "-opt/repo",
        "org/repo/other",
        "org/r?x",
        "org/r#x",
        "org/a%2Fb",
        "a/b\n",
    ] {
        assert!(!valid_repo(text));
    }
    assert!(valid_repo("sample-org/app.test"));
}

#[tokio::test]
async fn approved_writes_pin_the_repository_and_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "git@github.com:example/repo.git"],
    ] {
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let sha = "a".repeat(40);
    let repo = "example/repo";
    let queue = VecDeque::from([
        (
            json!([repo, "GET", "/pulls/7", null]),
            json!({"number":7,"state":"open","draft":false,"head":{"sha":sha},"base":{"ref":"main"}}),
        ),
        (
            json!([repo,"PUT","/pulls/7/merge",{"sha":sha,"merge_method":"merge"}]),
            json!({"merged":true}),
        ),
        (
            json!([repo,"POST","/git/refs",{"ref":"refs/tags/v1","sha":sha}]),
            json!({"ref":"refs/tags/v1","object":{"sha":sha}}),
        ),
        (
            json!([repo, "GET", "/git/ref/tags/v1", null]),
            json!({"object":{"type":"commit","sha":sha}}),
        ),
        (
            json!([repo,"POST","/releases",{"tag_name":"v1","target_commitish":sha,"name":"Title","body":"Body"}]),
            json!({"id":1}),
        ),
        (
            json!([repo, "GET", "/git/ref/heads/feature", null]),
            json!({"object":{"sha":sha}}),
        ),
        (
            json!([repo,"POST","/pulls",{"head":"feature","base":"main","title":"Title","body":"Body"}]),
            json!({"number":8}),
        ),
        (
            json!([repo, "GET", "/git/ref/tags/v1", null]),
            json!({"object":{"type":"commit","sha":"b".repeat(40)}}),
        ),
        (
            json!([repo, "GET", "/pulls/7", null]),
            json!({"number":7,"state":"open","draft":false,"head":{"sha":"c".repeat(40)},"base":{"ref":"main"}}),
        ),
    ]);
    EXCHANGES
        .scope(RefCell::new(queue), async {
            let merge = Operation::Merge {
                number: 7,
                sha: sha.clone(),
                base: "main".into(),
            };
            let tag = Operation::Tag {
                tag: "v1".into(),
                sha: sha.clone(),
            };
            let release = Operation::Release {
                tag: "v1".into(),
                sha: sha.clone(),
                title: "Title".into(),
                body: "Body".into(),
            };
            let pr = Operation::CreatePr {
                branch: "feature".into(),
                sha,
                base: "main".into(),
                title: "Title".into(),
                body: "Body".into(),
            };
            assert!(tag.execute(dir, repo, || Err(denied())).await.is_err());
            for op in [&merge, &tag, &release, &pr] {
                op.execute(dir, repo, || Ok(())).await.unwrap();
            }
            for op in [&release, &merge] {
                assert!(op.execute(dir, repo, || Ok(())).await.is_err());
            }
            EXCHANGES.with(|q| assert!(q.borrow().is_empty()));
        })
        .await;
}
