# 06 · Agentes, equipes e skills

| Conceito | Função |
|---|---|
| Cliente ou harness | Programa que executa a sessão |
| Provedor e conta | Serviço e identidade permitidos para os dados do projeto |
| Modelo e perfil | Modelo solicitado e combinação de cliente, parâmetros e limites |
| Função e especialização | Responsabilidade, ferramentas, conhecimento e contrato de resultado |
| Agente e sessão | Executor atribuído e instância temporária de trabalho |

Registrar separado o que está configurado, solicitado e efetivamente confirmado. Mostrar “não informado” quando o cliente não comprovar o modelo, custo ou uso de contexto.

## Catálogo de capacidades

Detectar executável, versão, seleção de modelo, retomada, MCP, telemetria e restrições por plataforma. A consulta de modelos depende das capacidades do cliente. Permitir identificador manual. Separar diagnóstico local, verificação de credenciais, teste de sandbox com recursos temporários e chamada real com custo autorizado.

Uma equipe versionada define perfis preferidos e substitutos por função. A instalação global mantém o limite de acesso. O projeto escolhe entre combinações permitidas. Antes de executar, mostrar a composição, as responsabilidades simultâneas e os impedimentos.

## Responsabilidades e skills

- **Octryx** valida contratos, autorizações, evidências e condições de avanço.
- **Skills de engenharia** orientam refinamento, planejamento, implementação, análise de segurança, revisão e entrega.
- **Skills do projeto** explicam domínio, padrões internos, migrations e procedimentos aplicáveis.
- **Harness** fornece capacidades específicas quando disponíveis.
- **Conector** executa operações externas autorizadas e devolve referências verificáveis.

Registrar origem e versão das skills usadas. Carregá-las por etapa. Uma instrução de skill não autoriza ações por si mesma. Começar com responsabilidades existentes e especializar conforme a necessidade, incluindo análise de produto, arquitetura, frontend, backend, banco, QA, revisão, GitFlow, release e documentação.

## Ciclo de vida

Preferir sessões curtas com um resultado definido. Reutilizar uma sessão recente apenas se a relação entre tarefas e o custo justificarem. O handoff registra objetivo restante, alterações, evidências, decisões, riscos, referências e próximo passo. Preservar revisões e tentativas ao trocar o agente.

| Ocorrência | Conduta |
|---|---|
| Cota esgotada ou serviço indisponível | Avaliar perfil alternativo autorizado para os mesmos dados |
| Login expirado | Suspender atribuições ao perfil, preservar trabalho e oferecer recuperação humana |
| Acesso negado ou violação | Manter restrição e registrar ocorrência. Trocar de perfil não pode contorná-la |
| Falha repetida sem progresso | Consolidar evidência, avaliar nova sessão, replanejar ou escalar |
| Dúvida de produto | Solicitar decisão ao responsável e liberar trabalho independente |

O revisor recebe uma sessão separada e somente leitura por padrão. Níveis adicionais podem exigir outra conta, modelo, provedor ou aceite humano. A troca de conta precisa de isolamento comprovado.

**Experimento Q41.** Comparar um lead interativo permanente com um lead convocado por eventos nas mesmas tarefas. Medir custo, latência, correções, perda de decisões e retomadas. A alternativa sob demanda só vira padrão se preservar a qualidade e a continuidade.
