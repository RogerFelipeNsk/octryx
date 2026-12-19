Você é o worker **worker-a** da execução EXEC-011 do projeto Octryx (runtime em Rust que orquestra agentes de IA em terminais visíveis). Roda sem humano no terminal; o lead (Claude Code) revisa e faz a validação real. Esta rodada tem 5 tarefas: TASK-A1 a TASK-A5, nesta ordem.

## 0. Antes de tudo (obrigatório)

```
cd ~/Projects/RogerFelipe/octryx-wt-011
pwd                                # tem de terminar em /octryx-wt-011
git branch --show-current          # tem de ser exec/011-a
git log --oneline -1               # tem de ser o commit "plan(exec-011): ..."
git status --short                 # tem de estar vazio
```

Se qualquer conferência falhar: PARE e responda só com o que viu. Não troque de branch, não faça merge, rebase nem reset.

Trabalhe SÓ neste worktree. O estado único fica fora dele, neste caminho absoluto:
`~/Projects/RogerFelipe/Octryx/docs/plans/executions/011-robustez/status.yml`
A cópia de dentro do worktree não vale. Não commite o `status.yml`.

## 1. Leia

1. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/011-robustez/plan.md`: critérios de saída, protocolo e **regras de segurança**.
2. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/011-robustez/tasks.md`: contexto, decisões R1 a R5 e critérios de aceite de cada tarefa. **O tasks.md manda.**
3. No worktree, por tarefa:
   - **A1:**
     - `crates/octryx-core/src/state.rs` (transições `resumed` com ator Human) e `crates/octryx-core/src/api.rs`;
     - `crates/octryxd/src/rpc.rs` (`task.cancel` e `MethodClass::HumanAction`), `crates/octryxd/src/security.rs`, `crates/octryxd/src/service.rs` (`cancel`, `resume_task_from_changes`) e `crates/octryxd/src/guardrails.rs` (`TaskEpochHistory`);
     - em `crates/octryxd/src/sessions.rs`, como o `core` publica mensagem para uma sessão (M5: `runtime_instruction`);
     - os testes de guardrails que levam a task a `ESCALATED`, e a CLI em `crates/octryx-cli`.
   - **A2:**
     - em `crates/octryxd/src/sessions.rs`: `trust_entries_to_forget`, o bloco que chama `forget_trust` no fim da sessão e a recuperação na subida do daemon;
     - `crates/octryx-adapters/src/trust.rs` e o `trust_entries`/`forget_trust` de `codex.rs` e `claude.rs`.
   - **A3:** `crates/octryxd/tests/guardrails_and_stop_tests.rs` e `crates/octryxd/tests/policy_tests.rs`.
   - **A4:** `crates/octryx-bus/Cargo.toml`, `crates/octryx-checks/Cargo.toml`, `crates/octryx-adapters/src/codex.rs` (`octryx-ping`), `crates/octryx-adapters/tests/codex.rs` e `crates/octryx-adapters/README.md`.
   - **A5:** `crates/octryx-core/src/api.rs` (métodos `session.attach` e `session.get`, formato `AttachFrame`: byte de tipo + u32 BE de tamanho + payload; tipos 0x01 Data, 0x02 Resize, 0x03 Focus, 0x04 Detach, 0x05 Exit, 0x06 State).

## 2. Docs que acompanham o código

- A1 e A2: registre a decisão **D32** (R1 e R2) na tabela da §20 do `docs/architecture.md`. Atualize no `README.md` a seção de uso de tasks ("Inspecting runs" ou equivalente) com `octryx task resume`, e no "Security model" diga que a confiança gravada é limpa mesmo depois de queda do daemon.
- A5: conforme o critério 3.
- Não crie o relatório da execução nem preencha validações reais: isso é do lead.

## 3. Protocolo de entrega (a cada tarefa)

1. No `status.yml` (releia antes de editar; edite só o bloco da tarefa):
   - `status: IN_PROGRESS`;
   - `started_at` com `date -Iseconds`;
   - evento `task.started`, `from: worker-a`, no FIM de `events`.
2. Implementar e testar (só harness falso).
3. `scripts/check.sh > /tmp/a11-check.log 2>&1; rc=$?; echo rc=$rc; tail -30 /tmp/a11-check.log`. **Só siga com rc=0.**
4. `git add` só dos caminhos permitidos da tarefa. Depois, `scripts/check-sensitive.sh`. Depois, commit `TASK-A<n>: <título>`.
5. No `status.yml`, no bloco da tarefa:
   - preencha `commit`, `worker_notes`, `deliverables_done`, `evidence` (nomes dos testes e quantas execuções) e `checks_output`;
   - `status: SUBMITTED` e `submitted_at`;
   - evento `task.submitted` no fim de `events`.
6. Não espere revisão: siga para a próxima tarefa.

Ao terminar todas, preencha `handoff.worker-a` (`done`, `pending`, `notes`, `protocol_learnings`). Responda com um resumo curto: commits, testes novos e o rc do check.

## 4. Regras que não podem ser quebradas

- NÃO rode nem escreva testes com harness real (codex, claude, agy, cursor-agent). A validação real é do lead.
- Se o mesmo teste falhar 3 vezes seguidas: pare, registre em `blockers`, marque a tarefa `BLOCKED` e siga para a próxima.
- Nunca altere configurações globais (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instale nada globalmente. O `pyte` da A5 vai só na venv `scripts/real/.venv`.
- **A2:** nenhum teste pode abrir `~/.codex/config.toml` ou `~/.claude.json` reais. Use arquivo temporário. Na dúvida, adapter de teste.
- Nunca `push`, `merge`, `rebase`, `reset --hard` ou `clean -fd`, nem troque de branch. Nenhum teste roda comando destrutivo de verdade nem cria commit fora de repositório temporário.
- Não adicione dependências e não altere o `Cargo.toml` da raiz. O `Cargo.lock` só muda na A4, e só pela remoção do `tracing`.
- O contrato (`octryx-core`) só muda no que R1 pede (método `task.resume` e seus tipos).
- Todo `octryx.toml` de teste usa `[notify] command = []`. Todo teste com processo externo tem timeout. O data dir de teste é temporário e CURTO (socket com no máximo 103 bytes). O daemon de teste é encerrado no fim.
- Caminhos fictícios usam `example`. Ignore o ruído `setValueForKeyFakeAssocArray` do shell.

Comece pelo passo 0.
