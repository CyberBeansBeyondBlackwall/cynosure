use std::{error::Error, fmt};

use cynosure_flow_executor::Error as FlowError;
use rusqlite::{Error as SqlError, ErrorCode};

use super::UserHost;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MailDrainStage {
    Setup,
    ScanActiveMail,
    StartNextMail,
    PollRun,
    DispatchTriage,
    ChatSync,
    Settle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MailDrainKind {
    NotInstalled,
    TerminalRun,
    BudgetExhausted,
    DatabaseBusy,
    DatabaseConstraint,
    Database,
    ExecutorConflict,
    ExecutorState,
    InvalidData,
    Other,
}

/// Content-free diagnostic. Never retain the original error, even as a source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MailDrainError {
    pub stage: MailDrainStage,
    pub kind: MailDrainKind,
}

impl MailDrainError {
    fn classify(stage: MailDrainStage, err: &(dyn Error + 'static)) -> Self {
        use MailDrainKind::*;
        let kind = if err.is::<TerminalMailRun>() {
            TerminalRun
        } else if let Some(err) = err.downcast_ref::<SqlError>() {
            match err {
                SqlError::SqliteFailure(code, _) => match code.code {
                    ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => DatabaseBusy,
                    ErrorCode::ConstraintViolation => DatabaseConstraint,
                    _ => Database,
                },
                _ => Database,
            }
        } else if let Some(err) = err.downcast_ref::<FlowError>() {
            match err {
                FlowError::Conflict => ExecutorConflict,
                FlowError::MissingRun | FlowError::CatalogChanged | FlowError::Invariant(_) => {
                    ExecutorState
                }
                FlowError::Checkpoint(_) | FlowError::Validation(_) => InvalidData,
                FlowError::Journal(source) => return Self::classify(stage, source.as_ref()),
                _ => Other,
            }
        } else if err.is::<serde_json::Error>() {
            InvalidData
        } else {
            Other
        };
        Self { stage, kind }
    }
}

impl fmt::Display for MailDrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stage={:?} kind={:?}", self.stage, self.kind)
    }
}

impl Error for MailDrainError {}

#[derive(Debug)]
pub(super) struct TerminalMailRun;

impl fmt::Display for TerminalMailRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("mail ingestion has a failed run")
    }
}

impl Error for TerminalMailRun {}

impl UserHost {
    /// Drain normal mail runs to completion or a human hold without scheduling
    /// unrelated work. Replay must own the only driver for this database.
    pub async fn drain_mail(&self) -> Result<(), MailDrainError> {
        use MailDrainStage::*;
        if self.ingestion.is_none() {
            return Err(MailDrainError {
                stage: Setup,
                kind: MailDrainKind::NotInstalled,
            });
        }
        for _ in 0..128 {
            let active = self
                .active_mail(true)
                .await
                .map_err(|err| MailDrainError::classify(ScanActiveMail, err.as_ref()))?;
            if active.is_empty() {
                if self
                    .next_mail()
                    .await
                    .map_err(|err| MailDrainError::classify(StartNextMail, err.as_ref()))?
                    .is_none()
                {
                    crate::chat::sync(self)
                        .await
                        .map_err(|err| MailDrainError::classify(ChatSync, err.as_ref()))?;
                    return Ok(());
                }
            } else {
                for run in active {
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(
                            self.executor
                                .poll_with_reply_batch(&run, self.clock.now_ms()),
                        )
                    })
                    .map_err(|err| MailDrainError::classify(PollRun, &err))?;
                }
            }
            self.dispatch_triage()
                .await
                .map_err(|err| MailDrainError::classify(DispatchTriage, err.as_ref()))?;
        }
        Err(MailDrainError {
            stage: Settle,
            kind: MailDrainKind::BudgetExhausted,
        })
    }
}
