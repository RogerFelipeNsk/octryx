# 15 · Backlog de entregas

D01 a D12 estão no grupo Concluído do monday.com. D13 e D14 permanecem locais. P0 indica caminho crítico, P1 completa a versão e P2 é opcional. Tamanhos relativos S, M e L incluem testes e documentação. Dividir um L antes de iniciar se a demonstração exigir mais de uma mudança independente.

## 0.8 · Escopo revisado

| ID | Entrega | Prioridade | Tamanho | Depende de | Critério de aceite e teste |
|---|---|---|---|---|---|
| D01 | Janela Tauri e marca oficial | P0 | M | — | Abrir em macOS e Linux, compilar CLI sem dependências gráficas e medir inicialização |
| D02 | Cliente Rust compartilhado e conexão | P0 | M | — | CLI e janela de teste leem o mesmo daemon. Ausência e incompatibilidade geram diagnóstico |
| D03 | Ponte restrita e reconexão | P0 | L | D01, D02 | Comando desconhecido é recusado. Evento perdido ou duplicado converge para o estado do daemon |
| D04 | Visão global e filtro por projeto | P0 | M | D03 | Cenário com 1 ativa, 32 pausadas e 0 pendências confere com a TUI. Pastas homônimas ficam distintas |
| D05 | Equipes e detalhes de sessão | P0 | M | D04 | Exibir papel, modelo, subtarefa e sinal. Dado ausente fica explícito e troca de filtro preserva o alvo correto |
| D06 | Fila e inspeção de pedido | P0 | M | D04 | Mostrar motivo, prazo e destino. Comando truncado não habilita aprovação. Teclado alcança todos os campos |
| D07 | Aprovar e negar com reconciliação | P0 | L | D06 | Duplo clique, expiração, disputa com TUI e perda de resposta não duplicam decisão nem repetem comando |
| D08 | Pausadas e histórico | P0 | M | D05, D07 | Retomar e encerrar individualmente. Recusar pausa alterada. Mostrar efeitos e histórico confirmado |
| D09 | Configuração global e por projeto | P1 | M | D03 | Mostrar origem, validar com regras da CLI, cancelar sem gravar e impedir sobrescrita de edição concorrente |
| D10 | Bandeja, avisos e ciclo da janela | P1 | M | D06 | Novo pedido gera um aviso discreto. Abrir aviso antigo revalida alvo. Sem permissão a fila continua disponível |
| D11 | Empacotar Desktop e testar instalação | P0 | M | D08, D09, D10 | Instalar em macOS e Linux com e sem CLI, documentar início do daemon e confirmar uma única instância por base |
| D12 | Pilotos e decisão de release | P0 | M | D11 | Registrar demonstração completa em dois projetos, métricas, limitações por SO e resultado dos testes |
| D13 | Experimento de terminal em leitura | P2 | S | D05 | Relatar fidelidade, custo e riscos com PTY sintética, sem habilitar entrada |
| D14 | Encerramento em lote no Desktop | P2 | M | D08 | Prévia por pasta e ID, confirmação explícita, parada na primeira divergência e relatório parcial |

## Próximas versões

R01 a R03 estão na versão atual do board. Consulte a [retomada da 0.9](ondas/0.9.md).

| ID | Versão | Sequência proposta | Evidência de saída |
|---|---|---|---|
| R01 | 0.9 | Perfis, cofre, sandbox e diagnóstico dos clientes | Expiração recuperável sem acesso cruzado |
| R02 | 0.9 | Configuração efetiva, inventário do repo e prontidão | Projeto legado recebe preparação dirigida e passa na revalidação |
| R03 | 0.9 | Índice incremental, sessões curtas e orçamento | Encontrar fontes esperadas e medir tokens por função em duas worktrees |
| R04 | 0.10 | Entrada local, refinamento e validação | Critério ausente impede iniciar e gera pergunta específica |
| R05 | 0.10 | Conectores de boards por API, mapeamento e importação | Monday e um segundo adaptador usam o mesmo fluxo e reimportar preserva a identidade |
| R06 | 0.10 | Sincronização incremental e escrita autorizada | Conflito preserva edição remota, reconexão evita duplicata |
| R07 | 0.11 | Plano, dependências, simulação e reservas | Duas tarefas compatíveis avançam e uma conflitante espera |
| R08 | 0.11 | Worktrees, execução, eventos e fluxo clicável | Pausa e recuperação mantêm escopo, orçamento e trabalho |
| R09 | 0.11 | Revisão, provas e entrega | Revisão independente detecta falha e exige nova evidência após correção |
| R10 | [0.12 alpha](ondas/0.12.md) → 1.0 | Integração, privacidade e pilotos | Completar o [ensaio de aceite](13-roadmap.md) e registrar limites conhecidos |

## Ondas de validação antes da 1.0

R10 acompanha o aceite completo. Os itens abaixo dividem as pendências em entregas revisáveis. A ordem segue a [revisão de escopo](13-roadmap.md). As versões das próximas ondas serão definidas depois da validação da 0.12 alpha.

| ID | Foco | Evidência de saída |
|---|---|---|
| R11 | [Entrega entre execuções](ondas/entregas.md) · Q36 | Reabrir o plano em outra execução, sem perder dependências ou duplicar o card, e recusar acesso cruzado |
| R12 | Retenção, log bruto e espaço em disco · Q55–Q56 | Desligar captura bruta por padrão e simular expiração por categoria sem remover trabalho pendente |
| R13 | Proteção dos dados privados · Q53 | Validar cofre, rotação, perda da chave e ausência de marcadores privados em banco, WAL, índices e backups |
| R14 | Recuperação de contexto em Rust · Q23 | Restringir busca à sessão autorizada, medir tokens e bloquear leitura entre projetos |
| R15 | Política, escopo e equipes · Q2, Q10, Q39, Q44 e Q72 | Registrar versão da equipe, autonomia e tamanho, com intervenção antes de ampliar o escopo |
| R16 | Pilotos reais · Q77 e Q103 | Registrar duas tarefas reais até o aceite humano com custo, provas e reconciliação no board |

## Registro no monday.com

O board estava vazio no início do cadastro. As 12 tarefas receberam versão v0.8.0, tipo, prioridade, dependências, tamanho relativo e critérios de aceite. O campo numérico de estimativa aguarda definição de unidade. P0 corresponde a Alta e P1 a Média neste lote. O board ainda não tem componente Desktop. Usamos apenas opções existentes quando aplicáveis. Responsáveis e prazos continuam em aberto.

D01 a D12 foram implementados na candidata local. Consulte o [parecer das ondas A a E](ondas/0.8.md). Encerramento em lote e terminal embutido dependem de nova avaliação após o piloto.
