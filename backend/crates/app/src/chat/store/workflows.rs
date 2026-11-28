use cynosure_contract::{
    channel::RunId,
    flow::{Flow, Trigger},
};
use cynosure_flow_executor::checker::CheckedFlow;

use super::*;
use crate::authored_workflows::{
    WorkflowError, WorkflowRule, WorkflowRuleUpdate, WorkflowSnapshot, WorkflowVersion,
};

pub(crate) fn event_reader(activation: i64) -> String {
    format!("authored/event/{activation}")
}

#[cfg(unix)]
pub(crate) struct AuthoredTurn {
    pub source: MessageId,
    pub snapshot: WorkflowSnapshot,
}

pub(crate) struct ProposalLink {
    pub reply_to: Option<ChatLink>,
    pub authoring: Option<AuthoringLink>,
}

pub(crate) struct AuthoringLink {
    pub source: MessageId,
    pub previous: Option<MessageId>,
}

struct Activation {
    sequence: i64,
    enabled: bool,
    snapshot: WorkflowSnapshot,
}

impl ChatStore {
    pub(crate) fn publish_workflow(
        &self,
        actor: &str,
        at: i64,
        snapshot: WorkflowSnapshot,
        checked: CheckedFlow,
        trial: Option<String>,
        link: ProposalLink,
    ) -> Result<ChatLink> {
        self.write(|db| {
            let reply_to = link.reply_to;
            if let Some(turn) = &link.authoring {
                if let Some(existing) = authored_turn_link(db, turn.source)? {
                    return Ok(existing);
                }
                if super::next_reply(db)?.is_none_or(|m| m.id != turn.source) {
                    return Err(WorkflowError::Stale.into());
                }
                if let Some(previous) = turn.previous {
                    let old = authored_turn_link(db, previous)?.ok_or(WorkflowError::Stale)?;
                    let same_rule: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM authored_proposal WHERE page=?1 AND actor=?2 AND name=?3)",
                        params![old.page.ok_or(WorkflowError::Stale)?.0.to_string(), actor, snapshot.version.name],
                        |r| r.get(0),
                    )?;
                    if !same_rule || turn_replaced(db, previous)? {
                        return Err(WorkflowError::Stale.into());
                    }
                    // A replaced pending proposal should not keep showing as actionable.
                    let mut previous_message = lookup(db, old)?.ok_or(WorkflowError::Stale)?;
                    let previous_page = previous_message.body.page_mut(old.page.ok_or(WorkflowError::Stale)?).ok_or(WorkflowError::Stale)?;
                    if previous_page.state == DecisionState::Pending {
                        previous_page.state = DecisionState::Closed;
                        append(db, &previous_message, None)?;
                    }
                }
            }
            if let Some(link) = reply_to
                && lookup(db, link)?.is_none()
            {
                return Err(WorkflowError::Stale.into());
            }
            let current = latest(db, actor, &snapshot.version.name)?;
            let previous = current.as_ref().filter(|a| a.enabled).map(|a| &a.snapshot);
            let page = PageId(if self.1 {
                crate::demo_starters::stable_id("workflow-page", &next_position(db)?.to_string())
            } else {
                Uuid::new_v4()
            });
            let card = proposal_card(&snapshot, &checked, previous, trial);
            let msg = self.insert(
                db,
                at,
                ChatBody::Decisions {
                    pages: vec![DecisionPage {
                        id: page,
                        revision: 1,
                        kind: DecisionKind::ExactApproval,
                        card,
                        previous_drafts: vec![],
                        state: DecisionState::Pending,
                        undoable: false,
        change_until: None,
        respond_by: None,
            receipt: None,
        editable: None,
            repeats: None,
        requester_plural: None,
                    }],
                },
                reply_to,
                None,
            )?;
            db.execute(
                "INSERT INTO authored_proposal VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    page.0.to_string(),
                    msg.id.0.to_string(),
                    actor,
                    snapshot.version.name,
                    snapshot.version.commit,
                    snapshot.document,
                    current.map(|a| a.sequence),
                ],
            )?;
            if let Some(turn) = link.authoring {
                db.execute(
                    "INSERT INTO chat_authored_turn VALUES (?1,?2,?3)",
                    params![
                        turn.source.0.to_string(),
                        page.0.to_string(),
                        turn.previous.map(|id| id.0.to_string())
                    ],
                )?;
            }
            Ok(ChatLink {
                message: msg.id,
                page: Some(page),
            })
        })
    }

    #[cfg(unix)]
    pub(crate) fn authored_turn_published(&self, source: MessageId) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(authored_turn_link(&db, source)?.is_some())
    }

    #[cfg(unix)]
    pub(crate) fn authored_turn_target(
        &self,
        actor: &str,
        link: ChatLink,
        before: i64,
    ) -> Result<Option<AuthoredTurn>> {
        let db = self.0.lock().expect("chat database lock");
        let row = if let Some(page) = link.page {
            if super::snapshot_at(&db, link, before)?.is_none() {
                return Ok(None);
            }
            db.query_row(
                "SELECT t.source,p.name,p.commit_id,p.document FROM chat_authored_turn t
                 JOIN authored_proposal p ON p.page=t.page WHERE p.actor=?1 AND p.page=?2",
                params![actor, page.0.to_string()],
                |r| Ok((r.get::<_, String>(0)?, snapshot(r, 1)?)),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT t.source,p.name,p.commit_id,p.document FROM chat_authored_turn t
                 JOIN authored_proposal p ON p.page=t.page JOIN chat_event e ON (e.id=t.source OR e.id=?2)
                 WHERE p.actor=?1 AND e.seq<?3 AND e.seq=e.position AND ((t.source=?2 AND e.id=t.source) OR
                   (e.id=?2 AND json_extract(e.message,'$.body.kind')='decisions' AND
                    json_extract(e.message,'$.body.pages[0].id')=p.page))",
                params![actor, link.message.0.to_string(), before],
                |r| Ok((r.get::<_, String>(0)?, snapshot(r, 1)?)),
            ).optional()?
        };
        row.map(|(source, snapshot)| {
            Ok(AuthoredTurn {
                source: MessageId(Uuid::parse_str(&source)?),
                snapshot,
            })
        })
        .transpose()
    }

    #[cfg(unix)]
    pub(crate) fn authored_turn_replaced(&self, source: MessageId) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        turn_replaced(&db, source)
    }

    #[cfg(unix)]
    pub(crate) fn authored_turn_predecessor(
        &self,
        actor: &str,
        source: MessageId,
    ) -> Result<Option<WorkflowSnapshot>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT p.name,p.commit_id,p.document FROM chat_authored_turn current
            JOIN chat_authored_turn prev ON prev.source=current.previous
            JOIN authored_proposal p ON p.page=prev.page WHERE current.source=?1 AND p.actor=?2",
                params![source.0.to_string(), actor],
                |r| snapshot(r, 0),
            )
            .optional()?)
    }

    pub(crate) fn is_workflow_page(&self, page: PageId) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM authored_proposal WHERE page=?1)",
            [page.0.to_string()],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn decide_workflow(
        &self,
        actor: &str,
        at: i64,
        request: ChatDecision,
        check: impl FnOnce(&WorkflowSnapshot) -> Result<CheckedFlow>,
    ) -> Result<()> {
        self.write(|db| {
            let target = request.target;
            let key = target.page.0.to_string();
            let (shown, baseline): (_, Option<i64>) = db.query_row(
                "SELECT name,commit_id,document,baseline FROM authored_proposal WHERE page=?1 AND message=?2 AND actor=?3",
                params![key,target.message.0.to_string(),actor],
                |r| Ok((snapshot(r,0)?, r.get(3)?)),
            ).optional()?.ok_or(WorkflowError::Stale)?;
            let mut message = lookup(db, ChatLink { message: target.message, page: Some(target.page) })?
                .ok_or(WorkflowError::Stale)?;
            let page = message.body.page_mut(target.page).ok_or(WorkflowError::Stale)?;
            if page.revision != target.revision || page.state != DecisionState::Pending {
                return Err(WorkflowError::Stale.into());
            }
            page.state = match request.answer {
                ChatAnswer::Yes => {
                    if latest(db,actor,&shown.version.name)?.map(|a| a.sequence) != baseline {
                        return Err(WorkflowError::Stale.into());
                    }
                    let checked = check(&shown)?;
                    if !latest(db, actor, &shown.version.name)?.is_some_and(|a| a.enabled && a.snapshot == shown) {
                        record(db, actor, at, &shown, "enable", Some(&key), Some(&checked.flow.trigger))?;
                    }
                    DecisionState::Approved
                }
                ChatAnswer::No => DecisionState::Rejected,
            };
            append(db, &message, None)
        })
    }

    pub(crate) fn workflow_rules(&self, actor: &str) -> Result<Vec<WorkflowRule>> {
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction()?;
        let mut names = tx.prepare(
            "SELECT DISTINCT name FROM authored_activation WHERE actor=?1 ORDER BY name",
        )?;
        names.query_map([actor], |r| r.get::<_,String>(0))?.map(|name| {
            let name = name?;
            let current = latest(&tx,actor,&name)?.ok_or("missing activation")?;
            let mut history = tx.prepare("SELECT commit_id FROM authored_activation WHERE actor=?1 AND name=?2 AND action='enable'
                AND json_extract(document,'$.trigger.kind')<>'once'
                GROUP BY commit_id ORDER BY MAX(sequence) DESC")?;
            let restore = history.query_map(params![actor,name], |r| r.get::<_,String>(0))?
                .filter_map(|row| match row {
                    Ok(commit) if current.enabled && commit == current.snapshot.version.commit => None,
                    Ok(commit) => Some(Ok(WorkflowVersion { name: name.clone(), commit })),
                    Err(e) => Some(Err(e)),
                }).collect::<rusqlite::Result<_>>()?;
            Ok(WorkflowRule { name, revision: current.sequence.to_string(), enabled: current.enabled, version: current.snapshot.version, restore })
        }).collect()
    }

    pub(crate) fn update_workflow_rule(
        &self,
        actor: &str,
        at: i64,
        update: WorkflowRuleUpdate,
        check: impl FnOnce(&WorkflowSnapshot) -> Result<CheckedFlow>,
    ) -> Result<()> {
        let (name, revision, restore, revert) = match update {
            WorkflowRuleUpdate::Disable { name, revision } => (name, revision, None, false),
            WorkflowRuleUpdate::Revert { name, revision } => (name, revision, None, true),
            WorkflowRuleUpdate::Restore {
                name,
                revision,
                commit,
            } => (name, revision, Some(commit), false),
        };
        self.write(|db| {
            let current = latest(db, actor, &name)?.ok_or(WorkflowError::Stale)?;
            if current.sequence.to_string() != revision {
                return Err(WorkflowError::Stale.into());
            }
            if revert {
                let prior = predecessor(db, actor, &name, current.sequence)?;
                if let Some(prior) = prior.filter(|p| p.enabled) {
                    if current.enabled && current.snapshot == prior.snapshot { return Err(WorkflowError::Stale.into()); }
                    let checked = check(&prior.snapshot)?;
                    return record(db, actor, at, &prior.snapshot, "restore", None, Some(&checked.flow.trigger));
                }
                if !current.enabled { return Err(WorkflowError::Stale.into()); }
                check(&current.snapshot)?;
                return record(db, actor, at, &current.snapshot, "disable", None, None);
            }
            match restore {
                None if current.enabled => record(db, actor, at, &current.snapshot, "disable", None, None),
                Some(commit) if !current.enabled || current.snapshot.version.commit != commit => {
                    let shown = db.query_row(
                        "SELECT name,commit_id,document FROM authored_activation WHERE actor=?1 AND name=?2 AND commit_id=?3 AND action='enable' ORDER BY sequence DESC LIMIT 1",
                        params![actor,name,commit], |r| snapshot(r,0),
                    ).optional()?.ok_or(WorkflowError::Stale)?;
                    let checked = check(&shown)?;
                    record(db, actor, at, &shown, "restore", None, Some(&checked.flow.trigger))
                }
                _ => Err(WorkflowError::Stale.into()),
            }
        })
    }

    pub(crate) fn accept_onboarding_workflow(
        &self,
        actor: &str,
        at: i64,
        shown: &WorkflowSnapshot,
        checked: &CheckedFlow,
    ) -> Result<()> {
        self.write(|db| {
            if latest(db, actor, &shown.version.name)?.is_none() {
                record(
                    db,
                    actor,
                    at,
                    shown,
                    "enable",
                    None,
                    Some(&checked.flow.trigger),
                )?;
            }
            Ok(())
        })
    }

    pub(crate) fn enabled_workflow(
        &self,
        actor: &str,
        name: &str,
    ) -> Result<Option<(i64, WorkflowSnapshot)>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(latest(&db, actor, name)?
            .filter(|a| a.enabled)
            .map(|a| (a.sequence, a.snapshot)))
    }

    pub(crate) fn enabled_event_workflows(
        &self,
        actor: &str,
    ) -> Result<Vec<(i64, WorkflowSnapshot, String, String)>> {
        let db = self.0.lock().expect("chat database lock");
        let mut rows = db.prepare(
            "SELECT a.sequence,a.name,a.commit_id,a.document,r.plugin,r.event
             FROM authored_event_route r JOIN authored_activation a ON r.activation=a.sequence
             WHERE a.actor=?1 AND NOT EXISTS (
               SELECT 1 FROM authored_activation newer WHERE newer.actor=a.actor AND newer.name=a.name AND newer.sequence>a.sequence
             ) ORDER BY a.sequence"
        )?;
        let result = rows
            .query_map([actor], |r| {
                Ok((r.get(0)?, snapshot(r, 1)?, r.get(4)?, r.get(5)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(result)
    }

    pub(crate) fn enabled_schedules(
        &self,
        actor: &str,
    ) -> Result<Vec<(i64, WorkflowSnapshot, i64)>> {
        let db = self.0.lock().expect("chat database lock");
        let mut rows = db.prepare(
            "SELECT a.sequence,a.name,a.commit_id,a.document,
                coalesce((SELECT max(r.through_ms) FROM authored_schedule_start r
                          JOIN checkpoints c ON c.run=r.run
                          WHERE r.activation=a.sequence AND r.scheduled=1), a.at_ms)
             FROM authored_activation a
             WHERE a.actor=?1 AND a.action<>'disable'
               AND json_extract(a.document,'$.trigger.kind') IN ('schedule','once')
               AND NOT EXISTS (SELECT 1 FROM authored_activation newer
                   WHERE newer.actor=a.actor AND newer.name=a.name AND newer.sequence>a.sequence)
             ORDER BY a.sequence",
        )?;
        Ok(rows
            .query_map([actor], |r| Ok((r.get(0)?, snapshot(r, 1)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    #[cfg(unix)]
    pub(crate) fn latest_authored_proposal(
        &self,
        actor: &str,
        before: i64,
    ) -> Result<Option<WorkflowSnapshot>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT p.name,p.commit_id,p.document FROM authored_proposal p
             JOIN chat_authored_turn t ON t.page=p.page
             JOIN chat_event e ON e.id=p.message AND e.seq=e.position
             WHERE p.actor=?1 AND e.position<?2
             ORDER BY e.position DESC LIMIT 1",
                params![actor, before],
                |r| snapshot(r, 0),
            )
            .optional()?)
    }

    pub(crate) fn reserve_schedule_start(
        &self,
        actor: &str,
        activation: i64,
        run: &RunId,
        version: &WorkflowVersion,
        through_ms: i64,
        start: crate::scheduler::AuthoredStart,
    ) -> Result<()> {
        use crate::scheduler::AuthoredStart;
        let scheduled = !matches!(start, AuthoredStart::Manual);
        self.write(|db| {
            if !latest(db, actor, &version.name)?
                .is_some_and(|a| a.enabled && a.sequence == activation)
            {
                return Err(WorkflowError::Stale.into());
            }
            db.execute(
                "INSERT INTO authored_run_pin VALUES (?1,?2,?3) ON CONFLICT(run) DO NOTHING",
                params![run.0, version.name, version.commit],
            )?;
            db.execute(
                "INSERT INTO authored_schedule_start VALUES (?1,?2,?3,?4) ON CONFLICT(run) DO NOTHING",
                params![run.0, activation, through_ms, scheduled],
            )?;
            let exact: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM authored_schedule_start r
                   JOIN authored_run_pin p ON p.run=r.run
                   WHERE r.run=?1 AND r.activation=?2 AND r.through_ms=?3 AND r.scheduled=?4
                   AND p.name=?5 AND p.commit_id=?6)",
                params![run.0, activation, through_ms, scheduled, version.name, version.commit],
                |r| r.get(0),
            )?;
            if !exact {
                return Err(WorkflowError::Stale.into());
            }
            if let AuthoredStart::Once { fired_at_ms } = start {
                db.execute(
                    "INSERT INTO authored_once_start VALUES (?1,?2)
                     ON CONFLICT(run) DO UPDATE SET fired_at_ms=excluded.fired_at_ms",
                    params![run.0, fired_at_ms],
                )?;
            }
            Ok(())
        })
    }

    pub(crate) fn approved_once_snapshot(
        &self,
        actor: &str,
        run: &RunId,
    ) -> Result<Option<WorkflowSnapshot>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT a.name,a.commit_id,a.document
                 FROM authored_once_start o JOIN authored_schedule_start r USING(run)
                 JOIN authored_run_pin pin USING(run)
                 JOIN checkpoints c USING(run)
                 JOIN authored_activation a ON a.sequence=r.activation
                 JOIN authored_proposal p ON p.page=a.page AND p.actor=a.actor
                     AND p.name=a.name AND p.commit_id=a.commit_id AND p.document=a.document
                 WHERE o.run=?1 AND a.actor=?2 AND a.action='enable' AND r.scheduled=1
                   AND pin.name=a.name AND pin.commit_id=a.commit_id
                   AND json_extract(a.document,'$.trigger.kind')='once'",
                params![run.0, actor],
                |row| snapshot(row, 0),
            )
            .optional()?)
    }

    pub(crate) fn schedule_window_end(&self, run: &RunId) -> Result<Option<i64>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT through_ms FROM authored_schedule_start WHERE run=?1",
                [&run.0],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn reserve_workflow_event(
        &self,
        actor: &str,
        activation: i64,
        run: &RunId,
        version: &WorkflowVersion,
    ) -> Result<()> {
        self.write(|db| {
            if !latest(db, actor, &version.name)?
                .is_some_and(|a| a.enabled && a.sequence == activation)
            {
                return Err(WorkflowError::Stale.into());
            }
            db.execute(
                "INSERT INTO authored_run_pin VALUES (?1,?2,?3) ON CONFLICT(run) DO NOTHING",
                params![run.0, version.name, version.commit],
            )?;
            db.execute(
                "INSERT INTO authored_event_reservation VALUES (?1,?2) ON CONFLICT(run) DO NOTHING",
                params![run.0, activation],
            )?;
            Ok(())
        })
    }

    pub(crate) fn pin_workflow_run(
        &self,
        actor: &str,
        sequence: i64,
        run: &RunId,
        version: &WorkflowVersion,
    ) -> Result<()> {
        self.write(|db| {
            if !latest(db, actor, &version.name)?
                .is_some_and(|a| a.enabled && a.sequence == sequence)
            {
                return Err(WorkflowError::Stale.into());
            }
            db.execute(
                "INSERT INTO authored_run_pin VALUES (?1,?2,?3)",
                params![run.0, version.name, version.commit],
            )?;
            Ok(())
        })
    }

    pub(crate) fn workflow_run_version(&self, run: &RunId) -> Result<Option<WorkflowVersion>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT name,commit_id FROM authored_run_pin WHERE run=?1",
                [&run.0],
                |r| {
                    Ok(WorkflowVersion {
                        name: r.get(0)?,
                        commit: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }
}

fn turn_replaced(db: &Connection, source: MessageId) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_authored_turn WHERE previous=?1)",
        [source.0.to_string()],
        |r| r.get(0),
    )?)
}

fn authored_turn_link(db: &Connection, source: MessageId) -> Result<Option<ChatLink>> {
    let row = db.query_row(
        "SELECT p.message,p.page FROM chat_authored_turn t JOIN authored_proposal p ON p.page=t.page WHERE t.source=?1",
        [source.0.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).optional()?;
    row.map(|(message, page)| {
        Ok(ChatLink {
            message: MessageId(Uuid::parse_str(&message)?),
            page: Some(PageId(Uuid::parse_str(&page)?)),
        })
    })
    .transpose()
}

fn snapshot(row: &rusqlite::Row<'_>, start: usize) -> rusqlite::Result<WorkflowSnapshot> {
    Ok(WorkflowSnapshot {
        version: WorkflowVersion {
            name: row.get(start)?,
            commit: row.get(start + 1)?,
        },
        document: row.get(start + 2)?,
    })
}

fn latest(db: &Connection, actor: &str, name: &str) -> Result<Option<Activation>> {
    Ok(db.query_row(
        "SELECT sequence,action <> 'disable',name,commit_id,document FROM authored_activation WHERE actor=?1 AND name=?2 ORDER BY sequence DESC LIMIT 1",
        params![actor,name], |r| Ok(Activation { sequence: r.get(0)?, enabled: r.get(1)?, snapshot: snapshot(r,2)? }),
    ).optional()?)
}

fn record(
    db: &rusqlite::Transaction<'_>,
    actor: &str,
    at: i64,
    snapshot: &WorkflowSnapshot,
    action: &str,
    page: Option<&str>,
    trigger: Option<&Trigger>,
) -> Result<()> {
    if let Some(Trigger::Once { at: scheduled, .. }) = trigger {
        let fired: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM authored_once_start o
             JOIN authored_schedule_start r USING(run)
             JOIN authored_activation a ON a.sequence=r.activation
             JOIN checkpoints c USING(run)
             WHERE a.actor=?1 AND a.name=?2 AND a.commit_id=?3)",
            params![actor, snapshot.version.name, snapshot.version.commit],
            |row| row.get(0),
        )?;
        if action != "enable"
            || page.is_none()
            || crate::scheduler::once_at_ms(scheduled)? < at
            || fired
        {
            return Err(WorkflowError::Stale.into());
        }
    }
    db.execute("INSERT INTO authored_activation(actor,at_ms,name,commit_id,document,action,page) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![actor,at,snapshot.version.name,snapshot.version.commit,snapshot.document,action,page])?;
    if let Some(Trigger::PluginEvent { plugin, event }) = trigger {
        let activation = db.last_insert_rowid();
        db.execute(
            "INSERT INTO authored_event_route VALUES (?1,?2,?3)",
            params![activation, plugin, event],
        )?;
        cynosure_plugin_channels::SqliteJournal::seed_inbound_reader(
            db,
            &event_reader(activation),
            plugin,
        )?;
    }
    Ok(())
}

fn proposal_card(
    shown: &WorkflowSnapshot,
    checked: &CheckedFlow,
    previous: Option<&WorkflowSnapshot>,
    trial: Option<String>,
) -> DecisionCard {
    let mut overview = vec![];
    if shown
        .version
        .name
        .starts_with(crate::authored_workflows::mail_report::NAME_PREFIX)
    {
        overview.push("Статистика по почте".into());
    } else if let Trigger::Once { inputs, .. } = &checked.flow.trigger
        && let Some(cynosure_contract::types::Value::Text(title)) = inputs.get("title")
    {
        overview.push(format!("Встреча «{title}»"));
    } else if let Some(filter) = crate::mail_rule::Filter::from_flow(&checked.flow) {
        overview.push(filter.description());
    } else {
        overview.push(shown.version.name.clone());
    }
    if let Some(summary) = trial {
        overview.push(format!("Пробный прогон: {summary}"));
    }
    let prior = previous.and_then(|snapshot| serde_json::from_str::<Flow>(&snapshot.document).ok());
    let revision = format!("Версия {}", shown.version.commit);
    let comparison = previous.map_or_else(
        || "Первая включаемая версия".into(),
        |snapshot| format!("Предыдущая версия {}", snapshot.version.commit),
    );
    let diff = code_diff(previous.map_or("", |p| &p.document), &shown.document);
    DecisionCard {
        question: plain("Включить сценарий?"),
        extra: Some(plain(overview.join("\n"))),
        draft: Some(ChatDraft {
            caption: plain("Изменения кода"),
            text: format!("{revision}\n{comparison}\n\n{diff}"),
            scenario: Some(crate::authored_workflows::scenarios::graph(
                checked,
                prior.as_ref(),
            )),
        }),
        yes_label: "Включить показанную версию".into(),
        no_label: "Оставить сценарий без изменений".into(),
        yes_outcome: None,
        no_outcome: None,
    }
}

// A single replacement hunk: preserve unchanged prefix/suffix and show all
// replaced lines. This needs no Git process or mutable working tree.
fn code_diff(old: &str, new: &str) -> String {
    if old == new {
        return "Нет изменений кода.".into();
    }
    let old: Vec<_> = old.split_inclusive('\n').collect();
    let new: Vec<_> = new.split_inclusive('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[prefix..old.len() - suffix];
    let new = &new[prefix..new.len() - suffix];
    let mut diff = format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + usize::from(!old.is_empty()),
        old.len(),
        prefix + usize::from(!new.is_empty()),
        new.len()
    );
    for (mark, lines) in [('-', old), ('+', new)] {
        for line in lines {
            diff.push(mark);
            diff.push_str(line);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    diff
}

use crate::authored_workflows::scenarios::ScenarioChange;

type ScenarioSnapshot = (bool, WorkflowSnapshot);

fn predecessor(
    db: &Connection,
    actor: &str,
    name: &str,
    sequence: i64,
) -> Result<Option<Activation>> {
    Ok(db
        .query_row(
            "SELECT sequence,action <> 'disable',name,commit_id,document FROM authored_activation
         WHERE actor=?1 AND name=?2 AND sequence<?3 ORDER BY sequence DESC LIMIT 1",
            params![actor, name, sequence],
            |r| {
                Ok(Activation {
                    sequence: r.get(0)?,
                    enabled: r.get(1)?,
                    snapshot: snapshot(r, 2)?,
                })
            },
        )
        .optional()?)
}

impl ChatStore {
    pub(crate) fn scenario_changes(&self, actor: &str) -> Result<Vec<ScenarioChange>> {
        let db = self.0.lock().expect("chat database lock");
        let mut query = db.prepare(
            "SELECT a.name,a.sequence,a.at_ms,
                    NOT EXISTS(SELECT 1 FROM authored_activation n WHERE n.actor=a.actor AND n.name=a.name AND n.sequence>a.sequence),
                    v.activation IS NOT NULL,a.action <> 'disable'
             FROM authored_activation a LEFT JOIN authored_activation_viewed v ON v.activation=a.sequence
             WHERE a.actor=?1 ORDER BY a.sequence",
        )?;
        Ok(query
            .query_map([actor], |r| {
                Ok(ScenarioChange {
                    name: r.get(0)?,
                    revision: r.get::<_, i64>(1)?.to_string(),
                    at_ms: r.get::<_, i64>(2)?.to_string(),
                    latest: r.get(3)?,
                    viewed: r.get(4)?,
                    enabled: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn scenario_viewed(&self, actor: &str, sequence: i64) -> Result<()> {
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO authored_activation_viewed
                        SELECT sequence FROM authored_activation WHERE actor=?1 AND sequence=?2",
                params![actor, sequence],
            )?;
            Ok(())
        })
    }

    pub(crate) fn scenario_snapshots(
        &self,
        actor: &str,
        sequence: i64,
    ) -> Result<(ScenarioSnapshot, Option<ScenarioSnapshot>)> {
        let db = self.0.lock().expect("chat database lock");
        let name: String = db
            .query_row(
                "SELECT name FROM authored_activation WHERE actor=?1 AND sequence=?2",
                params![actor, sequence],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(WorkflowError::Stale)?;
        let current = latest(&db, actor, &name)?
            .filter(|a| a.sequence == sequence)
            .ok_or(WorkflowError::Stale)?;
        let prior = predecessor(&db, actor, &name, sequence)?;
        Ok((
            (current.enabled, current.snapshot),
            prior.map(|p| (p.enabled, p.snapshot)),
        ))
    }
}

#[cfg(test)]
mod once_tests {
    use cynosure_contract::journal::{CommitOutcome, Journal, Transition};
    use cynosure_flow_executor::checker::{Registry, check_json};
    use cynosure_plugin_channels::SqliteJournal;

    use super::*;
    use crate::scheduler::{AuthoredStart, once_at_ms};

    #[tokio::test]
    async fn one_shot_checkpoint_consumes_approval_across_restarts() -> Result<()> {
        const ACTOR: &str = "fixture-owner";
        const AT: &str = "2026-12-10T10:00:00+03:00";
        let at = once_at_ms(AT)?;
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
        std::fs::create_dir_all(&scratch)?;
        let dir = tempfile::tempdir_in(scratch)?;
        let path = dir.path().join("user.sqlite");
        let journal = SqliteJournal::open(&path)?;
        let chat = ChatStore::open(&path)?;
        chat.install_authored_event_guard()?;
        let document = serde_json::json!({
            "trigger": {"kind":"once","at":AT,"inputs":{}},
            "entry":"pause",
            "nodes":{"pause":{"kind":"timer","delay":{"amount":1,"unit":"seconds"}}},
            "control_edges":{},
            "data_edges":[]
        })
        .to_string();
        let snapshot = WorkflowSnapshot {
            version: WorkflowVersion {
                name: "fixture".into(),
                commit: "a".repeat(40),
            },
            document,
        };
        let checked = || -> Result<CheckedFlow> {
            Ok(check_json(&snapshot.document, &Registry::default()).unwrap())
        };
        let propose = |chat: &ChatStore| {
            chat.publish_workflow(
                ACTOR,
                at - 2_000,
                snapshot.clone(),
                checked()?,
                None,
                ProposalLink {
                    reply_to: None,
                    authoring: None,
                },
            )
        };
        let yes = |chat: &ChatStore, link: ChatLink, when| {
            chat.decide_workflow(
                ACTOR,
                when,
                ChatDecision {
                    target: ChatPageRevision {
                        message: link.message,
                        page: link.page.unwrap(),
                        revision: 1,
                    },
                    answer: ChatAnswer::Yes,
                },
                |_| checked(),
            )
        };
        assert!(yes(&chat, propose(&chat)?, at + 1).is_err());
        yes(&chat, propose(&chat)?, at - 1_000)?;
        let (activation, _, _) = chat.enabled_schedules(ACTOR)?.pop().unwrap();
        let run = RunId(format!("authored/schedule/{activation}/{at}"));
        let reserve = |chat: &ChatStore, fired_at_ms| {
            chat.reserve_schedule_start(
                ACTOR,
                activation,
                &run,
                &snapshot.version,
                at,
                AuthoredStart::Once { fired_at_ms },
            )
        };
        reserve(&chat, at)?;
        assert_eq!(chat.enabled_schedules(ACTOR)?.len(), 1);
        assert!(chat.approved_once_snapshot(ACTOR, &run)?.is_none());
        drop(chat);

        let chat = ChatStore::open(&path)?;
        reserve(&chat, at + 1)?;
        let start = Transition {
            run: run.clone(),
            expected_revision: None,
            state: serde_json::Value::Null,
            outbox: vec![],
            cursors: vec![],
        };
        assert_eq!(
            journal.commit(start.clone()).await?,
            CommitOutcome::Committed { revision: 1 }
        );
        assert!(chat.enabled_schedules(ACTOR)?.is_empty());
        assert_eq!(
            chat.approved_once_snapshot(ACTOR, &run)?.as_ref(),
            Some(&snapshot)
        );
        assert!(
            chat.approved_once_snapshot("fixture-other", &run)?
                .is_none()
        );
        assert_eq!(journal.commit(start).await?, CommitOutcome::Conflict);
        let changes = chat.scenario_changes(ACTOR)?;
        assert_eq!(changes.len(), 2);
        assert!(!changes[1].enabled);
        assert_eq!(changes[1].at_ms, (at + 1).to_string());
        assert!(yes(&chat, propose(&chat)?, at - 1).is_err());
        assert!(chat.workflow_rules(ACTOR)?[0].restore.is_empty());
        Ok(())
    }
}
