# EXEC-017: correção do daemon e segurança (v0.1.1)

Relatório das etapas 1 a 3 do [plano](../plans/executions/017-seguranca/plan.md). A etapa 4 (T10 a T12) não faz parte desta entrega.

## O que mudou

| Task | Entrega |
| --- | --- |
| T1 | O agendador do daemon não gira mais em falso quando há entregas vencidas sem consumidor ativo. |
| T2 | Encerrar uma run limpa os consumidores e as entregas de todas as suas sessões. Runs pausadas e o log de eventos ficam intactos. |
| T3 | `serde_json` 1.0.157 e `rusqlite` 0.41 (`libsqlite3-sys` 0.39.1). `chrono` segue com aviso de "sem manutenção", ignorado com justificativa. |
| T5, T6 | `cargo audit` e `cargo deny` no CI, Dependabot semanal, actions fixadas por SHA e atestado de origem dos pacotes de release. |
| T8 | Mais credenciais negadas por padrão, credenciais de outros harnesses negadas e `[policy] sandbox_allow_read` para exceções. |
| T9 | `[policy] checks_network = "deny"` bloqueia a rede dos checks. O padrão continua `allow`. |

## Medições

- **CPU do daemon**, numa cópia de um banco real com entregas vencidas: 107,85% com o binário antigo e 0% com o novo, durante 300 s. Os 1587 eventos foram mantidos e a verificação de integridade do banco passou.
- **Ferramentas com credenciais negadas** (macOS): `npm run`, `npm view`, `cargo build` e `git ls-remote` público continuam funcionando.
- **Ciclos reais** depois da T8 (macOS): um de Codex e um de Kiro terminaram em `APPROVED`, com worker, checks e revisor no sandbox.

## Rede dos workers: medição e proposta

Durante o ciclo real, o Codex abriu conexões TCP só para a porta 443 e para o loopback. A amostragem foi feita a cada 3 s com `lsof`, então conexões curtas podem ter escapado. O método não registrou conexões do Kiro, e os outros harnesses não foram medidos.

Proposta: não restringir a rede dos workers agora. Eles precisam da API do modelo, cujos endereços mudam, e nem o Seatbelt nem o Landlock filtram por domínio. Limitar à porta 443 mais loopback quase não reduz o risco de vazamento. Um controle útil exigiria um proxy local com lista de domínios por harness, a avaliar numa execução própria.

## Mudança de comportamento ao atualizar

Checks e workers deixam de ler, por padrão, `~/.npmrc`, `~/.cargo/credentials.toml`, `~/.git-credentials`, `~/.docker/config.json`, `~/.kube` e `~/.config/gh`. Projetos com registro privado precisam liberar o caminho exato:

```toml
[policy]
sandbox_allow_read = ["~/.npmrc"]
```

## Limites

- As credenciais guardadas no Keychain do macOS não são cobertas.
- No Linux, `checks_network = "deny"` bloqueia só TCP e exige Landlock ABI 4 (kernel 6.7+). UDP e sockets Unix continuam abertos.
- Se o bloqueio de rede não puder ser aplicado, o check não roda e informa o motivo.
- No Linux, uma pasta de `sandbox_writable` que contém um caminho negado não aceita novas entradas no primeiro nível.
