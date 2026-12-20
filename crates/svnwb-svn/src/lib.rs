//! SVNWorkBench 的 svn 命令行层：类型化操作、单任务调度、认证/证书重试与日志。

pub mod binary;
pub mod collection;
pub mod command;
pub mod hub;
pub mod local;
pub mod runner;
pub mod types;

pub use binary::{SVN_BIN_ENV, resolve_svn_bin, svn_command};
pub use command::{DEFAULT_LOG_LIMIT, LogSource, MAX_LOG_LIMIT, SvnOp};
pub use hub::{Hub, HubOptions};
pub use runner::{AUTH_HINTS, CERT_HINTS, Credentials, contains_any, decorate, render_command};
pub use types::{Event, LogKind, Reply, StartError, TaskError, TaskErrorKind, TaskResult};
