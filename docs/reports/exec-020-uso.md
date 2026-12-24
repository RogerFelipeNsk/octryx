# EXEC-020 — Uso de sessões e entregas

A revisão confrontou os 23 achados com o código, os testes e o histórico de versões. A coluna de evidência aponta para testes ou funções do repositório. As referências ao daemon indicam revisão de código. A validação local desta etapa cobriu os adaptadores com dados simulados.

| Item | Situação | Comportamento e evidência |
| --- | --- | --- |
| A1 | Coberto | Checks e revisão usam o commit de partida do worktree. Ver `checks_and_review_use_the_commit_the_worktree_started_from`. |
| A2 | Coberto | A criação valida a referência. Falha persistente do executor escala sem consumir rodada. Ver `base_ref_validation_on_task_create` e `checks_runner_persistent_error_escalates_without_round_or_feedback`. |
| A3 | Coberto | A recusa do terminal indica as ferramentas de arquivo do Claude. Ver `denied_harness_output_reads_explain_the_file_reader_path` e `reads_only_own_memory_and_own_tool_results`. |
| A4 | Restrição mantida | A memória do projeto continua protegida contra escrita. O guarda em `claude_guard.rs` delimita a leitura. |
| A5 | Orientação | O briefing sugere dados fictícios compatíveis com `octryx-checks/src/sensitive.rs`. O feedback da rodada também mostra exemplos fictícios quando há achados. O detector permanece ativo. Ver `feedback_sugere_dados_ficticios_so_quando_ha_achados`. |
| A6 | Restrição mantida | Se o script global for bloqueado, o briefing orienta seguir sem a skill ou avisar o lead. Ver `WORKER_BRIEFING`. |
| A7 | Coberto | O revisor recebe comando, código de saída, duração e trecho final limitado. Ver `build_reviewer_prompt` e `limita_linhas_bytes_e_total_utf8`. |
| A8 | Orientação | O `LEAD_BRIEFING` indica `spawn_agent` por MCP e desaconselha abrir sessões pelo terminal. |
| A9 | Coberto no perfil atual | O revisor tenta novamente após limite e preserva o worker. Ver `reviewer_limit_then_approval` e `reviewer_limit_timeout`. Não há troca automática de perfil. |
| A10 | Parcial | O detector do Kiro reconhece as opções de permitir uma vez e recusar em tela simulada. O briefing restringe a orientação para temporários. Os hooks de `fs_write` e `str_replace` recusam escrita fora do worktree e do temporário efetivo do worker, inclusive por links. Ver `kiro_worker_write_scope_uses_hook_cwd_and_session_tmp`. Falta confirmar a tela real. Ver `kiro_permission_menu_requires_choices_and_recovers_when_closed`. |
| A11 | Coberto | O erro de API gera aviso, com horário quando informado, e estado ocioso. Ver `lead_stop_failure_notifies_once_sets_warning_and_stop_clears`. |
| A12 | Coberto | A expiração bloqueia o comando e mantém o pedido visível. Ver `expired_stays_open_and_session_kill_cancels_it`. |
| A13 | Coberto por orientação | A recusa do terminal aponta para `read_file` do agy. Ver `denied_harness_output_reads_explain_the_file_reader_path`. |
| A14 | Parcial | O briefing orienta aguardar comandos em segundo plano e o aviso de inatividade. O aviso ao lead orienta conferir o comando em segundo plano quando o último hook indica essa possibilidade. O agy não confirma o fim de cada processo. Ver `aviso_ocioso_orienta_conferir_run_command`. Ver `atividade_cancela_aviso_ocioso`. |
| A15 | Coberto | O mesmo commit em checks ou revisão é recebido sem erro. Ver `entrega_repetida_durante_checks` e `entrega_repetida_durante_revisao`. |
| A16 | Coberto | O encerramento após aprovação preserva branch e worktree. Ver `encerra_apos_prazo_mantem_worktree_e_branch_e_avisa_lead`. |
| A17 | Coberto | A retomada repete a revisão se a entrega permanece intacta. Ver `reviewer_resume_approves_without_new_worker` e `reviewer_resume_with_dirty_tracked_file_uses_worker_path`. |
| A18 | Coberto em simulação | O agy sinaliza o pedido de acesso com opções de resposta e o daemon avisa o lead. O briefing orienta usar `git log`. Ver `agy_harness_permission_prompts_need_response_options_and_restore_busy` e `file_tool_notice_once`. |
| A19 | Coberto | O lead pode atualizar a base após integração. Ver `update_task_base_corrige_escopo_e_valida_regras`. |
| A20 | Coberto em simulação | O adaptador ajusta o terminal do agy quando o sandbox externo está ativo. Ver `os_sandbox_turns_off_the_agy_terminal_sandbox_and_keeps_the_other_settings`. |
| A21 | Coberto | O lead recebe um aviso por período ocioso de dois minutos sem entrega. Ver `worker_ocioso_recebe_um_aviso_por_periodo`. |
| A22 | Coberto | A troca de worker renova o tempo da rodada e preserva o limite total. Ver `reassigned_preserva_epoca_falhas_e_pausas`. |
| A23 | Coberto para o commit de partida | A ociosidade não entrega a base remota. Ver `idle_worker_does_not_deliver_the_commit_it_started_from`. A primeira entrega automática também exige árvore diferente da base conhecida. Ver `idle_worker_does_not_deliver_a_new_commit_with_the_base_tree`. A regra preserva correções posteriores e entregas explícitas. |

## Validação local

`cargo test --offline -p octryx-adapters --lib --test claude_guard --test antigravity` passou. O teste `briefings_cover_delegation_temporary_files_and_pending_commands` cobre as orientações novas. As telas simuladas verificam a transição para `NeedsAttention`, a persistência durante o silêncio e a saída do modal. O detector não responde ao pedido. Nenhum cliente real foi iniciado.
