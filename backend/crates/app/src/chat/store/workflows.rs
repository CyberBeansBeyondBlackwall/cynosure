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

pub(super) fn current_scenario_revision(
    db: &Connection,
    actor: &str,
    revision: i64,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM authored_activation a WHERE a.actor=?1 AND a.sequence=?2
           AND NOT EXISTS(SELECT 1 FROM authored_activation n
             WHERE n.actor=a.actor AND n.name=a.name AND n.sequence>a.sequence))",
        params![actor, revision],
        |r| r.get(0),
    )?)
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
        clock: &dyn cynosure_contract::clock::Clock,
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
            if let Some(turn) = &link.authoring {
                let edit = workflow_edit(db, turn.source)?;
                if edit.is_some_and(|revision| current.as_ref().map(|a| a.sequence) != Some(revision)) {
                    return Err(WorkflowError::Stale.into());
                }
            }
            let previous = current.as_ref().filter(|a| a.enabled).map(|a| &a.snapshot);
            let page = PageId(if self.1 {
                crate::demo_starters::stable_id("workflow-page", &next_position(db)?.to_string())
            } else {
                Uuid::new_v4()
            });
            let card = proposal_card(&snapshot, &checked, previous, trial, clock.offset_ms());
            let msg = self.insert(
                db,
                clock.now_ms(),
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
    pub(crate) fn workflow_edit_target(
        &self,
        actor: &str,
        message: MessageId,
    ) -> Result<Option<Option<WorkflowSnapshot>>> {
        let db = self.0.lock().expect("chat database lock");
        let Some(revision) = workflow_edit(&db, message)? else {
            return Ok(None);
        };
        if !current_scenario_revision(&db, actor, revision)? {
            return Ok(Some(None));
        }
        Ok(Some(Some(db.query_row(
            "SELECT name,commit_id,document FROM authored_activation WHERE sequence=?1",
            [revision],
            |r| snapshot(r, 0),
        )?)))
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

    #[cfg(unix)]
    pub(crate) fn latest_scenario_snapshot(
        &self,
        actor: &str,
        name: &str,
    ) -> Result<Option<WorkflowSnapshot>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(latest(&db, actor, name)?.map(|row| row.snapshot))
    }

    #[cfg(unix)]
    pub(crate) fn install_predefined_workflow(
        &self,
        actor: &str,
        at: i64,
        legacy: &WorkflowVersion,
        installed: &WorkflowSnapshot,
        trigger: &Trigger,
        retired: Option<(&str, Option<i64>)>,
    ) -> Result<()> {
        self.write(|db| {
            let current = latest(db, actor, &installed.version.name)?;
            match current {
                None => record(db, actor, at, installed, "enable", None, Some(trigger))?,
                Some(row) if row.snapshot.version == *legacy => {
                    // Existing activations retain their state and event readers. Existing runs
                    // keep their original pin, and new runs pin the checked Git version.
                    db.execute(
                        "UPDATE authored_activation SET commit_id=?1,document=?2
                         WHERE actor=?3 AND name=?4 AND commit_id=?5",
                        params![
                            installed.version.commit,
                            installed.document,
                            actor,
                            legacy.name,
                            legacy.commit
                        ],
                    )?;
                    if let Some((_, Some(last))) = retired {
                        db.execute(
                            "INSERT INTO authored_schedule_floor VALUES (?1,?2)",
                            params![row.sequence, last],
                        )?;
                    }
                }
                Some(_) => return Ok(()),
            }
            if let Some((event, _)) = retired {
                db.execute(
                    "INSERT OR IGNORE INTO scheduler_retired_event VALUES (?1)",
                    [event],
                )?;
                db.execute(
                    "INSERT OR IGNORE INTO authored_run_pin
                     SELECT c.run,?1,?2 FROM messages m
                     JOIN checkpoints c ON c.run='scheduler/triggers:' || m.sequence
                     WHERE m.plugin='scheduler' AND m.direction='inbound'
                       AND json_extract(m.payload,'$.kind')='event'
                       AND json_extract(m.payload,'$.event')=?3",
                    params![installed.version.name, installed.version.commit, event],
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
                          WHERE r.activation=a.sequence AND r.scheduled=1),
                         (SELECT through_ms FROM authored_schedule_floor WHERE activation=a.sequence),
                         a.at_ms)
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
    ) -> Result<Option<(WorkflowSnapshot, i64)>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT a.name,a.commit_id,a.document,r.through_ms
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
                |row| Ok((snapshot(row, 0)?, row.get(3)?)),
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

    pub(crate) fn workflow_schedule_time_zone(&self, run: &RunId) -> Result<Option<chrono_tz::Tz>> {
        let db = self.0.lock().expect("chat database lock");
        let zone: Option<String> = db
            .query_row(
                "SELECT json_extract(a.document,'$.trigger.time_zone')
             FROM authored_schedule_start s JOIN authored_activation a ON a.sequence=s.activation
             WHERE s.run=?1",
                [&run.0],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(zone.map(|zone| zone.parse()).transpose()?)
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

fn workflow_edit(db: &Connection, message: MessageId) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT activation FROM chat_workflow_edit WHERE message=?1",
            [message.0.to_string()],
            |r| r.get(0),
        )
        .optional()?)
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
    if let Some(Trigger::Once {
        at: scheduled,
        on_approval,
        ..
    }) = trigger
    {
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
            || (!on_approval && crate::scheduler::once_at_ms(scheduled)? < at)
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
    meeting_clock_offset: i64,
) -> DecisionCard {
    let title = checked.flow.title.as_deref();
    let question = title.map_or_else(
        || "Включить сценарий?".into(),
        |title| format!("Включить сценарий «{title}»?"),
    );
    let context = if let Trigger::Once { inputs, .. } = &checked.flow.trigger
        && let Some(cynosure_contract::types::Value::Text(title)) = inputs.get("title")
    {
        Some(format!("Встреча «{title}»"))
    } else {
        crate::mail_rule::Filter::from_flow(&checked.flow).map(|filter| filter.description())
    };
    let caption = context.or(trial);
    let prior = previous.and_then(|snapshot| serde_json::from_str::<Flow>(&snapshot.document).ok());
    let revision = format!("Версия {}", shown.version.commit);
    let comparison = previous.map_or_else(
        || "Первая включаемая версия".into(),
        |snapshot| format!("Предыдущая версия {}", snapshot.version.commit),
    );
    let diff = code_diff(previous.map_or("", |p| &p.document), &shown.document);
    DecisionCard {
        question: plain(question),
        extra: caption.map(plain),
        draft: Some(ChatDraft {
            caption: plain("Изменения кода"),
            text: format!("{revision}\n{comparison}\n\n{diff}"),
            scenario: Some(crate::authored_workflows::scenarios::graph(
                checked,
                prior.as_ref(),
                meeting_clock_offset,
            )),
        }),
        yes_label: "Включить показанную версию".into(),
        no_label: "Оставить сценарий без изменений".into(),
        yes_outcome: None,
        no_outcome: None,
        yes_not_done: None,
        no_not_done: None,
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

use crate::authored_workflows::scenarios::{ScenarioAction, ScenarioChange};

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
                    v.activation IS NOT NULL,a.action <> 'disable',
                    COALESCE(json_extract(a.document,'$.title'),
                             (SELECT json_extract(step.value,'$.title')
                              FROM json_each(a.document,'$.nodes') step
                              WHERE step.key=json_extract(a.document,'$.entry'))),
                    a.action,
                    LAG(a.action) OVER (PARTITION BY a.name ORDER BY a.sequence)
             FROM authored_activation a LEFT JOIN authored_activation_viewed v ON v.activation=a.sequence
             WHERE a.actor=?1 ORDER BY a.sequence",
        )?;
        Ok(query
            .query_map([actor], |r| {
                Ok(ScenarioChange {
                    name: r.get(0)?,
                    title: r.get(6)?,
                    revision: r.get::<_, i64>(1)?.to_string(),
                    at_ms: r.get::<_, i64>(2)?.to_string(),
                    latest: r.get(3)?,
                    viewed: r.get(4)?,
                    enabled: r.get(5)?,
                    action: match (
                        r.get::<_, String>(7)?.as_str(),
                        r.get::<_, Option<String>>(8)?.as_deref(),
                    ) {
                        ("disable", _) => ScenarioAction::Disabled,
                        (_, None) => ScenarioAction::Added,
                        (_, Some("disable")) => ScenarioAction::Enabled,
                        _ => ScenarioAction::Edited,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn scenario_runs(
        &self,
        actor: &str,
        name: &str,
    ) -> Result<Vec<crate::authored_workflows::scenarios::ScenarioRun>> {
        use crate::authored_workflows::scenarios::ScenarioRun;
        let db = self.0.lock().expect("chat database lock");
        let mut query = db.prepare(
            "SELECT p.run,p.commit_id,
                    coalesce(strftime('%Y-%m-%dT%H:%M:%fZ',s.through_ms/1000.0,'unixepoch'),
                             json_extract(m.payload,'$.value.data.scheduled_at.data')),
                    CASE
                      WHEN json_type(c.state,'$.phase.Completed') IS NOT NULL THEN 'completed'
                      WHEN json_extract(c.state,'$.phase')='Denied' THEN 'denied'
                      WHEN json_type(c.state,'$.phase.Failed') IS NOT NULL THEN 'failed'
                      ELSE 'active'
                    END
             FROM authored_run_pin p JOIN checkpoints c USING(run)
             LEFT JOIN authored_schedule_start s USING(run)
             LEFT JOIN messages m ON m.plugin='scheduler' AND m.direction='inbound'
                 AND p.run='scheduler/triggers:' || m.sequence
             WHERE p.name=?2 AND EXISTS (
                 SELECT 1 FROM authored_activation a WHERE a.actor=?1 AND a.name=p.name)
               AND (s.run IS NOT NULL OR m.sequence IS NOT NULL OR
                    NOT EXISTS (
                      SELECT 1 FROM json_each(c.state,'$.plan.flow.nodes') n
                      WHERE json_extract(n.value,'$.node.plugin')='scheduler'
                        AND json_extract(n.value,'$.node.name')='create'
                        AND json_extract(c.state,'$.plan.flow.trigger.kind')='manual'
                        AND NOT EXISTS (SELECT 1 FROM authored_activation active
                          WHERE active.actor=?1 AND active.name=p.name AND active.commit_id=p.commit_id)))
             ORDER BY 3 DESC,p.run DESC LIMIT 20",
        )?;
        Ok(query
            .query_map(params![actor, name], |r| {
                Ok(ScenarioRun {
                    id: r.get(0)?,
                    commit: r.get(1)?,
                    at: r.get(2)?,
                    status: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn scheduled_scenario_runs(
        &self,
        actor: &str,
        date: chrono::NaiveDate,
        zone: chrono_tz::Tz,
    ) -> Result<Vec<(String, crate::authored_workflows::scenarios::ScenarioRun)>> {
        let mut rows = vec![];
        for rule in self.workflow_rules(actor)? {
            for run in self.scenario_runs(actor, &rule.name)? {
                if run
                    .at
                    .as_ref()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at.with_timezone(&zone).date_naive() == date)
                {
                    rows.push((rule.name.clone(), run));
                }
            }
        }
        Ok(rows)
    }

    pub(crate) fn previous_scenario_occurrence(
        &self,
        name: &str,
        at: i64,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
        let db = self.0.lock().expect("chat database lock");
        let last: Option<i64> = db.query_row(
            "SELECT max(through_ms) FROM (
                SELECT s.through_ms FROM authored_schedule_start s JOIN authored_run_pin p USING(run)
                 JOIN checkpoints c USING(run) WHERE p.name=?1 AND s.scheduled=1 AND s.through_ms<?2
                UNION ALL
                SELECT floor.through_ms FROM authored_schedule_floor floor JOIN authored_activation a
                 ON a.sequence=floor.activation WHERE a.name=?1 AND floor.through_ms<?2
            )", params![name, at], |r| r.get(0))?;
        Ok(last.and_then(chrono::DateTime::from_timestamp_millis))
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
                &crate::DemoClock::Fixed(at - 2_000),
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
            chat.approved_once_snapshot(ACTOR, &run)?,
            Some((snapshot.clone(), at))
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
