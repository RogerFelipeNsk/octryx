# 11 · Inteligência operacional

A [base de conhecimento](05-conhecimento-e-contexto.md) explica como o projeto funciona. A memória operacional registra como as entregas acontecem. Uma hipótese útil seria descobrir que tarefas que alteram o mesmo contrato público precisam de revisão conjunta, mesmo quando mexem em arquivos distintos.

## Evolução proposta

1. **Observar.** Registrar tempos de execução, fila e espera humana separadamente, escopo previsto e real, tamanho, tentativas, reaberturas, conflitos, contexto recuperado, modelo e resultado dos checks. Usar IDs locais e evitar prompts, código e segredos.
2. **Agregar.** Separar por projeto, tipo, tamanho e versão do processo. Mostrar amostra, período, falhas e cancelamentos. Invalidar comparações quando a ferramenta ou política mudar significativamente.
3. **Recomendar.** Exibir hipótese, evidência, incerteza e custo. Exemplo ilustrativo, “3 de 5 entregas que alteraram este contrato precisaram de correção. Revisar consumidores antes da implementação?”. Permitir ignorar, testar uma vez ou desativar.
4. **Adaptar com autorização futura.** Limitar o experimento a um projeto, prazo e parâmetros reversíveis. Registrar configuração anterior e restaurá-la se piorar a taxa de aceite, custo ou tempo. Manter permissões, orçamento máximo e revisões obrigatórias sob controle explícito.

## Cálculo local

O núcleo calcula medianas e faixas por classe comparável. Sem histórico adequado, exibir “amostra insuficiente”. Simular o grafo com duração histórica por tarefa, respeitando dependências, reservas e capacidade. Duas tarefas independentes de 10 e 15 minutos seguidas de revisão de 5 dão 20 minutos com dois agentes ou 30 com um, sem espera humana. Separar estimativa de custo de cobrança observada. Nenhuma chamada a modelo para fazer essas contas.

## Experimento Q41

Comparar lead permanente e sob demanda em casos equivalentes, alternando ordem e fixando revisão inicial, modelos, permissões e limites. Incluir bloqueio, replanejamento e retomada. Medir tokens totais, latência de reação, intervenções, falhas e aceite. Se a economia vier acompanhada de perda de continuidade, manter a opção anterior. Publicar a amostra antes de mudar o padrão. Aplicar [retenção e isolamento](08-seguranca-e-privacidade.md) também aos agregados.
