use cynosure_contract::{
    approval::CapabilityApproval,
    chat::*,
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, EntityId, Type, Value},
};
use cynosure_plugin_channels::ReceivedCommand;
use uuid::Uuid;

use crate::{Result, UserHost, morning_digest};

pub(super) const SHOW: &str = "show";

/// Ordinary data-edge input, not a privileged plugin or an approval request.
pub fn show_registration() -> NodeRegistration {
    let variants = [
        ("text".into(), Some(Type::Text)),
        (
            "entity".into(),
            Some(Type::Record(
                [("id".into(), Type::EntityRef), ("label".into(), Type::Text)].into(),
            )),
        ),
    ]
    .into();
    NodeRegistration {
        key: NodeKey {
            plugin: "web".into(),
            name: SHOW.into(),
        },
        inputs: [
            ("text".into(), Type::List(Box::new(Type::Sum(variants)))),
            ("service".into(), Type::Bool),
            ("notification".into(), Type::Optional(Box::new(Type::Text))),
        ]
        .into(),
        outputs: Default::default(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

/// Mail links come from published notifications. The generic show port keeps
/// its original text and entity variants.
pub fn show_inputs(text: ChatText, service: bool, notification: Option<String>) -> Bindings {
    let parts = text
        .into_iter()
        .map(|part| {
            let (variant, value) = match part {
                TextPart::Text { text } => ("text", Value::Text(text)),
                TextPart::Mail { label, .. } => ("text", Value::Text(label)),
                TextPart::Entity { id, label } => (
                    "entity",
                    Value::Record(
                        [
                            ("id".into(), Value::EntityRef(EntityId(id.0.to_string()))),
                            ("label".into(), Value::Text(label)),
                        ]
                        .into(),
                    ),
                ),
            };
            Value::Sum {
                variant: variant.into(),
                payload: Some(Box::new(value)),
            }
        })
        .collect();
    [
        ("text".into(), Value::List(parts)),
        ("service".into(), Value::Bool(service)),
        (
            "notification".into(),
            Value::Optional(notification.map(|s| Box::new(Value::Text(s)))),
        ),
    ]
    .into()
}

pub(super) fn show(inputs: &Bindings) -> Result<(ChatBody, Option<String>)> {
    let (Some(Value::List(parts)), Some(Value::Bool(service)), Some(Value::Optional(notification))) = (
        inputs.get("text"),
        inputs.get("service"),
        inputs.get("notification"),
    ) else {
        return Err("invalid show input".into());
    };
    let text = parts
        .iter()
        .map(|v| match v {
            Value::Sum {
                variant,
                payload: Some(v),
            } => match (variant.as_str(), v.as_ref()) {
                ("text", Value::Text(text)) => Ok(TextPart::Text { text: text.clone() }),
                ("entity", Value::Record(fields)) => {
                    match (fields.get("id"), fields.get("label")) {
                        (Some(Value::EntityRef(id)), Some(Value::Text(label)))
                            if !label.trim().is_empty() =>
                        {
                            Ok(TextPart::Entity {
                                id: ChatEntityId(Uuid::parse_str(&id.0)?),
                                label: label.clone(),
                            })
                        }
                        _ => Err("invalid entity link".into()),
                    }
                }
                _ => Err("invalid text part".into()),
            },
            _ => Err("invalid show text".into()),
        })
        .collect::<Result<_>>()?;
    let notification = match notification.as_deref() {
        None => None,
        Some(Value::Text(text)) => Some(text.clone()),
        _ => return Err("invalid chat notification".into()),
    };
    Ok((
        if *service {
            ChatBody::Service { text }
        } else {
            ChatBody::Assistant { text }
        },
        notification,
    ))
}

/// Meetings in time order with the agent's grouping. The gaps stay in the
/// payload for older readers; the widget draws only meetings.
pub(crate) fn day_entries(
    digest: &morning_digest::DigestDay,
) -> Result<(Vec<DayEntry>, Vec<DayGroup>)> {
    let day = meeting_entries(&digest.meetings)?;
    let groups = digest
        .groups
        .iter()
        .map(|g| DayGroup {
            label: g.label.clone(),
        })
        .collect::<Vec<_>>();
    crate::widget_checks::into_result(crate::widget_checks::day_grouping(&day, &groups))?;
    Ok((day, groups))
}

pub(super) fn meeting_entries(meetings: &[morning_digest::DigestMeeting]) -> Result<Vec<DayEntry>> {
    let mut meetings = meetings
        .iter()
        .map(|m| {
            Ok((
                m.start.parse::<chrono::DateTime<chrono::FixedOffset>>()?,
                m.end.parse::<chrono::DateTime<chrono::FixedOffset>>()?,
                m,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    meetings.sort_by_key(|(start, _, _)| *start);
    let mut day = vec![];
    let mut end: Option<chrono::DateTime<chrono::FixedOffset>> = None;
    for (start, until, meeting) in meetings {
        if let Some(previous) = end
            && previous < start
        {
            day.push(DayEntry::Free {
                start: previous.to_rfc3339(),
                end: start.to_rfc3339(),
            });
        }
        end = Some(end.map_or(until, |previous| previous.max(until)));
        day.push(DayEntry::Meeting {
            title: meeting.title.clone(),
            start: meeting.start.clone(),
            end: meeting.end.clone(),
            group: meeting.group,
        });
    }
    Ok(day)
}

fn summary(
    filling: morning_digest::Filling,
    task_limit: u32,
    research: Option<morning_digest::investigate::Stored>,
) -> MorningSummary {
    let mut notes = vec![];
    for task in &filling.tasks {
        if let Some(text) = &task.note {
            notes.push(MorningNote {
                target: MorningTarget::Task {
                    id: task.id.clone(),
                },
                text: text.clone(),
            });
        }
    }
    for meeting in &filling.meetings {
        if let Some(text) = &meeting.note {
            notes.push(MorningNote {
                target: MorningTarget::Meeting {
                    index: meeting.index,
                },
                text: text.clone(),
            });
        }
    }
    let (moves, draft) = match research {
        Some(stored) => (
            stored
                .draft
                .decisions
                .into_iter()
                .filter(|f| !f.outcomes.is_empty())
                .map(|f| DecisionMoves {
                    decision: f.id,
                    outcomes: f
                        .outcomes
                        .into_iter()
                        .map(|o| match uuid::Uuid::parse_str(o.entity.trim()) {
                            Ok(id) => vec![TextPart::Entity {
                                id: ChatEntityId(id),
                                label: o.text.trim().trim_end_matches('.').into(),
                            }],
                            Err(_) => plain(o.text.trim().trim_end_matches('.')),
                        })
                        .collect(),
                })
                .collect(),
            Some(stored.entity),
        ),
        None => (vec![], None),
    };
    MorningSummary {
        decisions: filling.decisions,
        tasks: filling.tasks.into_iter().map(|t| t.id).collect(),
        task_limit,
        folded: filling.folded,
        notes,
        moves,
        draft,
    }
}

pub(crate) async fn publish_command(host: &UserHost, command: &ReceivedCommand) -> Result<()> {
    let key = format!("web/{}", command.sequence());
    if host.chat.published(&key)? {
        return Ok(());
    }
    let mut rule_items = vec![];
    let mut cards = std::collections::HashMap::new();
    let (body, notification, pages) = match command.node() {
        SHOW => {
            let (body, notification) = show(command.inputs())?;
            (body, notification, vec![])
        }
        "notify" | crate::host::TIMED_NOTICE => {
            let Some(Value::Text(text)) = command.inputs().get("message") else {
                return Err("missing notification".into());
            };
            (
                ChatBody::Assistant { text: plain(text) },
                (command.node() == "notify").then(|| text.clone()),
                vec![],
            )
        }
        super::mail_notice::NAME => {
            let (body, notification) =
                super::mail_notice::message(command.sequence(), command.inputs())?;
            (body, notification, vec![])
        }
        morning_digest::WIDGET => {
            let mut digest = morning_digest::DigestDay::decode(
                command.inputs().get("day").ok_or("missing morning day")?,
            )?;
            let filling = morning_digest::summary_of(command.inputs())?;
            if let Some(filling) = &filling {
                morning_digest::apply(&mut digest, filling)?;
            }
            let (day, day_groups) = day_entries(&digest)?;
            let effects = morning_digest::completed_rows(
                host,
                &command.invocation().run,
                &digest.scheduled_at,
            )
            .await?;
            let mut done = Vec::with_capacity(effects.len());
            for effect in effects {
                if effect.rule.id == crate::automation::AutomationCase::ID {
                    rule_items.push(i32::try_from(done.len())?);
                }
                done.push(DoneWithoutYou {
                    action: effect.action,
                    reason: effect.reason,
                    rule: effect.rule.label,
                });
            }
            // Reconcile before the store snapshots and moves published pending pages.
            let pages = super::bridge::update_existing(host).await?;
            let stored = host.compose.draft(&command.invocation().run)?;
            if let Some(stored) = &stored {
                for finding in &stored.draft.decisions {
                    if let Some(card) = &finding.card {
                        cards.insert(PageId(uuid::Uuid::parse_str(&finding.id)?), card.clone());
                    }
                }
            }
            let body = ChatBody::Morning {
                date: digest.date,
                time_zone: digest.time_zone,
                pages: pages.iter().map(|(_, page)| page.clone()).collect(),
                done,
                day,
                day_groups,
                summary: filling.map(|f| summary(f, host.todo.cap(), stored)),
            };
            host.compose.composing(&command.invocation().run, false);
            (body, Some("Утренняя сводка".into()), pages)
        }
        _ => return Ok(()),
    };
    host.chat.publish_linked(
        &key,
        host.clock.now_ms(),
        body,
        notification,
        (&pages, &rule_items),
        &cards,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use morning_digest::investigate::{Draft, Finding, Outcome, Rank, Stored};

    #[test]
    fn the_summary_carries_each_decisions_outcomes_as_entity_links() {
        let entity = "0b5281c2-b461-467f-9e0c-563cc4895fce";
        let finding = |id: &str, outcomes: Vec<Outcome>| Finding {
            id: id.into(),
            card: None,
            outcomes,
            waits_for: vec![],
            reason: String::new(),
        };
        let stored = Stored {
            draft: Draft {
                decisions: vec![
                    finding(
                        "page-offer",
                        vec![Outcome {
                            text: "Олег заведёт доступ к CRM".into(),
                            entity: entity.into(),
                        }],
                    ),
                    finding("page-quiet", vec![]),
                ],
                ..Default::default()
            },
            ranks: vec![Rank {
                id: "page-offer".into(),
                ready: true,
                moves: 1,
                since: None,
                repeats: 0,
            }],
            entity: "draft-entity".into(),
        };
        let summary = summary(Default::default(), 3, Some(stored));
        assert_eq!(summary.draft.as_deref(), Some("draft-entity"));
        // A decision that moves nothing has no link at all.
        assert_eq!(summary.moves.len(), 1);
        assert_eq!(summary.moves[0].decision, "page-offer");
        assert_eq!(
            summary.moves[0].outcomes,
            vec![vec![TextPart::Entity {
                id: ChatEntityId(Uuid::parse_str(entity).unwrap()),
                label: "Олег заведёт доступ к CRM".into(),
            }]]
        );
        let none = super::summary(Default::default(), 3, None);
        assert!(none.moves.is_empty() && none.draft.is_none());
    }
}
