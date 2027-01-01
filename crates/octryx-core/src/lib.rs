//! Tipos de domínio, subjects, validação de contratos, máquina de estados e schemas do Octryx.

pub mod access;
pub mod api;
pub mod config;
pub mod domain;
pub mod error;
mod functions;
pub mod git_snapshot;
pub mod ids;
pub mod project;
pub mod readiness;
pub mod schemas;
pub mod session;
pub mod state;
pub mod subject;

pub use config::{
    AgentProfile, ChecksNetworkMode, CodexSandboxMode, DaemonConfig, ExecutionMode, FunctionConfig,
    GuardrailsConfig, LeadSandboxMode, McpConfig, OctryxConfig, OpenWorkersMode, PauseConfig,
    ReviewerRoleConfig, RolesConfig, RunConfig, SandboxConfig, SandboxProfile, StrictConfig,
    UiConfig, WorkerSandboxMode, WorkflowConfig,
};

pub use domain::{
    Event, EventBuilder, EventDraft, Limits, Message, MessageKind, MessageRefs, Severity, Task,
    TaskStatus, Verdict, VerdictItem, VerdictKind,
};
pub use error::{FieldError, TaskValidationError, ValidationError};
pub use ids::{DeliveryId, EventId, Participant, RunId, SessionId, TaskId};
pub use session::{
    OscSequence, ScreenView, SessionRole, SessionState, StartupDialog, StartupDialogKind,
    StateChange, StateSource,
};
pub use state::{ApplyError, TaskState, TransitionError, transition};
pub use subject::{Subject, SubjectFilter};
pub mod workspace;
