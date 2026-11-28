use cynosure_contract::{
    channel::InvocationRef,
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Type, Value},
};

use super::{Candidate, Result, record, string, text, web_ask};

const TASK: &str = "Revise the recipient-facing body of the assignment reminder according to the reviewer's comment. Copy the recipient and the assignment title verbatim; keep the message addressed to that recipient and about that assignment. The previous draft is reference data; omit its review instructions and audit metadata. A date requested by the reviewer is wording for this draft only, not a change to the stored deadline. Do not claim that a message was sent or that any action was taken. Do not invent details. If the comment cannot be applied as a wording change, return an empty text.";

pub(super) async fn revise(
    think: &dyn Think,
    invocation: InvocationRef,
    candidate: &Candidate,
    previous: &Value,
    comment: &str,
) -> Result<Value> {
    if comment.trim().is_empty() {
        return Err("empty reminder comment".into());
    }
    let previous_fields = record(previous)?;
    let old_text = string(&previous_fields["text"])?;
    let inputs = [
        ("title".into(), text(&candidate.title)),
        ("recipient".into(), text(&candidate.owner_name)),
        ("previous".into(), text(old_text)),
        ("comment".into(), text(comment)),
    ];
    let revised = think
        .think(ThinkRequest {
            assistant_name: None,
            invocation,
            spec: ThinkSpec {
                effort: None,
                task: TASK.into(),
                inputs: inputs
                    .iter()
                    .map(|(name, _): &(String, Value)| (name.clone(), Type::Text))
                    .collect(),
                response: web_ask::draft_type(),
            },
            inputs: inputs.into(),
        })
        .await?;
    let fields = record(&revised)?;
    let body = fields
        .get("text")
        .map(string)
        .transpose()?
        .unwrap_or_default();
    if fields.len() != 2
        || fields.get("recipient") != previous_fields.get("recipient")
        || body.trim().is_empty()
        || body.trim() == old_text.trim()
        || !body.contains(&candidate.title)
    {
        return Err("invalid revised reminder draft".into());
    }
    Ok(revised)
}
