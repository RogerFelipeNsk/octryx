//! TASK-B4: `claude --octryx` vira `octryx claude`; sem a flag chama o `claude` original.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

fn write_exec(path: &std::path::Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perm = fs::metadata(path).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(path, perm).unwrap();
}

fn fake_path(dir: &TempDir) -> PathBuf {
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    write_exec(
        &bin.join("octryx"),
        "#!/bin/sh\nprintf 'OCTRYX'\nfor a in \"$@\"; do printf ' %s' \"$a\"; done\nprintf '\\n'\n",
    );
    write_exec(
        &bin.join("claude"),
        "#!/bin/sh\nprintf 'CLAUDE'\nfor a in \"$@\"; do printf ' %s' \"$a\"; done\nprintf '\\n'\n",
    );
    bin
}

fn run_shell(shell: &str, functions: &str, path: &std::path::Path, cmdline: &str) -> String {
    let script = format!("{functions}\n{cmdline}\n");
    // Sem arquivos de configuração do usuário: o `~/.zshenv` pode pôr no PATH um `octryx`
    // instalado de verdade antes do falso do teste.
    let isolate: &[&str] = match shell {
        "zsh" => &["-f"],
        "bash" => &["--noprofile", "--norc"],
        _ => &[],
    };
    let out = Command::new(shell)
        .args(isolate)
        .arg("-c")
        .arg(&script)
        .env("PATH", format!("{}:/usr/bin:/bin", path.display()))
        .output()
        .unwrap_or_else(|e| panic!("executar {shell}: {e}"));
    assert!(
        out.status.success(),
        "{shell} falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn zsh_and_bash_octryx_flag_call_octryx_profile() {
    let dir = TempDir::new().unwrap();
    let bin = fake_path(&dir);
    let zsh_fn = Command::new(octryx_bin())
        .args(["shell-init", "zsh"])
        .output()
        .unwrap();
    assert!(zsh_fn.status.success());
    let zsh = String::from_utf8_lossy(&zsh_fn.stdout);
    let bash_fn = Command::new(octryx_bin())
        .args(["shell-init", "bash"])
        .output()
        .unwrap();
    assert!(bash_fn.status.success());
    let bash = String::from_utf8_lossy(&bash_fn.stdout);

    let via_octryx_zsh = run_shell("zsh", &zsh, &bin, "claude --octryx --version");
    assert_eq!(via_octryx_zsh, "OCTRYX claude --version");
    let native_zsh = run_shell("zsh", &zsh, &bin, "claude --version");
    assert_eq!(native_zsh, "CLAUDE --version");

    let via_octryx_bash = run_shell("bash", &bash, &bin, "claude --octryx --version");
    assert_eq!(via_octryx_bash, "OCTRYX claude --version");
    let native_bash = run_shell("bash", &bash, &bin, "claude --version");
    assert_eq!(native_bash, "CLAUDE --version");
}
