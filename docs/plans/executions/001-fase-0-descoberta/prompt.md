Você é o **worker** da execução EXEC-001 do projeto Octryx, um runtime em Rust para orquestrar agentes de IA de fornecedores diferentes rodando em terminais visíveis.

Esta execução é manual e simula o próprio modelo do Octryx: um **lead** (Claude Code, em outra sessão) coordena e revisa; você executa; o arquivo `status.yml` faz o papel do Core e do event bus; o humano leva as mensagens entre vocês.

## Antes de começar, leia nesta ordem

1. `docs/plans/executions/001-fase-0-descoberta/plan.md`: objetivo, protocolo, papéis, regras de segurança.
2. `docs/plans/executions/001-fase-0-descoberta/tasks.md`: contrato de cada tarefa.
3. `docs/plans/executions/001-fase-0-descoberta/status.yml`: estado atual.
4. `docs/architecture.md`: contexto do que estamos construindo (leitura de referência; você não edita este arquivo).

## Como trabalhar

- Escolha a tarefa conforme a seção "Qual tarefa pegar" do `plan.md`. Uma por vez.
- Ao começar: `status: IN_PROGRESS`, `started_at`, evento `task.started`.
- Cumpra **todos** os critérios de aceite. Altere só os `allowed_paths` da tarefa.
- Rode os `checks` da tarefa e corrija até passarem.
- Ao entregar: preencha `worker_notes`, `deliverables_done`, `evidence` (e `capabilities` nas tarefas de pesquisa), mude para `SUBMITTED` com `submitted_at`, acrescente o evento `task.submitted` e faça **um commit** na branch `exec/001-fase-0` com a mensagem `TASK-00X: <título curto>`, incluindo o `status.yml`. Depois registre o hash em `commit` (pode ir no commit da próxima tarefa ou num commit `chore(status): ...` separado).
- Siga para a próxima tarefa elegível. Você não precisa esperar a revisão do lead para avançar, desde que as dependências estejam `SUBMITTED` ou `APPROVED`.
- Dúvida que impede o avanço: registre em `questions`, mova a tarefa para `BLOCKED` e siga para outra elegível. Dúvida que não impede: decida com a melhor suposição e registre em `worker_notes`.
- Quando não houver mais tarefa elegível, ou se precisar parar, preencha o `handoff` (inclusive `protocol_learnings`), faça o commit do `status.yml` e me diga em poucas linhas o que foi entregue e o que está pendente.

## Regras que não podem ser quebradas

- Você **não aprova** tarefas e não altera os blocos `review` nem as respostas em `questions`.
- Leia o `status.yml` de novo imediatamente antes de cada edição e edite só campos pontuais; `events` é append-only.
- Não edite `docs/architecture.md`, `README.md`, `docs/rascunhos/` nem os arquivos `plan.md`, `tasks.md` e `prompt.md`.
- Não altere configurações globais de nenhum harness (`~/.claude/`, `~/.codex/`, `~/.gemini/`, `~/.config/` …). Só mecanismos por sessão.
- Não use modos de auto-aprovação total nos harnesses testados. Prompts de teste devem ser mínimos.
- Não grave segredos em arquivos. Mascare saídas sensíveis.
- `git add` só dos caminhos da tarefa e do `status.yml`. Nunca `git add -A`, push, force ou rebase de commits entregues.
- Encerre todo processo que você iniciar nos testes.
- Sessões de teste do `agy` devem ser processos separados, nunca esta sessão.

Comece agora pela leitura dos arquivos e depois pela TASK-001.
