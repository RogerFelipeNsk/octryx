# 08 · Segurança e privacidade

## Onde ficam os dados

O [daemon atual](../architecture.md) usa SQLite em `<data_dir>/octryx.db`. Mensagens e eventos podem persistir depois do consumo. Um ACK confirma recebimento. Conteúdo de terminal, arquivos produzidos no checkout e dados que o cliente de IA mantém por conta própria têm ciclos de vida distintos. Tratar o banco atual e eventuais registros brutos de PTY como potencialmente legíveis em disco. A proteção abaixo é o alvo de Q49–Q57.

## Quem pode ler o quê

- O daemon identifica o chamador pelo canal autenticado, resolve o perfil e confere ação, projeto, entrega, tarefa, sessão, recurso e validade a cada acesso. IDs enviados pelo agente servem para localizar o recurso.
- Por padrão o agente vê sua atribuição e referências liberadas. Um revisor recebe o diff e provas da revisão correspondente. O orquestrador recebe progresso e resultados das tarefas sob sua responsabilidade.
- Para compartilhar um artefato, registrar concedente, destinatário, objeto, operações e expiração. Limitar a concessão aos direitos originais. Revogar acessos derivados ao encerrar a sessão ou remover o direito de origem. Revogação impede novas leituras. Cópias já entregues exigem tratamento separado.
- Impedir acesso direto ao banco, socket administrativo e cofre pela sandbox. Exercitar também consultas ao índice, exportação, previews, caches e caminhos por links simbólicos. Se faltar isolamento obrigatório, bloquear o perfil e explicar a limitação.

## Proteção e recuperação

Guardar referências de credencial na configuração. Avaliar Keychain no macOS e Secret Service no Linux. Quando o cofre estiver bloqueado ou indisponível, explicar como habilitá-lo e manter operações independentes disponíveis. Nenhum fallback automático para segredo em texto aberto. Separar chaves de dados, autenticação do cliente e acesso ao board.

Criptografar por padrão conteúdo privado persistido com biblioteca mantida e chave protegida pelo cofre. Antes da escolha, testar reinício, troca e perda de chave, pesquisa e custo de I/O. Inspecionar banco, WAL, temporários, índices e backups com marcadores sintéticos. Documentar dados fora do controle do Octryx e limitações de recuperação. Reduzir o conteúdo salvo desde a origem.

Para Claude e demais clientes, verificar leitura, escrita necessária e renovação de autenticação sob o perfil efetivo. Simular expiração com credenciais falsas em diretório temporário. Pedir login pelo cliente quando necessário e revalidar antes de retomar. Manter o isolamento durante a recuperação. Ver [operação](../operacao.md).

## Retenção proposta para o piloto

| Categoria | Prazo inicial sugerido | Contagem |
|---|---|---|
| PTY bruto | Desligado por padrão, 24 h se habilitado | Captura |
| Temporários | 48 h | Último uso |
| Contexto montado | 7 dias | Encerramento da sessão |
| Mensagens | 30 dias | Encerramento da entrega |
| Evidências | 180 dias | Aceite |
| Auditoria mínima | 365 dias | Evento |
| Métricas agregadas | 730 dias | Agregação |

Exibir volume, prazos e prévia da limpeza por projeto. Preservar referências necessárias à retomada e explicar exceções. Expirar também derivados e respeitar a política de cópias de segurança. Testar com relógio controlado e interrupção durante limpeza. Auditar decisão, ator, recurso, instante e motivo sem copiar o conteúdo. Os prazos dependem da revisão do operador.
