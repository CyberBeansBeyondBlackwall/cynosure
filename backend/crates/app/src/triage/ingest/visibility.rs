//! Redacted in-memory diagnostics for explicitly opted-in local replay.

use std::collections::BTreeSet;

use cynosure_contract::channel::RunId;
use cynosure_flow_executor::Status;
use cynosure_llm_client::{Evidence, ToolEvidence};
use serde::Serialize;

use super::Intent;
use crate::{Result, UserHost, triage::STUB};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RepeatVisibility {
    /// Prior live authorities within the receipt/sequence cutoffs and the existing 64-row cap.
    pub prior_live_refs: usize,
    /// Those authorities that could be represented as lookup rows.
    pub lookup_refs: usize,
    pub successful_lookup_pages: usize,
    /// Distinct references on successful results, not semantic matches.
    pub returned_prior_refs: usize,
    pub outcome: VisibilityOutcome,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityOutcome {
    JoinedObservedRef,
    SeparateApprovalPending,
    DecisionWithoutPendingApproval,
    Other,
}

pub(in crate::triage) struct Observation {
    // Internal only: needed to check the exact executor run after the replay drain.
    pending_decision_run: Option<RunId>,
    report: RepeatVisibility,
}

impl Observation {
    pub(super) fn new(
        run: RunId,
        prior_live_refs: usize,
        lookup_refs: usize,
        evidence: &[ToolEvidence],
        intent: &Intent,
    ) -> Self {
        let mut refs = BTreeSet::new();
        let mut successful_lookup_pages = 0;
        for item in evidence {
            if let Evidence::OpenMailDecisions(page) = &item.data {
                successful_lookup_pages += 1;
                refs.extend(page.decisions.iter().map(|row| row.authority_ref.as_str()));
            }
        }
        let outcome = match intent {
            Intent::Join { .. } => VisibilityOutcome::JoinedObservedRef,
            Intent::Decision(_) => VisibilityOutcome::DecisionWithoutPendingApproval,
            _ => VisibilityOutcome::Other,
        };
        Self {
            pending_decision_run: matches!(intent, Intent::Decision(_)).then_some(run),
            report: RepeatVisibility {
                prior_live_refs,
                lookup_refs,
                successful_lookup_pages,
                returned_prior_refs: refs.len(),
                outcome,
            },
        }
    }
}

pub(in crate::triage) async fn read_report(
    host: &UserHost,
) -> Result<Option<Vec<RepeatVisibility>>> {
    let Some(buffer) = host
        .ingestion
        .as_ref()
        .and_then(|ingest| ingest.visibility.as_ref())
    else {
        return Ok(None);
    };
    let observations = std::mem::take(&mut *buffer.lock().expect("replay visibility buffer"));
    let mut reports = Vec::with_capacity(observations.len());
    for Observation {
        pending_decision_run,
        mut report,
    } in observations
    {
        if let Some(run) = pending_decision_run {
            let status = host
                .status(&run)
                .await
                .map_err(|_| "cannot check replay decision status")?;
            if matches!(status, Status::AwaitingApproval(request) if request.node.plugin == STUB) {
                report.outcome = VisibilityOutcome::SeparateApprovalPending;
            }
        }
        reports.push(report);
    }
    Ok(Some(reports))
}
