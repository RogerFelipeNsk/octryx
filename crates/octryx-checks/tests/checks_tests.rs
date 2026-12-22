use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use octryx_checks::{
    ChecksRequest, compute_diff_hash, failure_signature, hash_normalized_diff, run_checks,
    run_command_with_timeout, scan_sensitive_files, validate_scope,
};
use octryx_core::config::ChecksConfig;
use tempfile::TempDir;

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("falha ao executar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    git_in(dir, &["init", "--quiet", "-b", "main"]);
    git_in(dir, &["config", "user.name", "Octryx Test"]);
    git_in(dir, &["config", "user.email", "octryx@example.com"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    git_in(dir, &["add", "src/lib.rs"]);
    git_in(dir, &["commit", "--quiet", "-m", "initial"]);
    git_in(dir, &["checkout", "--quiet", "-b", "octryx/worker-1"]);
}

#[test]
fn command_timeout_kills_process_group_and_marks_timed_out() {
    let tmp = TempDir::new().unwrap();
    let started = Instant::now();
    let res = run_command_with_timeout(
        tmp.path(),
        "echo starting; sleep 10",
        Duration::from_millis(150),
        10,
    )
    .unwrap();
    let elapsed = started.elapsed();

    assert!(res.timed_out, "deveria marcar timed_out=true");
    assert!(!res.ok, "timeout deve resultar em ok=false");
    assert_eq!(res.exit_code, None);
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout demorou demais ({elapsed:?}), possível vazamento de subprocesso"
    );
}

#[test]
fn command_output_tail_limits_lines_and_sanitizes_secrets() {
    let tmp = TempDir::new().unwrap();
    let sample_mail = ["alice", "acme.org"].join("@");
    let res = run_command_with_timeout(
        tmp.path(),
        &format!("printf 'l1\\nl2\\ncontact {sample_mail}\\nl4\\n' && exit 1"),
        Duration::from_secs(5),
        2,
    )
    .unwrap();

    assert!(!res.ok);
    assert_eq!(res.exit_code, Some(1));
    assert!(!res.timed_out);
    assert!(
        !res.output_tail.contains("l1") && !res.output_tail.contains("l2"),
        "output_tail deveria conter apenas as 2 últimas linhas: {:?}",
        res.output_tail
    );
    assert!(res.output_tail.contains("<redacted:[email]>"));
    assert!(!res.output_tail.contains(&sample_mail));
}

#[test]
fn scope_validation_detects_files_outside_allowed_paths() {
    let files = vec![
        "src/lib.rs".to_string(),
        "src/nested/mod.rs".to_string(),
        "docs/secret.md".to_string(),
        "Cargo.toml".to_string(),
    ];
    let allowed = vec!["src/**".to_string()];
    let violations = validate_scope(&files, &allowed).unwrap();
    assert_eq!(violations, vec!["docs/secret.md", "Cargo.toml"]);
}

#[test]
fn sensitive_scan_flags_personal_email_and_allows_example_and_binary() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/ok.rs"),
        "let mail = \"dev@example.com\";\nlet p = \"/Users/example/proj\";\n",
    )
    .unwrap();
    let personal_mail = ["realperson", "acme.org"].join("@");
    fs::write(
        tmp.path().join("src/leak.rs"),
        format!("let line1 = 1;\nlet owner = \"{personal_mail}\";\n"),
    )
    .unwrap();
    let mut bin_bytes = vec![0x00, 0x01];
    bin_bytes.extend_from_slice(personal_mail.as_bytes());
    fs::write(tmp.path().join("src/bin.dat"), bin_bytes).unwrap();

    let findings = scan_sensitive_files(
        tmp.path(),
        &[
            "src/ok.rs".to_string(),
            "src/leak.rs".to_string(),
            "src/bin.dat".to_string(),
            "src/deleted.rs".to_string(),
        ],
    )
    .unwrap();

    assert_eq!(findings, vec!["src/leak.rs:2 [email]"]);
}

/// Os hashes ficam gravados no log e são comparados entre rodadas: o formato não pode mudar.
#[test]
fn diff_hash_matches_known_sha256_vectors() {
    assert_eq!(
        hash_normalized_diff(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hash_normalized_diff("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn diff_hash_and_failure_signature_are_stable_across_irrelevant_changes() {
    let diff_a = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn x() -> i32 { 1 }
+pub fn x() -> i32 { 2 }
";
    let diff_b = "\
diff --git a/src/lib.rs b/src/lib.rs
index aaaaaaa..bbbbbbb 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn x() -> i32 { 1 }
+pub fn   x()   ->   i32 {   2   }
";
    let diff_c = "\
diff --git a/src/lib.rs b/src/lib.rs
index aaaaaaa..bbbbbbb 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn x() -> i32 { 1 }
+pub fn x() -> i32 { 3 }
";

    assert_eq!(hash_normalized_diff(diff_a), hash_normalized_diff(diff_b));
    assert_ne!(hash_normalized_diff(diff_a), hash_normalized_diff(diff_c));

    let err_a = "\
2026-11-20T15:30:00-03:00 error[E0308]: mismatched types
  --> /tmp/run-123/src/lib.rs:42:10
  finished in 0.45s";
    let err_b = "\
2026-11-21T09:12:59Z error[E0308]: mismatched types
  --> /private/var/folders/ab/cdef/T/.tmpXYZ/src/lib.rs:99:3
  finished in 1.23s";
    let err_c = "error[E0425]: cannot find value `foo` in this scope";

    assert_eq!(
        failure_signature("cargo test", err_a),
        failure_signature("cargo test", err_b)
    );
    assert_ne!(
        failure_signature("cargo test", err_a),
        failure_signature("cargo test", err_c)
    );
    assert_ne!(
        failure_signature("cargo test", err_a),
        failure_signature("cargo clippy", err_a)
    );
}

#[test]
fn run_checks_enforces_order_scope_then_sensitive_then_commands() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // 1. Violação de escopo: altera README.md fora de src/** e não deve rodar o comando.
    let marker = repo.join("command_ran.txt");
    fs::write(repo.join("README.md"), "fora do escopo\n").unwrap();
    git_in(repo, &["add", "README.md"]);
    git_in(repo, &["commit", "--quiet", "-m", "out of scope"]);
    let commit1 = git_in(repo, &["rev-parse", "HEAD"]);

    let outcome1 = run_checks(&ChecksRequest {
        workdir: repo.to_path_buf(),
        base_ref: "main".to_string(),
        commit: commit1,
        round: 1,
        allowed_paths: vec!["src/**".to_string()],
        commands: vec![format!("touch {}", marker.display())],
        config: ChecksConfig::default(),
    })
    .unwrap();

    assert!(!outcome1.passed);
    assert_eq!(outcome1.payload.scope_violations, vec!["README.md"]);
    assert!(outcome1.payload.results.is_empty());
    assert!(outcome1.payload.failure_signature.is_some());
    assert!(
        !marker.exists(),
        "comando não deveria rodar após falha de escopo"
    );

    // 2. Dentro do escopo, mas com e-mail pessoal no arquivo alterado.
    git_in(repo, &["reset", "--hard", "HEAD~1"]);
    let leak_mail = ["leak", "acme.org"].join("@");
    fs::write(
        repo.join("src/lib.rs"),
        format!("pub fn owner() -> &'static str {{ \"{leak_mail}\" }}\n"),
    )
    .unwrap();
    git_in(repo, &["add", "src/lib.rs"]);
    git_in(repo, &["commit", "--quiet", "-m", "sensitive leak"]);
    let commit2 = git_in(repo, &["rev-parse", "HEAD"]);

    let outcome2 = run_checks(&ChecksRequest {
        workdir: repo.to_path_buf(),
        base_ref: "main".to_string(),
        commit: commit2.clone(),
        round: 1,
        allowed_paths: vec!["src/**".to_string()],
        commands: vec![format!("touch {}", marker.display())],
        config: ChecksConfig::default(),
    })
    .unwrap();

    assert!(!outcome2.passed);
    assert!(outcome2.payload.scope_violations.is_empty());
    assert_eq!(
        outcome2.payload.sensitive_findings,
        vec!["src/lib.rs:1 [email]"]
    );
    assert!(outcome2.payload.results.is_empty());
    assert!(
        !marker.exists(),
        "comando não deveria rodar após achado sensível"
    );

    // 3. Corrige e passa.
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn owner() -> &'static str { \"ok@example.com\" }\n",
    )
    .unwrap();
    git_in(repo, &["add", "src/lib.rs"]);
    git_in(repo, &["commit", "--quiet", "-m", "clean"]);
    let commit3 = git_in(repo, &["rev-parse", "HEAD"]);

    let outcome3 = run_checks(&ChecksRequest {
        workdir: repo.to_path_buf(),
        base_ref: "main".to_string(),
        commit: commit3.clone(),
        round: 2,
        allowed_paths: vec!["src/**".to_string()],
        commands: vec!["echo check-ok".to_string()],
        config: ChecksConfig::default(),
    })
    .unwrap();

    assert!(outcome3.passed);
    assert_eq!(outcome3.payload.round, 2);
    assert_eq!(outcome3.payload.results.len(), 1);
    assert!(outcome3.payload.results[0].ok);
    assert!(outcome3.payload.failure_signature.is_none());
    assert_eq!(
        outcome3.payload.diff_hash,
        compute_diff_hash(repo, "main", &commit3).unwrap()
    );
    assert_ne!(outcome2.payload.diff_hash, outcome3.payload.diff_hash);
}
