# EXEC-015 — Tarefas

## Contexto

- Perfil Seatbelt: `crates/octryx-adapters/src/sandbox.rs` (`SandboxSpec`, `generate_profile`, `git_write_paths`, `default_deny_read`).
- Seleção e embrulho no daemon: `crates/octryxd/src/sandbox.rs` (`resolve_worker_sandbox`, `apply_sandbox_exec`, `write_profile`, `remove_profile`), `crates/octryxd/src/sessions.rs` (worker, por volta da linha 880, `sandbox_exec_override`), `crates/octryxd/src/cycle.rs` (checks e revisor, por volta da linha 85).
- Tipo reportado: `crates/octryx-core/src/api.rs` (`SessionSandboxKind`), exibição em `crates/octryx-cli/src/main.rs` (`macos-seatbelt`) e `crates/octryx-cli/src/doctor.rs` (`check_sandbox`).
- Testes de referência no macOS: `crates/octryxd/tests/worker_sandbox_tests.rs`, `sandbox_tests` em `cycle.rs`, testes reais em `octryx-adapters/src/sandbox.rs`.

## Medições do lead (container Docker, kernel 7.0 linuxkit)

- `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)` devolve 8 dentro do Docker padrão, sem privilégio. Namespaces de usuário estão bloqueados ali (por isso não bubblewrap).
- Protótipo com o crate `landlock` 0.4.8, `handle_access(AccessFs::from_all(V5) - IoctlDev)`, leitura em `/` e escrita em: worktree, `/dev`, `<gitdir>/objects`, `<gitdir>/worktrees/<nome>`, `<gitdir>/refs/heads/octryx`, `<gitdir>/logs/refs/heads/octryx`:
  - `git commit` na branch `octryx/w1` funciona (git 2.39 e 2.47), `FullyEnforced`;
  - escrever `refs/heads/main` e criar algo em `<gitdir>/hooks` dá `Permission denied`;
  - o git 2.47 imprime `error: Unable to create '<gitdir>/packed-refs.lock': Permission denied` e conclui o commit. Não libere `packed-refs.lock`: criá-lo exigiria direito de criação no gitdir inteiro (inclui `hooks/`).
- O Landlock só **libera**; não nega um caminho dentro de outro liberado. Toda negação do perfil Seatbelt vira "cobertura": libera os filhos do diretório, menos o negado (ver X1).

## Decisões

- **D-X1 Regras.** `octryx-adapters` gera, a partir do mesmo `SandboxSpec`, um `LandlockRules` serializável (JSON) que o daemon grava em `data_dir/sandbox/<tag>.json` (0600), como o perfil SBPL.
- **D-X2 Lançador.** Binário `octryx-sandbox` no pacote `octryxd` (`src/bin/octryx-sandbox.rs`): `octryx-sandbox --rules <arquivo> -- <programa> [args...]`. Fica ao lado de `octryxd` em `target/<perfil>/`. O daemon acha o lançador em `sandbox_exec_override` (testes), senão ao lado do executável atual, senão no `PATH`.
- **D-X3 Ativação.** Linux + ABI ≥ 2 + lançador encontrado = `linux-landlock`. `auto` sem isso segue sem sandbox com motivo; `os` sem isso recusa. O macOS não muda.
- **D-X4 Limites aceitos e documentados:** padrão regex do SBPL (estado do `~/.claude.json`) não tem equivalente e fica fora; branch sem `/` libera `refs/heads` inteiro (as do Octryx são `octryx/...`, então a liberação é só `refs/heads/octryx`, que inclui as branches de outros workers); entradas novas no topo de uma pasta de estado com arquivo de comportamento negado não podem ser criadas.

## TASK-X1 — Regras Landlock a partir do `SandboxSpec`

Em `crates/octryx-adapters/src/sandbox.rs` (ou `landlock.rs` novo, reexportado no `lib.rs`):

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockRules {
    pub version: u32,              // 1
    pub read: Vec<PathBuf>,        // leitura e execução, cada um com a hierarquia abaixo
    pub write_dirs: Vec<PathBuf>,  // todos os direitos de arquivo na hierarquia (menos IoctlDev)
    pub write_files: Vec<PathBuf>, // direitos de arquivo só naquele arquivo existente
}
pub fn generate_landlock_rules(spec: &SandboxSpec) -> Result<LandlockRules, std::io::Error>;
```

Função de cobertura: `cover(root, denied)`. Se `root` está em `denied` ou abaixo de um negado, nada. Se nenhum negado está abaixo de `root`, `[root]`. Senão, a cobertura de cada filho existente de `root` (sem dar direito no próprio `root`). Caminhos canônicos; `root` ausente não entra.

- **Leitura:** `cover("/", deny_read)`.
- **Escrita**, mesmas raízes do Seatbelt na versão Linux: `/dev`, `/tmp`, `/var/tmp`, `/dev/shm`, `tmp_dirs`, `workdir` (Worker e Checks), caches (`~/.cache`, `~/.npm`, `~/.cargo/registry`, `~/.cargo/git`), `extra_writable` e `state_dirs` (Worker e Reviewer). `Subpath` vira diretório; `Literal` de arquivo existente vira `write_files`; `Regex` é ignorado com `tracing::warn!` uma vez.
- **Negados dentro das raízes:** a lista de arquivos de comportamento do `HOME`, que hoje está inline no `generate_profile` (extraia para uma constante usada pelos dois geradores), o `data_dir` e, para Worker com git gerenciado, o gitdir comum.
- **Reabertos depois das negações:** o worktree dentro do `data_dir` (Worker e Checks) e o conjunto Git do Linux: `objects`, `worktrees/<nome>`, `refs/heads/<pai da branch>`, `logs/refs/heads/<pai da branch>` (para `octryx/w1`, o pai é `octryx`; sem `/`, o pai é o próprio `refs/heads`). Git não gerenciado (`unmanaged`) libera o gitdir inteiro, como hoje.
- Remova duplicados e caminhos já contidos em outro da mesma lista.

Testes (puros, tempdirs, rodam no macOS e no Linux): leitura cobre os irmãos de `~/.ssh` e não ela; pasta de estado com `settings.json` vira os filhos menos ele; `data_dir` sob raiz gravável é coberto e o worktree dentro dele é reaberto; conjunto Git tem `refs/heads/octryx` e não `refs/heads`, `config`, `hooks` nem `packed-refs.lock`; `unmanaged` dá o gitdir inteiro; o revisor não recebe o worktree; ida e volta em JSON.

## TASK-X2 — Lançador `octryx-sandbox`

- `crates/octryxd/src/bin/octryx-sandbox.rs` e o módulo da biblioteca que ele usa (só `cfg(target_os = "linux")`; nos outros sistemas o binário sai com 2 e uma mensagem).
- Uso: `octryx-sandbox --rules <arquivo> -- <programa> [args...]`. Sem `clap` se não precisar.
- Passos: lê e valida o JSON (`version == 1`); cria com `create_dir_all` os `write_dirs` ausentes (antes de restringir); monta o ruleset com `handle_access(AccessFs::from_all(ABI::V5) & !AccessFs::IoctlDev)` e compatibilidade padrão (best effort); regras de leitura com `AccessFs::from_read`, de diretório gravável com o conjunto inteiro e de arquivo com `& AccessFs::from_file`; `restrict_self`; falha fechado se o status for `NotEnforced` ou se a ABI do kernel for < 2; `exec` do programa (o daemon já resolve o caminho). Erros saem com código 70 e mensagem no stderr com o prefixo `octryx-sandbox:`.
- Sonda da ABI para o daemon: função `landlock_abi() -> Option<u32>` (syscall `landlock_create_ruleset` com a flag de versão, via `nix::libc`), na biblioteca do `octryxd`.

Testes de integração `cfg(target_os = "linux")` (`crates/octryxd/tests/landlock_tests.rs`, com `env!("CARGO_BIN_EXE_octryx-sandbox")`, tudo em tempdir): escrita na pasta liberada funciona e na irmã dá EACCES/EPERM; leitura de uma pasta negada falha e a de uma irmã funciona; `write_dirs` ausente é criado; JSON inválido sai com 70 sem rodar o programa; o programa recebe os args e o código de saída dele é preservado. Teste unitário de `landlock_abi()` que, no Linux, exige `Some(n)` com `n >= 2`.

## TASK-X3 — Integração no daemon

- `SessionSandboxKind::LinuxLandlock` (serde `linux-landlock`), exibido no `octryx` como `linux-landlock`.
- `resolve_worker_sandbox` passa a receber a plataforma (enum com macOS, Linux com ABI, outro) em vez de `is_macos`; mantém os testes atuais e ganha os do Linux (auto com ABI 2 e lançador → `LinuxLandlock`; auto com ABI 1 ou sem lançador → `None` com motivo; os nos mesmos casos → erro).
- Worker (`sessions.rs`) e checks e revisor (`cycle.rs`): no Linux, grava as regras (`write_rules`, 0600, removidas como o perfil), embrulha como `<lançador> --rules <arquivo> -- <programa> <args>` e, antes do spawn do worker, cria `refs/heads/<pai>` e `logs/refs/heads/<pai>` no gitdir comum (o daemon está fora do sandbox). O `adapt_plan_for_os_sandbox` dos adapters continua valendo no Linux (Codex com `danger-full-access` e `--ask-for-approval never`, agy sem o sandbox de terminal).
- `octryx doctor`: no Linux, mostra a ABI do Landlock e se o lançador foi encontrado.
- Testes `cfg(target_os = "linux")` no espelho dos do macOS, com harness falso: worker commita na própria branch, `main` intacta, escrita fora do worktree negada (pasta do teste), `session.get` com `linux-landlock`; checks no sandbox escrevem no worktree e não fora; revisor não grava no worktree. Use o lançador real via `sandbox_exec_override` apontando para `env!("CARGO_BIN_EXE_octryx-sandbox")`.

## TASK-X4 — Documentação

- README: seção curta "Platforms" (macOS completo; Linux com Landlock ≥ ABI 2, kernel 5.19+, e os limites de D-X4; Windows não suportado); tabela de guardrails dizendo "macOS Seatbelt or Linux Landlock"; `scripts/linux/check.sh` na parte de desenvolvimento; linha de status com link para o relatório (o lead escreve o relatório).
- `docs/architecture.md`: D37 (Landlock nos workers no Linux, o lançador, a cobertura e os limites), roadmap e ordem sugerida. Não reescreva o texto de decisões antigas.
