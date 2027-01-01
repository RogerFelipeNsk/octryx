# 14 · MVP do Desktop 0.8

**Pergunta de produto** — consigo acompanhar duas equipes e resolver uma decisão com segurança sem procurar em qual terminal o agente está?

## Demonstração de saída

1. Instalar o Desktop, localizar o daemon e abrir a visão global. Sem daemon, receber um diagnóstico acionável.
2. Com uma run ativa e 32 pausadas, ver zero intervenções quando ninguém precisa de ajuda. Filtrar por pasta e identificar o agente, modelo disponível e tarefa atual.
3. Gerar um pedido controlado. Abrir pela notificação, revisar comando, regra, alvos e sessão. Confirmar. Ver o resultado no daemon e na TUI.
4. Resolver um segundo pedido pela TUI enquanto o detalhe permanece aberto. O Desktop informa a mudança e impede uma segunda decisão.
5. Retomar uma pausa de teste. Encerrar outra descartável após confirmação. Ver histórico e distinguir decisão de execução.
6. Editar uma opção global e uma de projeto, verificar a origem efetiva na CLI e rejeitar configuração inválida.
7. Fechar e reabrir a janela. Confirmar que a execução ativa continuou e as pausadas ficaram paradas.

## Compromisso da primeira versão

Entregar janela Tauri com marca oficial, visão global e por projeto, equipes, fila, decisões, pausas individuais, histórico, configurações essenciais, avisos e bandeja onde disponíveis. Validar macOS primeiro e Linux na mesma versão. Preservar CLI e TUI. Registrar diferenças de integração com o sistema.

A primeira fatia utilizável termina na onda B em leitura. A onda C permite decisões. As ondas D e E completam operação e distribuição. O [backlog](15-backlog.md) separa experimentos opcionais das condições de lançamento.

Ficam fora do aceite da 0.8 o terminal interativo embutido, encerramento em lote pelo Desktop, assistente completo de onboarding, board nativo, motor de entregas, editor de fluxo e aprendizado adaptativo. O [roteiro](13-roadmap.md) situa essas capacidades na evolução do produto.

**Bloqueiam a publicação** uma ação no alvo errado, duplicidade, vazamento, alteração sem confirmação, perda de trabalho, reconexão que exibe estado falso como atual ou ausência de validação do caminho crítico nos sistemas alvo.
