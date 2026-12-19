//! Sessões PTY do Octryx: spawn de processos em pseudo-terminal, emulação de terminal,
//! ring buffers, logs, assinantes (`attach`) e gerenciador de sessões. Trilha A da EXEC-003.
//!
//! Implementa [`octryx_core::ScreenView`] para os detectores de `octryx-adapters`.

pub mod attach;
pub mod emulator;
pub mod error;
pub mod manager;
pub mod osc;
pub mod ring;
pub mod session;

pub use attach::{AttachControl, AttachHandle};
pub use emulator::{ScreenSnapshot, TerminalEmulator};
pub use error::PtyError;
pub use manager::{SessionManager, SessionObserver};
pub use osc::{Csi6nDetector, OscExtractor};
pub use ring::RingBuffer;
pub use session::{PtySession, SessionCallbacks, SpawnSpec};
