# 03 · Arquitetura

**Decisões Q1, Q8, Q36, Q41–Q43, Q49–Q54 e Q93–Q100.** O daemon mantém o estado. Desktop, CLI e TUI são clientes. Fechar uma janela não pausa nem encerra os agentes.

```mermaid
flowchart TD
    UI[React e TypeScript] -->|Comandos e eventos tipados| T[Tauri 2 em Rust]
    T --> C[Cliente de controle Rust]
    CLI[CLI e TUI] --> C
    C -->|Socket local| D[octryxd]
    D --> B[Barramento e projeções SQLite]
    D --> A[Adapters, PTY e sandbox]
    D --> W[Workflows, tarefas e checks]
    D --> I[Conectores e cofre]
    D --> K[Contexto e conhecimento]
```

As caixas representam responsabilidades. Conectores, cofre, motor de entrega e recuperação de contexto serão implementados em incrementos posteriores.

## Limites no monorepo

| Localização | Responsabilidade |
|---|---|
| `crates/octryx-core` | Identidades, contratos, validação de domínio e tipos compartilhados |
| `crates/octryxd` e `crates/octryx-bus` | Autorização, estado, transições, eventos e persistência |
| `crates/octryx-cli` | CLI, launcher, TUI e comandos de operação |
| `crates/octryx-client` | Transporte Unix e leitura de execuções compartilhados pela CLI e pelo Desktop |
| `apps/desktop/src-tauri` | Ponte restrita entre janela, recursos do sistema e cliente Rust |
| `apps/desktop/src` | Navegação, projeções para tela, acessibilidade e componentes React |
| `assets/` | Marca compartilhada |

Criar módulos de entrega, conhecimento e integrações antes de decidir se precisam de crates próprias. Um checkout destinado apenas à CLI deve continuar compilável sem Node ou bibliotecas gráficas. Separar os jobs de build do Desktop e preservar a execução do daemon em ambiente sem tela.

## Dados e operações

1. A janela solicita ao Rust um resumo com os campos necessários. A ponte expõe operações específicas. Não aceitar um nome RPC arbitrário, SQL, shell ou caminho livre enviado pela interface.
2. O cliente consulta o daemon local. Na primeira onda, projetar as leituras existentes de runs, sessões e aprovações. As pausas têm detalhes sob demanda.
3. Para atualizações, assinar eventos com sequência e aplicar mudanças idempotentes. Na reconexão ou lacuna, recuperar um estado confiável antes de reabilitar ações. Testar eventos ocorridos entre leitura inicial e assinatura.
4. Uma ação sensível usa identificador completo e versão esperada. O daemon revalida identidade, política, recurso e estado antes da transição. Uma resposta perdida exige reconciliação antes de repetir.
5. Se a API em uso não oferecer uma capacidade necessária, informar a incompatibilidade e desabilitar apenas a operação insegura. Não precisamos manter versões antigas funcionando para justificar uma ação sem proteção.

## Distribuição e dados experimentais

Produzir artefatos separados de Desktop e CLI. O instalador deve indicar qual daemon foi encontrado, a origem do executável e como iniciar o componente ausente. Evitar uma segunda instância para o mesmo diretório de dados.

**Q100 altera a proposta inicial.** Para esta fase de uso individual, escolher o caminho mais rápido entre ajustar um formato e recriar um ambiente de desenvolvimento. Uma mudança incompatível pode ser aceita com instruções curtas de reinicialização. Registrar o que se perde e como voltar a executar o piloto. Usar dados descartáveis nos testes. Recriar um banco experimental não implica excluir repositórios, worktrees com trabalho, credenciais ou cards externos. Nenhuma limpeza é executada por este plano.

## Decisões técnicas a validar na primeira onda

- Localização e inicialização do daemon em instalação limpa e com CLI já instalada.
- Custos de renderização do fluxo na WebView do macOS e Linux.
- Eventos e campos que realmente faltam para reproduzir a visão atual da TUI.
- Empacotamento Linux em pelo menos uma distribuição real antes de ampliar a matriz.

Base atual em [arquitetura](../architecture.md), [operações](../operacao.md) e [releases](../releasing.md).
