# 05 · Conhecimento e engenharia de contexto

**Regra de custo.** Fornecer a menor quantidade de contexto suficiente para executar corretamente a responsabilidade. Permitir aprofundamento e exibir o custo dessa decisão.

## O que indexar

Usar fontes existentes sobre produto, domínio, arquitetura, desenvolvimento, testes, segurança e operação. Permitir categorias adicionais. Cada unidade preserva seção ou símbolo, fonte, revisão, escopo de acesso, custo estimado, relações e evidência. Distinguir observação, inferência, verificação e confirmação humana. Uma alteração pode tornar o registro desatualizado ou conflitante.

## Caminho de uma consulta

1. Identificar projeto, entrega, tarefa, função e revisão da worktree. Limitar a busca aos recursos autorizados, inclusive nos títulos e trechos dos resultados.
2. Começar com a identidade do projeto e o contrato da tarefa. Exibir apenas a parcela relevante do índice.
3. Combinar busca textual local, símbolos, estrutura de código, metadados e relações. Ordenar por relevância e revisão. Usar o grafo para aprofundar se necessário.
4. Entregar um resumo com referências. Permitir solicitar a seção, a função e, por fim, o documento completo.
5. Deduplicar por sessão e revisão. Uma compactação ou troca de agente pode exigir nova leitura. Manter recuperação explícita.
6. Medir tokens fornecidos pelo Octryx e separar estimativas do consumo informado pelo harness. Limites por consulta, documento, sessão e tarefa podem avisar ou exigir expansão autorizada.

Exemplo de consulta sobre validação de CPF. O implementador recebe a função, as chamadas relevantes e testes de normalização. O QA recebe cenários de entrada e comportamento esperado. O revisor recebe o contrato, o diff e referências às regras. O lead recebe o estado do trabalho e os riscos restantes. Regras de autorização continuam sendo aplicadas pelo núcleo.

## Indexação e continuidade

Compartilhar a base imutável por revisão Git e manter uma camada isolada de mudanças por worktree. Atualização, remoção ou troca de revisão invalida apenas entradas afetadas quando a análise for confiável. Recriar um índice inconsistente. Respeitar revogações também em caches e resultados já indexados.

A memória de execução permanece no Octryx. AI Memory pode oferecer fontes complementares autorizadas. Modelos auxiliares locais, embeddings e modos híbridos de custo ficam para V2 ou posterior. Nenhum provedor adicional recebe conteúdo implicitamente.

## Como avaliar

Montar perguntas com fontes esperadas e casos em que a resposta deve ser “indisponível”. Medir presença da fonte entre os primeiros resultados, tokens entregues, latência, consultas repetidas, custo de indexação e erros por falta de contexto. Comparar com leitura ampla na mesma revisão. Um vazamento entre projetos ou worktrees reprova o experimento. Metas numéricas só serão fixadas após medir os pilotos.
