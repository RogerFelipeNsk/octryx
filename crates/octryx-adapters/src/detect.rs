//! Trait de detecção de estado e filtro que não repete o mesmo estado.

use std::time::Duration;

use octryx_core::{OscSequence, ScreenView, SessionState, StateChange};

use crate::hook::HookEvent;

/// Aviso reconhecido na tela que não representa uma transição de estado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenSignal {
    /// Categoria estável do aviso.
    pub kind: String,
    /// Primeira linha de detalhe apresentada pelo harness.
    pub detail: String,
}

/// Observa a saída de uma sessão e devolve mudanças de estado.
///
/// Cada método devolve `None` quando o evento não altera a conclusão do detector.
/// Implementações expostas por [`crate::Adapter::detector`] devem passar por
/// [`Deduping`], que suprime um estado igual ao último entregue (G6: só o estado,
/// não a fonte nem o detalhe).
pub trait StateDetector: Send {
    /// Bytes brutos lidos do PTY.
    fn on_output(&mut self, bytes: &[u8]) -> Option<StateChange>;

    /// Sequência OSC já extraída do fluxo.
    fn on_osc(&mut self, osc: &OscSequence) -> Option<StateChange>;

    /// Snapshot atual da tela.
    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange>;

    /// Sinais informativos da tela que não alteram o estado da sessão.
    fn on_screen_signals(&mut self, _screen: &dyn ScreenView) -> Vec<ScreenSignal> {
        Vec::new()
    }

    /// Hook ou notify já normalizado.
    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange>;

    /// Tempo sem saída nova.
    fn on_silence(&mut self, elapsed: Duration) -> Option<StateChange>;

    /// Processo encerrado. `code` é `None` quando o status não é um exit code.
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange>;

    /// Reconhece um modal de inicialização na tela (D27). O daemon chama enquanto a
    /// sessão ainda não chegou a `Idle` e decide, pela política, se aplica `response`.
    fn on_startup_screen(
        &mut self,
        _screen: &dyn ScreenView,
    ) -> Option<octryx_core::StartupDialog> {
        None
    }
}

/// Encadeia um detector e descarta a mudança cujo estado é o mesmo da última entregue.
#[derive(Debug)]
pub struct Deduping<T> {
    inner: T,
    last: Option<SessionState>,
}

impl<T> Deduping<T> {
    /// Envolve `inner`.
    #[must_use]
    pub fn new(inner: T) -> Self {
        Self { inner, last: None }
    }

    fn gate(&mut self, change: Option<StateChange>) -> Option<StateChange> {
        match change {
            Some(change) if self.last == Some(change.state) => None,
            Some(change) => {
                self.last = Some(change.state);
                Some(change)
            }
            None => None,
        }
    }
}

impl<T: StateDetector> StateDetector for Deduping<T> {
    fn on_output(&mut self, bytes: &[u8]) -> Option<StateChange> {
        let change = self.inner.on_output(bytes);
        self.gate(change)
    }

    fn on_osc(&mut self, osc: &OscSequence) -> Option<StateChange> {
        let change = self.inner.on_osc(osc);
        self.gate(change)
    }

    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        let change = self.inner.on_screen(screen);
        self.gate(change)
    }

    fn on_screen_signals(&mut self, screen: &dyn ScreenView) -> Vec<ScreenSignal> {
        self.inner.on_screen_signals(screen)
    }

    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        let change = self.inner.on_hook(event);
        self.gate(change)
    }

    fn on_silence(&mut self, elapsed: Duration) -> Option<StateChange> {
        let change = self.inner.on_silence(elapsed);
        self.gate(change)
    }

    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        let change = self.inner.on_exit(code);
        self.gate(change)
    }

    fn on_startup_screen(&mut self, screen: &dyn ScreenView) -> Option<octryx_core::StartupDialog> {
        self.inner.on_startup_screen(screen)
    }
}
