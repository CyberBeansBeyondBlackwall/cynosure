//! Local Cynosure composition and its browser API.

pub mod api;
pub mod assignment_followup;
mod assistant_work;
pub mod authored_workflows;
mod automation;
pub mod calendar_reschedule;
pub mod chat;
mod demo_clock;
pub mod demo_import;
mod demo_starters;
mod host;
pub mod jury;
pub mod mail;
mod mail_rule;
mod mail_statistics;
#[cfg(unix)]
mod preferences;

pub mod manager;
pub mod meeting_protocol;
pub mod morning_digest;
pub mod scheduler;
pub mod telegram;
pub mod todo;
pub mod triage;
mod web;
pub mod web_ask;
pub mod widget_checks;
#[cfg(unix)]
pub mod workflow_repo;
pub mod workflow_try;

pub use host::{
    AttachMailRepeat, DemoClock, MailDecisionEvidence, MailDecisionOrigin, MailDecisionRef,
    MailDrainError, MailDrainKind, MailDrainStage, NoModel, UserHost, UserStorage,
};
pub use web::{MockUser, WebConfig, router};

type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

#[doc(hidden)]
pub mod reference_preview;

#[doc(hidden)]
pub mod live_morning;
