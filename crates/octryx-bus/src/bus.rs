//! Interface `EventBus` e tipos de transporte e consumo durável do log.

use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use octryx_core::api::SessionInfo;
use octryx_core::{Event, EventId, SessionId, SubjectFilter, TaskId, TaskState};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::BusError;

/// Resultado da publicação de um evento no log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    /// Número de sequência global atribuído no log.
    pub seq: u64,
    /// `true` se o `EventId` já existia e a publicação foi deduplicada (E9).
    pub duplicate: bool,
}

/// Evento persistido acompanhado de sua sequência global no log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequencedEvent {
    pub seq: u64,
    pub event: Event,
}

/// Entrega recebida por um consumer durável via `fetch()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub seq: u64,
    pub event: Event,
    /// Número da tentativa atual (`1` na primeira entrega, `2` na primeira reentrega etc.).
    pub attempt: u32,
}

/// Resumo do processamento de entregas com prazo vencido num instante `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExpiredReport {
    /// Quantidade de entregas pendentes vencidas prontas para reentrega (`deliveries < max_deliver`).
    pub redeliverable: usize,
    /// Quantidade de entregas que atingiram `max_deliver` e geraram advisory.
    pub max_deliver_exceeded: usize,
}

/// Atualização condicional (CAS) do estado projetado de uma task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateUpdate {
    pub task_id: TaskId,
    /// Revisão esperada no banco (`0` para criação inicial de uma task inexistente).
    pub expected_revision: u64,
    pub new_state: TaskState,
}

/// Resultado de uma transação atômica no bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionResult {
    pub published: Vec<Published>,
}

/// Contrato assíncrono do event bus do Octryx (§6).
pub trait EventBus: Send + Sync {
    /// Publica um evento no log append-only com deduplicação permanente por `EventId`.
    fn publish(&self, event: Event) -> BoxFuture<'_, Result<Published, BusError>>;

    /// Assina eventos que casam com `filter`, fazendo backfill a partir de `from_seq`
    /// (quando `Some`) e seguindo ao vivo sem lacunas nem duplicatas.
    fn subscribe(
        &self,
        filter: SubjectFilter,
        from_seq: Option<u64>,
    ) -> BoxFuture<'_, Result<BoxStream<'static, Result<SequencedEvent, BusError>>, BusError>>;

    /// Última sequência persistida, ou zero quando o log está vazio.
    fn latest_sequence(&self) -> BoxFuture<'_, Result<u64, BusError>> {
        Box::pin(async { Err(BusError::InvalidArgument("sequência indisponível".into())) })
    }

    /// Lê eventos paginados que casam com `filter` a partir de `from_seq`.
    fn list(
        &self,
        filter: &SubjectFilter,
        from_seq: Option<u64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>>;

    /// Executa atualizações de `task_state` com CAS e publica eventos na mesma transação.
    fn transaction(
        &self,
        state_updates: Vec<StateUpdate>,
        events: Vec<Event>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>>;

    /// Confirma a retomada e transfere as pendências na mesma transação.
    fn commit_resume(
        &self,
        events: Vec<Event>,
        pending: std::collections::BTreeMap<String, Vec<u64>>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>> {
        if pending.is_empty() {
            return self.transaction(vec![], events);
        }
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "retomada atômica indisponível".into(),
            ))
        })
    }

    /// Lê o estado atual projetado de uma task.
    fn get_task_state(&self, id: &TaskId) -> BoxFuture<'_, Result<Option<TaskState>, BusError>>;

    /// Cria ou confirma um consumer durável; alterar a configuração de um existente é erro.
    fn ensure_consumer(
        &self,
        name: &str,
        filter: SubjectFilter,
        ack_wait: Duration,
        max_deliver: u32,
    ) -> BoxFuture<'_, Result<(), BusError>>;

    /// Busca até `max` entregas para `consumer` (reentregas vencidas primeiro, depois novos).
    /// Bloqueia por até `wait` via notificação quando não houver entregas disponíveis.
    fn fetch(
        &self,
        consumer: &str,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>>;

    /// Confirma o processamento de `seq` por `consumer`, removendo-o da lista pendente.
    fn ack(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>>;

    /// Rejeita temporariamente `seq` em `consumer`, reagendando após `delay`.
    fn nak(&self, consumer: &str, seq: u64, delay: Duration)
    -> BoxFuture<'_, Result<(), BusError>>;

    /// Retorna o menor prazo pendente posterior à marca do último instante processado
    /// (sem marca, como ao abrir o banco, o menor de todos) para agendamento sem polling.
    fn next_pending_deadline(&self) -> BoxFuture<'_, Result<Option<DateTime<Utc>>, BusError>>;

    /// Processa entregas com prazo vencido no instante atual do `Clock` (gera advisories de `max_deliver`),
    /// sinaliza os canais apenas se houve advisory novo ou entrega com prazo posterior à marca,
    /// e avança a marca até `now`.
    fn process_expired(&self) -> BoxFuture<'_, Result<ExpiredReport, BusError>>;

    /// Atualiza ou reconstrói a projeção `task_state` a partir do log de eventos.
    fn recover_task_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>>;

    /// Atualiza ou reconstrói a projeção `sessions` (D25) a partir do log de eventos `agents.*`.
    fn recover_session_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>>;

    /// Lê a visão projetada de uma sessão na tabela `sessions`.
    fn get_session(&self, id: &SessionId) -> BoxFuture<'_, Result<Option<SessionInfo>, BusError>>;

    /// Lista sessões da projeção `sessions`, filtrando por `include_exited`.
    fn list_sessions(
        &self,
        include_exited: bool,
    ) -> BoxFuture<'_, Result<Vec<SessionInfo>, BusError>>;

    /// Retorna um receptor `watch` notificado sempre que o conjunto de entregas pendentes muda
    /// (`fetch`, `ack`, `nak`, `dismiss_inbox_event`, `remove_consumers` ou `process_expired`
    /// quando há advisory novo ou entrega com prazo posterior à marca).
    fn subscribe_pending_changes(&self) -> watch::Receiver<u64>;

    /// Busca um evento persistido pelo seu `EventId` único.
    fn get_event_by_id(
        &self,
        id: &EventId,
    ) -> BoxFuture<'_, Result<Option<SequencedEvent>, BusError>> {
        let _ = id;
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "get_event_by_id não suportado".to_string(),
            ))
        })
    }

    /// Busca até `max` entregas para `consumer` opcionalmente filtradas por `correlation_id`.
    /// Mensagens não correspondentes são preservadas no inbox para leituras futuras.
    fn fetch_correlated(
        &self,
        consumer: &str,
        correlation_id: Option<EventId>,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        match correlation_id {
            None => self.fetch(consumer, max, wait),
            Some(_) => Box::pin(async {
                Err(BusError::InvalidArgument(
                    "fetch_correlated não suportado".to_string(),
                ))
            }),
        }
    }

    /// Conta quantas mensagens ainda não foram lidas no inbox do `consumer`.
    fn count_unread(&self, consumer: &str) -> BoxFuture<'_, Result<u32, BusError>> {
        let _ = consumer;
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "count_unread não suportado".to_string(),
            ))
        })
    }

    /// Lista os `EventId`s das mensagens ainda não lidas no inbox do `consumer`.
    fn unread_event_ids(&self, consumer: &str) -> BoxFuture<'_, Result<Vec<EventId>, BusError>> {
        let _ = consumer;
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "unread_event_ids não suportado".to_string(),
            ))
        })
    }

    /// Lista todos os eventos pendentes/não lidos do inbox de `consumer` (inclusive entregues e ainda sem ack).
    fn pending_inbox_events(
        &self,
        consumer: &str,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        let _ = consumer;
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "pending_inbox_events não suportado".to_string(),
            ))
        })
    }

    /// Descarta um evento específico do inbox de `consumer` (sem afetar eventos anteriores ou posteriores).
    fn dismiss_inbox_event(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        let _ = (consumer, seq);
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "dismiss_inbox_event não suportado".to_string(),
            ))
        })
    }

    /// Remove os consumers informados e suas entradas em `pending` e `inbox_deferred` numa
    /// transação, sinalizando a mudança de pendências quando alguma linha é removida.
    /// Nomes inexistentes não são erro e o log `events` permanece intacto.
    /// Retorna quantos registros foram removidos da tabela `consumers`.
    fn remove_consumers(&self, names: &[String]) -> BoxFuture<'_, Result<usize, BusError>> {
        let _ = names;
        Box::pin(async {
            Err(BusError::InvalidArgument(
                "remove_consumers não suportado".to_string(),
            ))
        })
    }
}
