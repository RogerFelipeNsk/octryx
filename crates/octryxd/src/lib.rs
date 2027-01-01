//! Daemon `octryxd`: serviço do Core, Control API e recuperação de projeções.

pub mod approvals;
pub mod clean;
pub mod cycle;
pub mod daemon;
mod delivery;
mod denials;
pub mod destructive;
pub mod error;
mod flow_commands;
mod git_safe;
mod github;
pub mod guardrails;
pub mod landlock;
mod network;
pub mod policy;
mod resume;
mod review;
mod routing;
pub mod rpc;
pub mod runs;
mod sandbox;
pub mod security;
pub mod service;
pub mod sessions;
pub mod usage;
mod wave;
mod workflow;
mod workspace;

pub use daemon::{
    DaemonConfig, DaemonHandle, MAX_UNIX_SOCKET_PATH_BYTES, default_data_dir, start_daemon,
    start_daemon_with_bus, start_daemon_with_octryx_bin, start_daemon_with_probe_for_test,
    validate_socket_path,
};
pub use error::CoreServiceError;
pub use policy::CommandPolicy;
pub use service::CoreService;
pub use sessions::{METHOD_SESSION_METRICS, SessionError, SessionMetrics, SessionService};
