use std::sync::Arc;

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::types::ComponentDescription;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef},
    slot::{Slot, SlotChange, SlotWrite, SlotWriteReceipt, SlotWriter},
    types::{Type, Value},
};
use cynosure_memory_store::MemoryStore;

use super::{
    Evidence, Task,
    model::{record, text},
};
use crate::Result;

const DETAILS: &str = "MeetingTaskEvidence";

pub(crate) fn register_component(catalog: &mut ComponentCatalog) -> Result<()> {
    let optional = Type::Optional(Box::new(Type::Text));
    catalog.register(ComponentDescription {
        name: DETAILS.into(),
        fields: [
            ("owner".into(), optional.clone()),
            ("date".into(), optional.clone()),
            ("timing".into(), optional.clone()),
            ("condition".into(), optional),
            ("sources".into(), Type::List(Box::new(Type::Text))),
        ]
        .into(),
    })?;
    Ok(())
}

pub(super) async fn record_tasks(
    memory: &Arc<MemoryStore>,
    parent: &InvocationRef,
    tasks: &[Task],
    sources: &Evidence<'_>,
) -> Result<()> {
    let writer = memory.slot_writer()?;
    for (i, task) in tasks.iter().enumerate() {
        let invocation = |kind| InvocationRef {
            run: parent.run.clone(),
            invocation: InvocationId(format!("meeting-task/{}/{i}/{kind}", parent.invocation.0)),
        };
        let source = sources[&task.refs[0]].source;
        let SlotWriteReceipt::Created { entity, .. } = writer
            .write(
                invocation("create"),
                SlotWrite {
                    source: source.into(),
                    change: SlotChange::Create {},
                },
            )
            .await?
        else {
            return Err("expected task creation receipt".into());
        };
        let optional = |s: &Option<String>| Value::Optional(s.as_ref().map(|s| Box::new(text(s))));
        let details = record([
            ("owner", optional(&task.owner)),
            ("date", optional(&task.date)),
            ("timing", optional(&task.timing)),
            ("condition", optional(&task.condition)),
            (
                "sources",
                Value::List(task.refs.iter().map(|r| text(sources[r].source)).collect()),
            ),
        ]);
        let ordinary = record([("title", text(&task.statement)), ("status", text("open"))]);
        for (kind, value) in [("Task", ordinary), (DETAILS, details)] {
            writer
                .write(
                    invocation(kind),
                    SlotWrite {
                        source: source.into(),
                        change: SlotChange::Set {
                            entity: entity.clone(),
                            name: kind.try_into()?,
                            slot: Slot {
                                type_id: kind.into(),
                                value,
                            },
                        },
                    },
                )
                .await?;
        }
    }
    Ok(())
}
