//! Event bus embutido do Octryx (SQLite WAL + tokio).

pub mod bus;
pub mod clock;
pub mod error;
pub mod sqlite;
mod sqlite_consumers;

pub use bus::{
    Delivery, EventBus, ExpiredReport, Published, SequencedEvent, StateUpdate, TransactionResult,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use error::BusError;
pub use sqlite::SqliteBus;
