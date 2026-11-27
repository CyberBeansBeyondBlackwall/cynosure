use std::fmt::Write;

use cynosure_contract::{
    channel::RunId,
    flow::{Node, Trigger},
};
use cynosure_flow_executor::checker::CheckedFlow;

use super::*;
use crate::authored_workflows::{
    WorkflowError, WorkflowRule, WorkflowRuleUpdate, WorkflowSnapshot, WorkflowVersion,
};

pub(crate) fn event_reader(activation: i64) -> String {
    format!("authored/event/{activation}")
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
        reply_to: Option<ChatLink>,
    ) -> Result<ChatLink> {
        self.write(|db| {
            if let Some(link) = reply_to
                && lookup(db, link)?.is_none()
            {
                return Err(WorkflowError::Stale.into());
            }
            let current = latest(db, actor, &snapshot.version.name)?;
            let previous = current.as_ref().filter(|a| a.enabled).map(|a| &a.snapshot);
            let page = PageId(Uuid::new_v4());
            let card = proposal_card(&snapshot, &checked, previous, trial);
            let msg = insert(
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
            Ok(ChatLink {
                message: msg.id,
                page: Some(page),
            })
        })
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
                    record(db, actor, at, &shown, "enable", Some(&key), Some(&checked.flow.trigger))?;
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
            let mut history = tx.prepare("SELECT commit_id FROM authored_activation WHERE actor=?1 AND name=?2 AND action='enable' GROUP BY commit_id ORDER BY MAX(sequence) DESC")?;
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
        let (name, revision, restore) = match update {
            WorkflowRuleUpdate::Disable { name, revision } => (name, revision, None),
            WorkflowRuleUpdate::Restore {
                name,
                revision,
                commit,
            } => (name, revision, Some(commit)),
        };
        self.write(|db| {
            let current = latest(db, actor, &name)?.ok_or(WorkflowError::Stale)?;
            if current.sequence.to_string() != revision {
                return Err(WorkflowError::Stale.into());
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
    let from = previous.map_or("нет включённой версии", |p| {
        &p.version.commit
    });
    let trigger = match &checked.flow.trigger {
        Trigger::Manual => "Ручной запуск".into(),
        Trigger::PluginEvent { plugin, event } => format!("Событие {plugin}.{event}"),
        Trigger::Schedule { expression, .. } => format!("Расписание {expression}"),
    };
    let mut overview = format!(
        "{trigger} · начальный шаг «{}». Версия: {}. Сравнение: {from}.\n",
        checked.flow.entry, shown.version.commit
    );
    for (id, node) in &checked.flow.nodes {
        let action = match node {
            Node::Think { .. } => "запрос к модели".into(),
            Node::SlotRead { .. } => "чтение данных".into(),
            Node::SlotWrite { .. } => "запись данных".into(),
            Node::Branch | Node::TagBranch { .. } => "выбор следующего шага".into(),
            Node::WaitForEvent { event, .. } => format!("ожидание события {event}"),
            Node::Timer { delay } => format!("таймер ({} {:?})", delay.amount, delay.unit),
            Node::Plugin { node, .. } => format!("действие {} / {}", node.plugin, node.name),
        };
        let _ = writeln!(overview, "{id}: {action}");
    }
    for edge in checked.flow.control_edges.values() {
        let _ = writeln!(overview, "{} → {} ({:?})", edge.from, edge.to, edge.route);
    }
    if let Some(summary) = trial {
        let _ = writeln!(overview, "Пробный прогон этой версии: {summary}");
    }
    DecisionCard {
        question: plain(format!("Включить поток «{}»?", shown.version.name)),
        extra: Some(plain(overview)),
        draft: Some(ChatDraft {
            caption: plain("Изменения кода"),
            text: code_diff(previous.map_or("", |p| &p.document), &shown.document),
        }),
        yes_label: "Включить показанную версию".into(),
        no_label: "Оставить правило без изменений".into(),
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
