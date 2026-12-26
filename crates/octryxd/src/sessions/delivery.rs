//! Métricas de transporte. Um contador de pendências não entrega conteúdo.
use super::*;

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub channels: BTreeMap<String, Channel>,
    pub distinct_bodies: u64,
    pub repeated_bodies: u64,
    pub legacy_unknown_injections: u64,
}
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub batches: u64,
    pub messages: u64,
    pub bodies: u64,
    pub retries: u64,
    pub bytes: u64,
    pub characters: u64,
    pub empty_waits: u64,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    channel: String,
    bodies: Vec<EventId>,
    messages: usize,
    retries: usize,
    bytes: usize,
    characters: usize,
}

impl Traffic {
    pub(super) fn record(&mut self, kind: &str, value: &Value, seen: &mut HashSet<EventId>) {
        let batch = match kind {
            "message_batch" => match serde_json::from_value::<Batch>(value.clone()) {
                Ok(batch) => batch,
                Err(_) => return,
            },
            "message_delivered" if value.get("measured").is_none() => {
                let Ok(item) =
                    serde_json::from_value::<AgentMessageDeliveredPayload>(value.clone())
                else {
                    return;
                };
                if item.channel == "inject" {
                    self.legacy_unknown_injections += 1;
                }
                let full = matches!(item.channel.as_str(), "read" | "wait");
                Batch {
                    channel: item.channel,
                    bodies: if full { vec![item.message_id] } else { vec![] },
                    messages: 1,
                    retries: 0,
                    bytes: 0,
                    characters: 0,
                }
            }
            _ => return,
        };
        let channel = self.channels.entry(batch.channel.clone()).or_default();
        channel.batches += u64::from(kind == "message_batch");
        channel.messages += batch.messages as u64;
        channel.retries += batch.retries as u64;
        channel.bytes += batch.bytes as u64;
        channel.characters += batch.characters as u64;
        channel.empty_waits += u64::from(batch.channel == "wait" && batch.messages == 0);
        for id in batch.bodies {
            channel.bodies += 1;
            if seen.insert(id) {
                self.distinct_bodies += 1;
            } else {
                self.repeated_bodies += 1;
            }
        }
    }
}

impl SessionEntry {
    pub(crate) async fn measure(
        &self,
        (bus, clock): (&dyn EventBus, &dyn Clock),
        channel: &str,
        messages: usize,
        bodies: Vec<EventId>,
        retries: usize,
        text: &str,
    ) {
        let batch = Batch {
            channel: channel.into(),
            messages,
            bodies,
            retries,
            bytes: text.len(),
            characters: text.chars().count(),
        };
        let task = self.info.lock().expect("session info").task_id.clone();
        if let Err(err) = publish_agent_event_with_run(
            bus,
            &self.id,
            "message_batch",
            task.as_ref(),
            self.run_id.as_ref(),
            clock.now(),
            &batch,
        )
        .await
        {
            warn!(session=%self.id,error=%err,"falha ao registrar lote de mensagens");
        }
    }
}

impl SessionService {
    pub(super) async fn inbox_result(
        &self,
        entry: &SessionEntry,
        consumer: &str,
        deliveries: Vec<Delivery>,
        channel: &str,
    ) -> Result<InboxReadResult, SessionError> {
        let outcomes = crate::wave::new_outcomes(&deliveries);
        let retries = deliveries.iter().filter(|d| d.attempt > 1).count();
        let items = deliveries
            .into_iter()
            .map(delivery_to_inbox_item)
            .collect::<Result<Vec<_>, _>>()?;
        let ids: Vec<_> = items.iter().map(|item| item.message_id).collect();
        if !ids.is_empty() {
            let _ = entry
                .cmd_tx
                .send(SessionSignal::MessagesConsumed(ids.clone()));
            self.emit_message_delivered_batch(entry, &ids, channel)
                .await?;
        }
        let unread = self.report_unread_with_piggyback(entry, consumer).await?;
        let wave_summary = self.completed_wave(entry, &outcomes).await;
        // Não lance um modelo nem gere uma nova mensagem para cada timeout.
        use std::sync::atomic::Ordering;
        let intervention = if !items.is_empty() {
            entry.empty_waits.store(0, Ordering::Relaxed);
            None
        } else if channel == "wait" && entry.empty_waits.fetch_add(1, Ordering::Relaxed) >= 2 {
            Some("Três ou mais esperas sem eventos. Pare de consultar e peça intervenção humana se houver bloqueio.".into())
        } else {
            None
        };
        let result = InboxReadResult {
            intervention,
            wave_summary,
            timed_out: items.is_empty() && channel == "wait",
            items,
            unread,
        };
        let text = serde_json::to_string(&result).map_err(BusError::Serialization)?;
        entry
            .measure(
                (&*self.inner.bus, &*self.inner.clock),
                channel,
                ids.len(),
                ids,
                retries,
                &text,
            )
            .await;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_content_not_repeated_indicators() {
        let id = EventId::new();
        let mut traffic = Traffic::default();
        let mut seen = HashSet::new();
        for channel in ["piggyback", "piggyback", "inject", "wait", "read"] {
            traffic.record(
                "message_delivered",
                &json!({"message_id":id,"channel":channel}),
                &mut seen,
            );
        }
        assert_eq!((traffic.distinct_bodies, traffic.repeated_bodies), (1, 1));
        assert_eq!(traffic.channels["piggyback"].bodies, 0);
        assert_eq!(traffic.legacy_unknown_injections, 1);
    }
}
