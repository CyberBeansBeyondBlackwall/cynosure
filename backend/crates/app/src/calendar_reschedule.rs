//! Opt-in local rescheduling over the archive import. Never contacts a calendar or mail server.

mod calendar;
mod flow;
mod widget;

pub(crate) use calendar::Installed;
pub(crate) use widget::{ASK as ASK_NODE, ask_registration, preview};
pub use widget::{CalendarDay, CalendarItem, CalendarPreview};

use crate::{Result, UserHost, mail};
use cynosure_contract::{
    channel::{Direction, Payload, RunId, StreamKey},
    journal::Journal,
    types::Value,
};
use cynosure_flow_executor::{Error as FlowError, Start};

/// Select an imported mail event by its ID for an explicit one-shot local run.
/// Repeating the same selection resumes the existing checkpoint; no live inbox polling.
pub async fn start_imported_mail(host: &UserHost, mail_id: &str) -> Result<RunId> {
    let stream = StreamKey {
        plugin: mail::PLUGIN.into(),
        direction: Direction::Inbound,
    };
    let mut cursor = 0;
    loop {
        let rows = host.journal.read_after(stream.clone(), cursor, 128).await?;
        if rows.is_empty() {
            return Err("imported mail event not found".into());
        }
        for envelope in rows {
            cursor = envelope.sequence;
            if let Payload::Event {
                event,
                run: None,
                value: Value::Record(fields),
            } = envelope.payload
                && event == mail::RECEIVED
                && fields.get("id") == Some(&Value::Text(mail_id.into()))
                && matches!(fields.get("source"), Some(Value::Text(s)) if s.starts_with("demo:inbox.csv:"))
            {
                let run = RunId(format!("calendar-reschedule:{cursor}"));
                match host.status(&run).await {
                    Err(err)
                        if matches!(
                            err.downcast_ref::<FlowError>(),
                            Some(FlowError::MissingRun)
                        ) =>
                    {
                        host.start(
                            run.clone(),
                            flow::flow(),
                            Start::Manual(
                                ["received", "subject", "body", "from_email"]
                                    .into_iter()
                                    .map(|k| {
                                        Ok((
                                            k.into(),
                                            fields.get(k).ok_or("missing mail field")?.clone(),
                                        ))
                                    })
                                    .collect::<Result<_>>()?,
                            ),
                        )
                        .await?;
                    }
                    Err(err) => return Err(err),
                    Ok(_) => (),
                }
                return Ok(run);
            }
        }
    }
}
