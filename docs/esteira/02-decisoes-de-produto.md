# 02 · Registro das 103 decisões

Síntese das respostas, com as ressalvas do operador. As escolhas posteriores substituem alternativas anteriores quando indicado. A distribuição por versão está no [roadmap](13-roadmap.md).

## Fundamentos

| ID | Decisão |
|---|---|
| Q1 | O núcleo controla as etapas e valida as condições de avanço. |
| Q2 | Oferecer níveis de rigor e perfis de acesso configuráveis. |
| Q3 | Usar o orquestrador para investigar o projeto e conduzir o onboarding. |
| Q4 | Avaliar prontidão pelo tipo e risco da tarefa. |
| Q5 | Permitir entregas sem board externo. |
| Q6 | Centralizar integrações e configurar credenciais com segurança. |
| Q7 | Refinar tarefas incompletas antes da implementação. |
| Q8 | Preservar continuidade ao trocar de orquestrador. |
| Q9 | Permitir processos variados e personalizáveis. |
| Q10 | Suportar os quatro modos de autonomia. |

## Preparação

| ID | Decisão |
|---|---|
| Q11 | Diagnóstico em Rust antes da interpretação por IA. |
| Q12 | Evoluir o setup para um assistente inicial. |
| Q13 | Atender projetos novos, existentes e legados. |
| Q14 | Exibir indicadores de saúde, evidências e bloqueios independentes da pontuação. |
| Q15 | Oferecer tarefas de preparação para resolver lacunas. |
| Q16 | Organizar conhecimento em categorias extensíveis. |
| Q17 | Integrar AI Memory opcionalmente. |
| Q18 | Registrar procedência, confiança, desatualização e conflitos. |
| Q19 | Revalidar incrementalmente fontes alteradas. |
| Q20 | Manter um mapa estrutural de componentes e dependências. |
| Q21 | Disponibilizar diagnóstico contínuo. |
| Q22 | Separar configurações globais, compartilhadas e locais privadas. |

## Contexto e custo

| ID | Decisão |
|---|---|
| Q23 | Motor de recuperação local em Rust. |
| Q24 | Carregamento progressivo por necessidade. |
| Q25 | Busca híbrida, começando com mecanismos determinísticos. |
| Q26 | Indexar unidades com sentido próprio e referência à origem. |
| Q27 | Especializar o contexto por função, etapa e tarefa. |
| Q28 | Definir orçamentos configuráveis e expansão controlada. |
| Q29 | Deduplicar por sessão e revisão, permitindo recuperar conteúdo perdido. |
| Q30 | Compartilhar a base do índice e isolar mudanças de worktree. |
| Q31 | Compartilhar referências versionadas entre agentes. |
| Q32 | Prevenir sessões longas pela decomposição. Preparar handoffs quando necessário. |
| Q33 | Adiar modelos auxiliares e modos avançados de custo para V2 ou posterior. |
| Q34 | Medir qualidade e custo do contexto desde a primeira versão do motor. |
| Q35 | Manter avaliações reproduzíveis de recuperação. |

## Trabalho e execução

| ID | Decisão |
|---|---|
| Q36 | Entrega independente de runs e sessões, com mapa de conflitos para paralelismo. |
| Q37 | Avaliar complexidade antes de implementar. |
| Q38 | Uma tarefa deve produzir um resultado coerente, verificável e economicamente razoável. |
| Q39 | Usar tamanhos XS a XL, calibrados pelo histórico. |
| Q40 | Preferir nova sessão para trabalho independente. Reutilizar quando houver vantagem comprovável. |
| Q41 | Experimentar orquestração sob demanda e comparar com lead permanente antes de adotar. |
| Q42 | Executar rotinas determinísticas no núcleo. |
| Q43 | Usar eventos para liberar trabalho e convocar decisões. |
| Q44 | Detectar expansão de escopo e replanejar antes de ampliar acesso. |
| Q45 | Limitar tentativas por sessão, tarefa e entrega, preservando o consumo acumulado. |
| Q46 | Usar contratos estruturados e controlar acesso aos resultados persistidos. |
| Q47 | Calcular previsões no núcleo sem chamar IA para a conta. |
| Q48 | Coletar métricas primeiro e desenvolver memória operacional progressivamente. |

## Dados, paralelismo e aprendizado

| ID | Decisão |
|---|---|
| Q49 | Evoluir o SQLite embarcado e separar responsabilidades lógicas dos dados. |
| Q50 | Mediar o acesso dos agentes aos dados internos pelo daemon. |
| Q51 | Combinar permissões por função, recurso, projeto, entrega, tarefa e sessão. |
| Q52 | Delegar acesso temporário dentro das permissões existentes, com auditoria. |
| Q53 | Criptografar por padrão os dados privados sob gestão do Octryx. |
| Q54 | Usar cofre por plataforma e verificar compatibilidade com sandbox, especialmente Claude. |
| Q55 | Automatizar expiração por categoria e ciclo de vida, com TTL configurável. |
| Q56 | Dar ao operador uma visão do armazenamento e controles de privacidade. |
| Q57 | Auditar acessos, compartilhamento e revogações com conteúdo mínimo. |
| Q58 | Analisar conflitos técnicos, semânticos e de capacidade antes de distribuir tarefas. |
| Q59 | Reservar recursos com proprietário, validade e recuperação após falhas. |
| Q60 | Reavaliar o agendamento quando mudar o estado do trabalho. |
| Q61 | Criar memória operacional distinta do conhecimento do projeto. Aprofundar sua evolução. |
| Q62 | Começar observando, depois recomendar e só então adaptar dentro de limites autorizados. |

## Clientes e equipes

| ID | Decisão |
|---|---|
| Q63 | Catálogo de clientes e capacidades sobre os adapters existentes. |
| Q64 | Separar cliente, provedor, modelo, perfil, função, agente e sessão. |
| Q65 | Descobrir modelos quando confiável e aceitar configuração manual. |
| Q66 | Suportar múltiplas identidades onde houver isolamento comprovado. |
| Q67 | Separar autenticação dos clientes, conectores e identidades internas. |
| Q68 | Verificar o cliente dentro do ambiente efetivo de execução. |
| Q69 | Especializar requisitos de sandbox por cliente, subordinados à política global. |
| Q70 | Recuperar autenticação preservando trabalho e tarefas independentes. |
| Q71 | Trocar perfis somente entre alternativas autorizadas e compatíveis. |
| Q72 | Manter equipes reutilizáveis e versionadas. |
| Q73 | Configurar especializações com skills e contratos próprios. |
| Q74 | Exigir revisão independente, em sessão separada e somente leitura por padrão. |
| Q75 | Simular a execução antes de iniciar agentes ou produzir efeitos externos. |

## Escopo, interface e integrações

| ID | Decisão |
|---|---|
| Q76 | Priorizar um caminho completo e simples antes de aprofundar cada componente. |
| Q77 | Usar o Octryx e outros projetos em andamento como pilotos. |
| Q78 | Antecipar a interface gráfica. A escolha técnica final está em Q93. |
| Q79 | Entregar ondas pequenas, utilizáveis e verificáveis. |
| Q80 | Selecionar testes por impacto e validar a seleção contra a suíte completa. |
| Q81 | Preservar Rust, React e TypeScript. O servidor HTTP obrigatório foi substituído em Q93. |
| Q82 | Fazer da interface gráfica a experiência principal, preservando CLI e TUI. |
| Q83 | Exibir fluxo clicável e status do board ao lado do estado técnico. |
| Q84 | Validar usabilidade e limitações do terminal integrado antes do controle interativo. |
| Q85 | Oferecer dashboard global com navegação por projeto. |
| Q86 | Configurar processos e setup pela interface com a identidade visual oficial. |
| Q87 | Compartilhar validações de setup global e de projeto com a CLI. |
| Q88 | Começar com um conector. A prioridade do ClickUp foi revista em Q97. |
| Q89 | Evoluir de leitura para sincronização bidirecional autorizada com baixo custo de consulta. |
| Q90 | Começar com lista e detalhes, deixando Kanban completo para depois. |
| Q91 | Iniciar por texto, Markdown ou board. Ampliar entradas progressivamente. |
| Q92 | Adicionar assistente contextual após o dashboard inicial. |
| Q93 | Tauri 2, Rust, React e TypeScript em janela própria. Navegador opcional no futuro. |
| Q94 | Distribuir Desktop e CLI separadamente, integrados ao mesmo daemon. |
| Q95 | Inicialização com o sistema opcional e sem retomada automática por padrão. |
| Q96 | Validar primeiro no macOS e incluir Linux desde cedo. Windows posterior. |
| Q97 | monday.com primeiro para o Octryx. ClickUp separado para a empresa. Sincronização incremental local. |

## Execução do plano

| ID | Decisão |
|---|---|
| Q98 | Manter monorepo, modularizar conforme a necessidade e separar verificações por componente. |
| Q99 | Desktop na 0.8, preparação na 0.9, board e tarefas na 0.10, motor de entrega na 0.11. |
| Q100 | Priorizar velocidade. Dados experimentais podem ser recriados. Dispensar migrações e retrocompatibilidade obrigatórias nesta fase. |
| Q101 | Medir desempenho e custo de validação por onda, usando cenários reproduzíveis. |
| Q102 | Planejar localmente, revisar e só depois cadastrar e acompanhar as entregas no monday.com. |
| Q103 | A 1.0 exige uma esteira completa, confiável, segura e utilizável em projetos reais. |
