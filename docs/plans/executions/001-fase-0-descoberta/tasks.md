# EXEC-001 — Tarefas

Contratos das tarefas da [Fase 0](plan.md). Cada tarefa segue o formato de task do Octryx: objetivo, contexto, critérios de aceite, caminhos permitidos, checks e limites. O protocolo de trabalho está em [`plan.md`](plan.md) e o estado em [`status.yml`](status.yml).

Convenção de caminhos: todos relativos à raiz do repositório. Todas as tarefas podem alterar também `docs/plans/executions/001-fase-0-descoberta/status.yml`, só nos campos permitidos ao worker.

---

## TASK-001 — Inicializar o repositório git

**Objetivo.** Transformar o diretório do projeto num repositório git com um commit inicial limpo e a branch de trabalho criada.

**Contexto.** O projeto ainda não é um repositório git. O protocolo usa commits como sinal de entrega, então isso vem primeiro. Arquivos existentes: `README.md`, `assets/`, `docs/`.

**Critérios de aceite**

1. `git init` executado na raiz, com branch padrão `main`.
2. `.gitignore` criado cobrindo, no mínimo: `target/`, `.octryx/`, `.DS_Store`, `*.log`, `.env`, `.env.*`, e a pasta de saídas dos probes (`spikes/**/out/`).
3. Commit inicial em `main` com mensagem `chore: initial commit`, contendo **todos** os arquivos existentes sem nenhuma alteração de conteúdo, mais o `.gitignore`.
4. Branch `exec/001-fase-0` criada a partir de `main` e em uso (checkout).
5. Na branch de trabalho, commit `TASK-001: inicializar repositório` atualizando apenas o `status.yml` para `SUBMITTED`.

**Caminhos permitidos:** `.gitignore`, metadados do git, `status.yml`.

**Checks**

```bash
git rev-parse --is-inside-work-tree       # true
git log --oneline main                    # um único commit: chore: initial commit
git branch --show-current                 # exec/001-fase-0
git ls-tree -r --name-only main           # README.md, assets/*, docs/**, .gitignore
git diff --stat main exec/001-fase-0      # só o status.yml
```

**Limites:** `max_rounds: 3`, tempo sugerido 15 min.

---

## TASK-002 — Spike `pty-lab`: `pty-probe`

**Objetivo.** Criar uma ferramenta de laboratório em Rust que abre qualquer comando num PTY, mantém o estado da tela com um emulador de terminal, injeta texto e teclas e executa roteiros. Ela será usada nas tarefas seguintes para investigar os harnesses, e é a semente do futuro crate `octryx-pty`.

**Contexto.** Ver [§9 Sessões de agente](../../../architecture.md#9-sessões-de-agente) e [§12](../../../architecture.md#12-experiência-do-usuário-entrada-comandos-e-visualização). Este é um spike: código descartável, mas limpo, testado e documentado.

**Especificação**

Projeto Cargo isolado em `spikes/pty-lab/` (não é workspace do Octryx ainda), com uma biblioteca e o binário `pty-probe`.

```text
pty-probe run [--cols 120] [--rows 40] [--out <dir>] [--script <arquivo>] -- <comando> [args...]
```

Passos do roteiro (um por linha, `#` para comentário):

| Passo | Efeito |
| --- | --- |
| `sleep <ms>` | Espera |
| `wait_idle <ms> [timeout_ms]` | Espera até não haver saída por `<ms>` |
| `wait_text <regex> [timeout_ms]` | Espera até o regex aparecer na tela atual |
| `send <texto>` | Envia o texto (aspas para espaços; suporte a `\n`, `\t`, `\\`) |
| `paste <texto>` | Envia o texto como *bracketed paste* (`ESC[200~ … ESC[201~`) |
| `key <tecla>` | Envia uma tecla: `Enter`, `Esc`, `Tab`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `C-a` … `C-z` |
| `snapshot <nome>` | Grava a tela atual como texto em `<out>/<nome>.txt` |
| `resize <cols> <rows>` | Redimensiona o PTY |
| `expect_exit [timeout_ms]` | Espera o processo terminar e registra o exit code |

Saídas em `--out` (padrão `spikes/pty-lab/out/<timestamp>/`):

- `raw.log`: bytes brutos do PTY;
- `timeline.jsonl`: um evento por linha (`ts`, `kind`: `output` / `idle` / `step` / `exit` / `error`, detalhes);
- `<nome>.txt`: snapshots de tela.

**Critérios de aceite**

1. Projeto em `spikes/pty-lab/` com `Cargo.toml`, biblioteca (`src/lib.rs`) e binário `pty-probe`. Dependências mínimas; usar `portable-pty` e `vt100` (ou justificar alternativa no README).
2. Todos os passos da tabela implementados, com mensagem de erro clara para passo inválido e timeout.
3. Saídas `raw.log`, `timeline.jsonl` e snapshots geradas conforme especificado.
4. Teste de integração que roda `sh -c 'printf "nome? "; read n; echo "ola $n"'`, envia `roger` + `Enter` e confirma `ola roger` na tela via `wait_text`.
5. Testes unitários para o parser de roteiro e para a codificação de teclas (no mínimo `Enter`, `Esc`, `Up`, `C-c`).
6. O processo filho e seu grupo são encerrados ao final, inclusive em erro ou timeout (sem órfãos).
7. `spikes/pty-lab/README.md` explicando uso, formato do roteiro e um exemplo.
8. Pelo menos um roteiro de exemplo em `spikes/pty-lab/scripts/` funcionando com um comando comum (por exemplo `sh`, `python3` ou `vim`).

**Caminhos permitidos:** `spikes/pty-lab/**`, `status.yml`.

**Checks**

```bash
cd spikes/pty-lab
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## Checklist de capacidades (TASK-003, TASK-004, TASK-005)

As três tarefas de pesquisa avaliam **a mesma lista**, para que a matriz da TASK-006 seja comparável. Para cada item, registre: status, evidência e implicação para o adapter do Octryx.

**Status possíveis:** `confirmado` (testado localmente) · `parcial` (funciona com ressalvas) · `nao_suportado` (testado ou documentado que não existe) · `nao_verificado` (não foi possível testar; explicar por quê).

| ID | Capacidade | O que descobrir |
| --- | --- | --- |
| C01 | Modo não interativo | Flag, comportamento, exit codes |
| C02 | Saída estruturada | Formatos (`json`, `stream-json` etc.), exemplo real de eventos, como identificar fim de turno |
| C03 | Entrada estruturada contínua | Stream de entrada, protocolos (ACP, app-server etc.); dá para manter uma sessão viva recebendo mensagens? |
| C04 | MCP por sessão | Como adicionar um servidor MCP **só para esta sessão**, sem config global |
| C05 | Settings e hooks por sessão | Como injetar configuração e hooks só para esta sessão |
| C06 | Eventos de hook | Quais existem; quais servem para detectar `Idle` (fim de turno), `NeedsAttention` (permissão / notificação) e `Busy`; o payload traz id de sessão? Testar de verdade com um hook que grava JSON num arquivo |
| C07 | Comandos customizados | Slash commands, prompts ou skills: dá para injetar por sessão, ou exige arquivo no projeto ou no home? |
| C08 | Id de sessão nativo | Como obter (saída, hook, arquivo, variável) |
| C09 | Retomada | Retomar por id e "a última", em modo interativo e não interativo |
| C10 | Timeout de tool MCP | Valor padrão e se é configurável por sessão |
| C11 | Mensagens durante o turno | Digitar enquanto o agente trabalha enfileira a mensagem? Existe comando de fila? |
| C12 | Comportamento no PTY | Renderiza bem em 80x24 e 120x40? Usa alternate screen? Reage a resize? |
| C13 | Injeção de texto | `send` + `Enter` submete o prompt? Precisa de bracketed paste? Texto multilinha funciona? |
| C14 | Detecção visual de estado | Prompt livre e diálogo de permissão são identificáveis na tela? Incluir snapshots |
| C15 | Conflito de teclas | `Ctrl-o` tem função no harness? Testar também `Ctrl-]` e `Ctrl-\` como alternativas |
| C16 | Permissões e sandbox | Modos disponíveis; dá para rodar como revisor só leitura? |
| C17 | Herança de ambiente | Uma variável de ambiente definida ao iniciar o harness chega ao processo do servidor MCP que ele sobe? (essencial para o token de sessão do Octryx) |
| C18 | Autenticação | O modo não interativo funciona com o login existente? Precisa de login interativo prévio? |

**Formato do relatório** (`docs/research/harness-<nome>.md`):

```markdown
# <Harness> — Capacidades

- Versão testada: <saída de --version>
- Data: <data>
- Ambiente: macOS, <terminal>

## Resumo
<5 a 10 linhas: o que é forte, o que é fraco, recomendação de estratégia de adapter>

## Capacidades

### C01 — Modo não interativo
- **Status:** confirmado
- **Evidência:** comando executado + saída relevante (resumida, sem segredos), ou link da documentação oficial
- **Implicação para o Octryx:** …

(… C02 a C18 …)

## Estratégia de adapter recomendada
<como subir, como detectar estado, como entregar eventos, como retomar>

## Fontes
<links da documentação oficial consultada>
```

Probes reproduzíveis (roteiros do `pty-probe`, settings temporários, scripts de hook, servidor MCP de teste) ficam em `spikes/harness-probes/<nome>/`, com um `README.md` dizendo como rodar cada um. Saídas brutas ficam em `spikes/harness-probes/<nome>/out/` (ignorado pelo git); snapshots relevantes para a evidência podem ser copiados para `spikes/harness-probes/<nome>/evidence/`.

Para C04, C06 e C17, um servidor MCP mínimo de teste é útil (por exemplo, um script que responde ao handshake e grava o próprio ambiente num arquivo). Ele pode ser escrito em qualquer linguagem disponível na máquina e deve ficar dentro de `spikes/harness-probes/`.

---

## TASK-003 — Capacidades do Claude Code

**Objetivo.** Avaliar o `claude` contra o checklist C01–C18.

**Critérios de aceite**

1. `docs/research/harness-claude-code.md` no formato acima, com os 18 itens preenchidos.
2. C06 testado de verdade: um hook injetado **por sessão** grava eventos num arquivo, e o relatório mostra quais eventos dispararam em um ciclo prompt → resposta → fim de turno, e num pedido de permissão.
3. C12, C13, C14 e C15 testados com o `pty-probe`, com roteiros em `spikes/harness-probes/claude-code/` e snapshots em `evidence/`.
4. C04 e C17 testados com o servidor MCP de teste.
5. Nenhuma configuração global alterada (declarar no relatório como isso foi garantido).
6. Seção "Estratégia de adapter recomendada" preenchida.

**Caminhos permitidos:** `docs/research/harness-claude-code.md`, `spikes/harness-probes/claude-code/**`, `spikes/harness-probes/common/**`, `status.yml`.

**Checks:** revisão manual do lead; os roteiros do `pty-probe` em `spikes/harness-probes/claude-code/` devem rodar.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## TASK-004 — Capacidades do Codex

**Objetivo.** Avaliar o `codex` contra o checklist C01–C18.

**Pistas iniciais** (a confirmar): `codex exec`, `codex resume`, `codex queue`, `codex app-server`, overrides de config com `-c`, `notify`.

**Critérios de aceite**

1. `docs/research/harness-codex.md` no formato acima, com os 18 itens preenchidos.
2. C03 inclui uma avaliação do `codex app-server` (o que o protocolo oferece; usar `generate-json-schema` ou `generate-ts` se ajudar), sem precisar implementar cliente.
3. C11 inclui um teste do `codex queue`.
4. C06 testado de verdade com o mecanismo disponível (`notify` ou hooks), configurado **por sessão** via `-c`.
5. C12, C13, C14 e C15 testados com o `pty-probe`, com roteiros em `spikes/harness-probes/codex/` e snapshots em `evidence/`.
6. C04 e C17 testados com o servidor MCP de teste.
7. Nenhuma configuração global alterada.
8. Seção "Estratégia de adapter recomendada" preenchida.

**Caminhos permitidos:** `docs/research/harness-codex.md`, `spikes/harness-probes/codex/**`, `spikes/harness-probes/common/**`, `status.yml`.

**Checks:** revisão manual do lead; os roteiros do `pty-probe` em `spikes/harness-probes/codex/` devem rodar.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## TASK-005 — Capacidades do Antigravity

**Objetivo.** Avaliar o `agy` contra o checklist C01–C18.

**Pistas iniciais** (a confirmar): `-p` / `--print`, `--output-format stream-json`, `--input-format stream-json`, `--settings`, `--conversation`, `--continue`, `agy acp`, `agy mcp`, `--mode`, `--sandbox`.

**Critérios de aceite**

1. `docs/research/harness-antigravity.md` no formato acima, com os 18 itens preenchidos.
2. C03 inclui uma avaliação do `agy acp` (Agent Client Protocol): que mensagens existem, se dá para enviar prompts e receber eventos e pedidos de permissão por ele.
3. C06 testado de verdade com hooks injetados por sessão via `--settings`, se suportado.
4. C12, C13, C14 e C15 testados com o `pty-probe`, com roteiros em `spikes/harness-probes/antigravity/` e snapshots em `evidence/`.
5. C04 e C17 testados com o servidor MCP de teste.
6. Nenhuma configuração global alterada.
7. Seção "Estratégia de adapter recomendada" preenchida.

> Observação: o worker desta execução roda no próprio `agy`. As sessões de teste devem ser processos separados, iniciados pelo `pty-probe` ou por comandos não interativos, nunca a sessão em uso.

**Caminhos permitidos:** `docs/research/harness-antigravity.md`, `spikes/harness-probes/antigravity/**`, `spikes/harness-probes/common/**`, `status.yml`.

**Checks:** revisão manual do lead; os roteiros do `pty-probe` em `spikes/harness-probes/antigravity/` devem rodar.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## TASK-006 — Matriz consolidada de capacidades

**Objetivo.** Consolidar os três relatórios numa matriz comparável e tirar dela as decisões de design dos adapters.

**Critérios de aceite**

1. `docs/research/harness-capability-matrix.md` com uma tabela C01–C18 × harness, usando os status padronizados e linkando para a seção de cada relatório.
2. Para cada uma das três peças críticas do Octryx, uma conclusão por harness: **detecção de estado**, **entrega de eventos ao agente** e **injeção por sessão (MCP, hooks, comandos)**.
3. Lista de respostas para as questões em aberto de [`architecture.md` §21](../../../architecture.md#21-questões-em-aberto) que esta pesquisa resolveu, total ou parcialmente, com referência à evidência.
4. Lista de riscos e lacunas descobertos (o que não funciona e qual o plano B).
5. Recomendação de tecla de prefixo padrão com base em C15.
6. O documento **não** altera `architecture.md`; propostas de mudança vão numa seção "Propostas para a arquitetura", para o lead decidir.

**Caminhos permitidos:** `docs/research/harness-capability-matrix.md`, `status.yml`.

**Checks:** revisão manual do lead.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

---

## TASK-007 — Spike `mini-mux`: passthrough e tecla de prefixo

**Objetivo.** Validar a experiência central do Launcher do Octryx: um harness rodando num PTY gerenciado, espelhado no terminal do usuário com aparência normal, e uma tecla de prefixo que alterna entre sessões.

**Contexto.** Ver [§12 Experiência do usuário](../../../architecture.md#12-experiência-do-usuário-entrada-comandos-e-visualização) (modo A de visualização).

**Especificação**

Segundo binário no mesmo projeto: `spikes/pty-lab/src/bin/mini-mux.rs`, reaproveitando a biblioteca da TASK-002.

```text
mini-mux [--prefix C-o] -- <comando1> [args...] ::: <comando2> [args...] [::: ...]
```

| Tecla | Ação |
| --- | --- |
| `<prefix> 1`…`9` | Torna a sessão N visível |
| `<prefix> l` | Mostra, por cima da tela, a lista de sessões com estado (rodando / encerrada) |
| `<prefix> q` | Encerra todas as sessões e sai |
| `<prefix> <prefix>` | Envia a própria tecla de prefixo para a sessão visível |

**Critérios de aceite**

1. Terminal em modo raw; todo input vai para a sessão visível, exceto as sequências de prefixo.
2. Ao alternar, a tela da nova sessão é redesenhada a partir do estado do emulador de terminal, sem esperar o programa repintar.
3. Sessões não visíveis continuam rodando e tendo a saída processada pelo emulador.
4. Resize do terminal real é repassado para a sessão visível (e, ao alternar, a sessão recebe o tamanho atual).
5. Ao sair (normal, `q`, erro ou fim de todos os processos), o terminal é restaurado e não ficam processos órfãos.
6. Testes unitários da máquina de estados do prefixo (incluindo `<prefix> <prefix>` e tecla inválida após o prefixo).
7. Teste manual documentado em `spikes/pty-lab/MINI-MUX.md` com **dois harnesses reais ao mesmo tempo** (por exemplo `claude` e `codex`): o que funcionou, glitches de redesenho, comportamento de cores e alternate screen, cursor, resize. Incluir capturas de tela em texto (snapshots) quando útil.

**Caminhos permitidos:** `spikes/pty-lab/**`, `status.yml`.

**Checks**

```bash
cd spikes/pty-lab
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.
