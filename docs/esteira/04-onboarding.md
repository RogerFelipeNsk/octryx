# 04 · Onboarding e prontidão

**Objetivo da 0.9.** Preparar um repositório real sem exigir que o dono reescreva documentação ou responda perguntas que o código já esclarece.

## Três verificações independentes

| Dimensão | Pergunta | Exemplo de impedimento | Como resolver |
|---|---|---|---|
| Projeto | Há contexto e uma forma de verificar esta mudança? | A API e a documentação discordam sobre uma regra fiscal | Apresentar fontes e obter decisão do responsável |
| Equipe | Há um executor autorizado e um validador compatível? | Cliente instalado, renovação de login indisponível no sandbox | Recuperar autenticação ou selecionar perfil permitido |
| Tarefa | O resultado é observável e o escopo está limitado? | “Melhorar performance” sem cenário ou meta | Medir a base e negociar o critério de aceite |

A classificação de um requisito pode ser **verificado**, **pendente**, **bloqueado**, **conflitante** ou **não aplicável**. Separar obrigatoriedade de evidência. Se houver percentual, mostrar quantos requisitos aplicáveis foram verificados. Um bloqueio obrigatório continua impedindo aquela etapa mesmo com cobertura alta.

## Fluxo do assistente

1. **Global.** Descobrir clientes, escolher perfil inicial, permissões, limites e notificações. Permitir voltar depois a integrações opcionais.
2. **Repositório.** Identificar raiz, componentes, linguagens, arquivos de versão, comandos declarados, CI, testes, políticas e referências. Essa varredura não executa scripts encontrados nem chama modelos.
3. **Análise do lead.** Pedir interpretação das lacunas prioritárias e formular perguntas curtas com impacto. Distinguir leitura de um comando de sua execução bem-sucedida.
4. **Proposta.** Mostrar diferenças no TOML, referências à documentação, conhecimento a criar e tarefas de melhoria. Aplicar mudanças autorizadas e reavaliar.
5. **Simulação.** Exibir o que seria executado e o que ainda precisa de prova. Sem criação de worktree, consumo de IA ou mudança no board durante a simulação.

## O mínimo depende do trabalho

| Trabalho | Necessário para começar | Pode esperar |
|---|---|---|
| Investigação | Pergunta, escopo de leitura, limite de tempo e formato da resposta | Pipeline de publicação |
| Correção | Reprodução ou teste de caracterização, escopo, comportamento esperado e validação | Deploy se o marco for revisão |
| Alteração fiscal | Regras relevantes confirmadas, exceções, dados seguros e responsável pelo aceite | Integrações sem relação com o domínio |
| Preparação de legado | Lacuna identificada, intervenção limitada e prova da melhoria | A própria capacidade que a tarefa vai criar |
| Release | Artefato, revisão, CI aplicável, autorização, verificação e reversão | Ferramentas alheias à publicação |

Projeto novo começa pela visão, requisitos, arquitetura, tecnologia e backlog. Projeto existente reaproveita as fontes atuais. Legado recebe preparação incremental. A classificação sugerida pelo diagnóstico é editável.

## Configuração e conhecimento

Exibir valor efetivo e origem de cada campo. Preservar os limites globais e diferenciar a configuração atual daquela usada ao abrir uma run. O terceiro escopo local privado é uma proposta a especificar antes de implementá-lo. Não misturar identidades pessoais com o material compartilhado no Git.

Reutilizar `octryx setup`, `octryx setup --project`, `octryx config show`, `octryx-playbook.md` e o [fluxo de operação](../operacao.md). O assistente deve mostrar por que algo foi bloqueado e apontar a correção mais curta.
