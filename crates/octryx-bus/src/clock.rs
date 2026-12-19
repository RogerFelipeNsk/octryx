//! Abstração de relógio injetável (decisão E10).

use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};

/// Fonte de tempo usada por prazos de ack, reentrega e timestamps do bus.
pub trait Clock: Send + Sync {
    /// Retorna o instante atual em UTC.
    fn now(&self) -> DateTime<Utc>;
}

/// Relógio real baseado no sistema operacional.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Relógio determinístico controlável manualmente para testes sem `sleep`.
#[derive(Debug)]
pub struct ManualClock {
    current: Mutex<DateTime<Utc>>,
}

impl ManualClock {
    /// Cria um relógio manual inicializado em `initial`.
    #[must_use]
    pub fn new(initial: DateTime<Utc>) -> Self {
        Self {
            current: Mutex::new(initial),
        }
    }

    /// Avança o relógio pela duração informada.
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.current.lock().expect("manual clock mutex poisoned");
        *guard += delta;
    }

    /// Avança o relógio em milissegundos.
    pub fn advance_ms(&self, ms: i64) {
        self.advance(Duration::milliseconds(ms));
    }

    /// Define explicitamente o instante atual.
    pub fn set(&self, ts: DateTime<Utc>) {
        let mut guard = self.current.lock().expect("manual clock mutex poisoned");
        *guard = ts;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.current.lock().expect("manual clock mutex poisoned")
    }
}
