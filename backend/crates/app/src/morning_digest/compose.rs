//! The agent step of the morning: candidates in, the summary's selection out.
//!
//! The step is an ordinary `think` node of the morning flow. [`Compose`]
//! wraps the host's model for that one spec: it runs the widget checks on
//! each filling and returns the diagnostics to the model with their place,
//! a bounded number of times. When the filling still fails, or the model is
//! unavailable, the call fails; the executor keeps the run at this node and
//! the driver retries it after a backoff. There is no fallback filling.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    chat::{ChatText, DayEntry, DayGroup, plain},
    clock::Clock,
    think::{Effort, Metered, Think, ThinkRequest, ThinkSpec, ThinkUsage},
    types::{Type, Value},
    widget::{WidgetCode, WidgetDiagnostic},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::{
    Result,
    widget_checks::{self, WidgetCheckError},
};

pub(crate) const COMPOSE: &str = "compose";
/// Marks the spec; the wrapper never matches a spec by its wording.
const MARKER: &str = "cynosure:morning-summary\n";
/// A parameter of this step only. Low is provisional: the stub model passes
/// trivially; a live run on the archive must confirm it or raise it.
pub const EFFORT: Effort = Effort::Low;
/// Model calls per executor attempt: the first filling and two corrections.
const CALLS: usize = 3;
const BACKOFF_MIN: Duration = Duration::from_secs(30);
const BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);

const TASK: &str = "Compose the manager's morning summary from `candidates` (JSON). `draft` is your own full picture of the morning with the reasons for what goes in and what stays out; compress it, do not redo it. You select; the widgets own layout, colors, limits and wording of the rows. Return only ids and indexes that appear in the candidates.
- decisions: return `decision_order` unchanged; the order comes from the facts in the draft.
- tasks: the tasks to show in «Задачи», in order. Mail tasks (kind mail) are always shown and do not count against task_limit; include at most task_limit action tasks, those only the manager can do and that matter today first. A note only when it changes what the manager does: what is missing, what will fail, what can be skipped; never repeat the task text, its why or its carry-over.
- mail and folded: place every receipt id exactly once. An own row in `mail` when the manager would want to know what you did (a person or topic that matters to them); `folded` for routine work that only adds up to «Остальное».
- groups and meetings: group today's meetings by how much the manager is needed, such as «нужны вы», «можно поручить», «по желанию»; you may choose other short labels that serve the morning better. At most four groups, declare only groups you use, and put every meeting (by its index) into one group. A note on a meeting only when it changes what the manager does before it.
Never invent facts, people or records that are not in the candidates.";

fn guidance() -> String {
    format!(
        "{MARKER}{}",
        widget_checks::prompt::for_widget(TASK, widget_checks::prompt::Widget::Day)
    )
}

/// What the morning collector found. Serialized as compact JSON text so the
/// prompt stays small. Fields added later default, so an older collected
/// command still decodes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidates {
    /// Since the previous morning summary, up to this one.
    #[serde(default)]
    pub window: Window,
    /// Letters that arrived in the window.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub letters: Vec<LetterCandidate>,
    /// What the previous summary showed or promised that is still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousMorning>,
    pub date: String,
    pub time_zone: String,
    pub task_limit: u32,
    pub decisions: Vec<DecisionCandidate>,
    pub tasks: Vec<TaskCandidate>,
    pub receipts: Vec<ReceiptCandidate>,
    /// Bulk work that is always folded: status and archive counts.
    pub folded_counts: BTreeMap<String, u32>,
    pub plan: Vec<PlanCandidate>,
    pub meetings: Vec<MeetingCandidate>,
    /// People the rows mention, for context only.
    pub entities: Vec<EntityCandidate>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionCandidate {
    pub id: String,
    pub question: String,
    /// The prepared message or request text the card carries, when the
    /// question alone does not say what is asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// Memory entity of the letter that asked, for a decision from mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    /// Original subject and excerpt for a stored mail card that needs wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_card_source: Option<String>,
    /// When the request first arrived (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Memory entities of the letters that asked the same again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<String>,
    /// What an earlier morning found and recorded on the letter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_outcomes: Vec<super::investigate::Outcome>,
    /// Letters of decisions this one waited for, as recorded earlier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_waits_for: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub since: String,
    pub until: String,
    /// The date of the previous summary; none on the first morning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_morning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LetterCandidate {
    pub entity: String,
    pub from: String,
    pub subject: String,
    pub received: String,
    pub summary: String,
    /// The pending decision this letter asked for or repeated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviousMorning {
    pub date: String,
    /// Decisions it showed that still wait.
    pub decisions: Vec<String>,
    /// Tasks it showed that are still open.
    pub tasks: Vec<String>,
    /// What the assistant planned for that day, with the state it reached.
    pub plan: Vec<PlanCandidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Mail,
    Action,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskCandidate {
    pub id: String,
    pub kind: TaskKind,
    pub text: String,
    pub why: String,
    pub carried: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReceiptCandidate {
    pub id: String,
    pub person: String,
    pub topic: String,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanCandidate {
    pub at: String,
    pub label: String,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeetingCandidate {
    pub index: u32,
    pub title: String,
    pub start: String,
    pub end: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntityCandidate {
    pub id: String,
    pub name: String,
}

/// The model's typed filling of the summary.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filling {
    pub decisions: Vec<String>,
    pub tasks: Vec<TaskPick>,
    pub mail: Vec<String>,
    pub folded: Vec<String>,
    pub groups: Vec<String>,
    pub meetings: Vec<MeetingPick>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPick {
    pub id: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingPick {
    pub index: u32,
    pub group: u32,
    pub note: Option<String>,
}

pub(crate) fn filling_type() -> Type {
    let list = |t| Type::List(Box::new(t));
    let note = || Type::Optional(Box::new(Type::Text));
    Type::Record(
        [
            ("decisions".into(), list(Type::Text)),
            (
                "tasks".into(),
                list(Type::Record(
                    [("id".into(), Type::Text), ("note".into(), note())].into(),
                )),
            ),
            ("mail".into(), list(Type::Text)),
            ("folded".into(), list(Type::Text)),
            ("groups".into(), list(Type::Text)),
            (
                "meetings".into(),
                list(Type::Record(
                    [
                        ("index".into(), Type::Number),
                        ("group".into(), Type::Number),
                        ("note".into(), note()),
                    ]
                    .into(),
                )),
            ),
        ]
        .into(),
    )
}

pub(crate) fn spec() -> ThinkSpec {
    ThinkSpec {
        task: guidance(),
        inputs: [("candidates".into(), Type::Text)].into(),
        response: filling_type(),
        effort: Some(EFFORT),
    }
}

pub(super) fn is_compose(spec: &ThinkSpec) -> bool {
    spec.task.starts_with(MARKER)
}

/// A typed value as plain JSON, for decoding into Rust types.
pub(crate) fn json(value: &Value) -> Json {
    match value {
        Value::Text(s) | Value::Time(s) => Json::String(s.clone()),
        Value::Number(n) => Json::Number(n.clone()),
        Value::Bool(b) => Json::Bool(*b),
        Value::Record(fields) => Json::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), json(value)))
                .collect(),
        ),
        Value::List(items) | Value::Tuple(items) => Json::Array(items.iter().map(json).collect()),
        Value::Optional(None) => Json::Null,
        Value::Optional(Some(value)) => json(value),
        Value::EntityRef(id) => Json::String(id.0.clone()),
        Value::Sum { variant, .. } => Json::String(variant.clone()),
        Value::Duration(d) => serde_json::json!(d),
    }
}

/// Plain JSON as a value of `ty`; only records, lists, optionals and scalars.
pub(super) fn typed(ty: &Type, json: &Json) -> Option<Value> {
    Some(match (ty, json) {
        (Type::Text, Json::String(s)) => Value::Text(s.clone()),
        (Type::Number, Json::Number(n)) => Value::Number(n.clone()),
        (Type::Bool, Json::Bool(b)) => Value::Bool(*b),
        (Type::Record(fields), Json::Object(map)) => Value::Record(
            fields
                .iter()
                .map(|(key, ty)| Some((key.clone(), typed(ty, map.get(key)?)?)))
                .collect::<Option<_>>()?,
        ),
        (Type::List(item), Json::Array(items)) => Value::List(
            items
                .iter()
                .map(|v| typed(item, v))
                .collect::<Option<_>>()?,
        ),
        (Type::Optional(_), Json::Null) => Value::Optional(None),
        (Type::Optional(item), json) => Value::Optional(Some(Box::new(typed(item, json)?))),
        _ => return None,
    })
}

impl Filling {
    pub fn decode(value: &Value) -> Result<Self> {
        Ok(serde_json::from_value(json(value))?)
    }
    pub fn encode(&self) -> Value {
        typed(
            &filling_type(),
            &serde_json::to_value(self).expect("filling JSON"),
        )
        .expect("filling matches its type")
    }
}

impl Candidates {
    pub fn decode(inputs: &cynosure_contract::types::Bindings) -> Result<Self> {
        let Some(Value::Text(text)) = inputs.get("candidates") else {
            return Err("missing morning candidates".into());
        };
        Ok(serde_json::from_str(text)?)
    }
    pub fn encode(&self) -> Value {
        Value::Text(serde_json::to_string(self).expect("candidates JSON"))
    }
}

struct Out(Vec<WidgetDiagnostic>);
impl Out {
    fn push(&mut self, code: WidgetCode, pointer: String, message: &str, hint: &str) {
        self.0.push(WidgetDiagnostic {
            code,
            pointer,
            message: message.into(),
            hint: Some(hint.into()),
        });
    }
    fn unknown(&mut self, pointer: String) {
        self.push(
            WidgetCode::UnknownRecord,
            pointer,
            "The id is not among the candidates.",
            "Copy an id exactly as the candidates list it; never invent one.",
        );
    }
    fn duplicate(&mut self, pointer: String) {
        self.push(
            WidgetCode::DuplicateRecord,
            pointer,
            "The record is already placed.",
            "Place each record once.",
        );
    }
}

/// The widget checks of one filling against its candidates. Pointers are
/// RFC 6901 paths into the filling.
pub fn check(candidates: &Candidates, filling: &Filling) -> Vec<WidgetDiagnostic> {
    let mut out = Out(vec![]);
    // Decisions: an order of all pending decisions.
    let pending: HashSet<_> = candidates.decisions.iter().map(|d| d.id.as_str()).collect();
    let mut seen = HashSet::new();
    for (i, id) in filling.decisions.iter().enumerate() {
        let at = format!("/decisions/{i}");
        if !pending.contains(id.as_str()) {
            out.unknown(at);
        } else if !seen.insert(id.as_str()) {
            out.duplicate(at);
        }
    }
    for decision in &candidates.decisions {
        if !seen.contains(decision.id.as_str()) {
            out.push(
                WidgetCode::MissingRecord,
                "/decisions".into(),
                "A pending decision is missing.",
                &format!(
                    "Every pending decision is shown; add «{}» in its place.",
                    decision.id
                ),
            );
        }
    }
    // Tasks: known ids, at most the limit of action tasks.
    let tasks: HashMap<_, _> = candidates
        .tasks
        .iter()
        .map(|t| (t.id.as_str(), t))
        .collect();
    let mut seen = HashSet::new();
    let mut actions = 0;
    for (i, pick) in filling.tasks.iter().enumerate() {
        let at = format!("/tasks/{i}");
        let Some(task) = tasks.get(pick.id.as_str()) else {
            out.unknown(format!("{at}/id"));
            continue;
        };
        if !seen.insert(pick.id.as_str()) {
            out.duplicate(format!("{at}/id"));
            continue;
        }
        if task.kind == TaskKind::Action {
            actions += 1;
            if actions > candidates.task_limit {
                out.push(
                    WidgetCode::TaskLimit,
                    format!("{at}/id"),
                    "More action tasks than the limit.",
                    &format!(
                        "Show at most {} action tasks; mail tasks do not count. Keep those only the manager can do today.",
                        candidates.task_limit
                    ),
                );
            }
        }
        if let Some(note) = &pick.note {
            let visible = [task.text.as_str(), task.why.as_str()];
            note_checks(&mut out, &format!("{at}/note"), note, &visible);
        }
    }
    // Receipts: each mail receipt is an own row or folded, exactly once.
    let receipts: HashSet<_> = candidates.receipts.iter().map(|r| r.id.as_str()).collect();
    let mut seen = HashSet::new();
    for (name, ids) in [("mail", &filling.mail), ("folded", &filling.folded)] {
        for (i, id) in ids.iter().enumerate() {
            let at = format!("/{name}/{i}");
            if !receipts.contains(id.as_str()) {
                out.unknown(at);
            } else if !seen.insert(id.as_str()) {
                out.duplicate(at);
            }
        }
    }
    for receipt in &candidates.receipts {
        if !seen.contains(receipt.id.as_str()) {
            out.push(
                WidgetCode::MissingRecord,
                "/mail".into(),
                "A receipt is neither an own row nor folded.",
                &format!("Put «{}» into `mail` or `folded`.", receipt.id),
            );
        }
    }
    // Day: the shared grouping check on the meetings the agent placed, then
    // every meeting in exactly one group.
    let mut placed = HashSet::new();
    let mut day = vec![];
    for (i, pick) in filling.meetings.iter().enumerate() {
        let at = format!("/meetings/{i}");
        let Some(meeting) = candidates.meetings.iter().find(|m| m.index == pick.index) else {
            out.unknown(format!("{at}/index"));
            continue;
        };
        if !placed.insert(pick.index) {
            out.duplicate(format!("{at}/index"));
        }
        if let Some(note) = &pick.note {
            note_checks(&mut out, &format!("{at}/note"), note, &[&meeting.title]);
        }
        day.push(DayEntry::Meeting {
            title: meeting.title.clone(),
            start: meeting.start.clone(),
            end: meeting.end.clone(),
            group: u8::try_from(pick.group).ok().or(Some(u8::MAX)),
        });
    }
    let groups: Vec<_> = filling
        .groups
        .iter()
        .map(|label| DayGroup {
            label: label.clone(),
        })
        .collect();
    let picked: Vec<_> = filling.meetings.iter().enumerate().collect();
    for mut item in widget_checks::day_grouping(&day, &groups) {
        item.pointer = repoint(&item.pointer, &picked);
        out.0.push(item);
    }
    for meeting in &candidates.meetings {
        if !placed.contains(&meeting.index) {
            out.push(
                WidgetCode::GroupAssignment,
                "/meetings".into(),
                "A meeting of the day has no group.",
                &format!(
                    "Put meeting {} («{}») into one of the groups.",
                    meeting.index, meeting.title
                ),
            );
        }
    }
    out.0
}

/// The shared Day check points into the published day; point into the filling.
fn repoint(pointer: &str, picked: &[(usize, &MeetingPick)]) -> String {
    if let Some(rest) = pointer.strip_prefix("/day_groups") {
        return format!("/groups{}", rest.strip_suffix("/label").unwrap_or(rest));
    }
    if let Some(rest) = pointer.strip_prefix("/day/")
        && let Some((index, field)) = rest.split_once('/')
        && let Ok(index) = index.parse::<usize>()
        && let Some((i, _)) = picked.get(index)
    {
        return format!("/meetings/{i}/{field}");
    }
    pointer.into()
}

fn note_checks(out: &mut Out, pointer: &str, note: &str, visible: &[&str]) {
    // Same rules as a caption: a new fact, one line, plain text.
    let text: ChatText = plain(note);
    let flat = note.trim();
    if flat.is_empty() {
        out.push(
            WidgetCode::RepeatedCaption,
            pointer.into(),
            "The note is empty.",
            "Leave the note out (null) when there is nothing that changes the manager's actions.",
        );
        return;
    }
    for mut item in widget_checks::caption_diagnostics(pointer, &text, visible) {
        // A note is one text field, not a list of text parts.
        item.pointer = pointer.into();
        out.0.push(item);
    }
}

/// One failed attempt per run, so the driver knows when to retry and the
/// user hears once that the summary is late.
#[derive(Clone, Copy, Debug)]
struct Failure {
    count: u32,
    retry_at_ms: i64,
    notified: bool,
}

/// Shared by the wrapper (writes) and the host driver (reads).
pub(crate) struct ComposeState {
    db: Mutex<Connection>,
    clock: Arc<dyn Clock>,
    failures: Mutex<HashMap<RunId, Failure>>,
    /// Mornings collected but not yet published.
    composing: Mutex<HashSet<RunId>>,
}

impl ComposeState {
    pub(crate) fn open(path: &Path, clock: Arc<dyn Clock>) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS morning_usage (
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL,
            invocation_id TEXT NOT NULL,
            effort TEXT,
            input_tokens INTEGER,
            output_tokens INTEGER,
            reasoning_tokens INTEGER,
            outcome TEXT NOT NULL CHECK (outcome IN ('accepted','diagnostics','error')),
            diagnostics INTEGER NOT NULL,
            at_ms INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS morning_research (
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL,
            invocation_id TEXT NOT NULL,
            step INTEGER NOT NULL,
            effort TEXT,
            input_tokens INTEGER,
            output_tokens INTEGER,
            reasoning_tokens INTEGER,
            wall_ms INTEGER NOT NULL,
            at_ms INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS morning_research_run (
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL,
            tool_calls INTEGER NOT NULL,
            outcome TEXT NOT NULL,
            issues TEXT NOT NULL,
            at_ms INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS morning_draft (
            run_id TEXT PRIMARY KEY,
            stored TEXT NOT NULL,
            at_ms INTEGER NOT NULL) STRICT;",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            clock,
            failures: Default::default(),
            composing: Default::default(),
        })
    }

    pub(crate) fn composing(&self, run: &RunId, active: bool) {
        let mut set = self.composing.lock().expect("compose state lock");
        if active {
            set.insert(run.clone());
        } else {
            set.remove(run);
        }
    }

    /// A morning is being composed and has not failed: new decisions wait
    /// for its carousel instead of getting their own message first.
    pub(crate) fn holds_decisions(&self) -> bool {
        let failures = self.failures.lock().expect("compose state lock");
        self.composing
            .lock()
            .expect("compose state lock")
            .iter()
            .any(|run| !failures.contains_key(run))
    }

    /// The run failed recently; leave it to its backoff.
    pub(crate) fn waiting(&self, run: &RunId) -> bool {
        let now = self.clock.now_ms();
        self.failures
            .lock()
            .expect("compose state lock")
            .get(run)
            .is_some_and(|f| f.retry_at_ms > now)
    }

    /// Runs whose summary is late and whose user has not been told yet.
    pub(crate) fn unnotified(&self) -> Vec<RunId> {
        self.failures
            .lock()
            .expect("compose state lock")
            .iter()
            .filter(|(_, f)| !f.notified)
            .map(|(run, _)| run.clone())
            .collect()
    }

    pub(crate) fn mark_notified(&self, run: &RunId) {
        if let Some(f) = self
            .failures
            .lock()
            .expect("compose state lock")
            .get_mut(run)
        {
            f.notified = true;
        }
    }

    fn failed(&self, run: &RunId) {
        let now = self.clock.now_ms();
        let mut failures = self.failures.lock().expect("compose state lock");
        let entry = failures.entry(run.clone()).or_insert(Failure {
            count: 0,
            retry_at_ms: now,
            notified: false,
        });
        entry.count += 1;
        let delay = BACKOFF_MIN
            .saturating_mul(1 << (entry.count - 1).min(10))
            .min(BACKOFF_MAX);
        entry.retry_at_ms = now + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
    }

    fn succeeded(&self, run: &RunId) {
        // Keep a notified failure so a later failure cannot announce again.
        let mut failures = self.failures.lock().expect("compose state lock");
        if let Some(f) = failures.get_mut(run) {
            f.retry_at_ms = 0;
        }
    }

    fn record(
        &self,
        request: &ThinkRequest,
        usage: Option<ThinkUsage>,
        outcome: &str,
        diagnostics: usize,
    ) -> Result<()> {
        let db = self.db.lock().expect("compose usage lock");
        db.execute(
            "INSERT INTO morning_usage (run_id, invocation_id, effort, input_tokens, output_tokens,
            reasoning_tokens, outcome, diagnostics, at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                request.invocation.run.0,
                request.invocation.invocation.0,
                request.spec.effort.map(Effort::as_str),
                usage.map(|u| u.input_tokens as i64),
                usage.map(|u| u.output_tokens as i64),
                usage.and_then(|u| u.reasoning_tokens).map(|n| n as i64),
                outcome,
                diagnostics as i64,
                self.clock.now_ms(),
            ],
        )?;
        Ok(())
    }

    fn record_research(
        &self,
        request: &ThinkRequest,
        observed: &cynosure_llm_client::ObservedResult,
    ) -> Result<()> {
        let db = self.db.lock().expect("compose usage lock");
        let now = self.clock.now_ms();
        for turn in &observed.turns {
            db.execute(
                "INSERT INTO morning_research (run_id, invocation_id, step, effort, input_tokens,
                output_tokens, reasoning_tokens, wall_ms, at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    request.invocation.run.0,
                    request.invocation.invocation.0,
                    turn.step,
                    request.spec.effort.map(Effort::as_str),
                    turn.usage.map(|u| u.input_tokens as i64),
                    turn.usage.map(|u| u.output_tokens as i64),
                    turn.usage.and_then(|u| u.reasoning_tokens).map(|n| n as i64),
                    turn.wall_time.as_millis() as i64,
                    now,
                ],
            )?;
        }
        db.execute(
            "INSERT INTO morning_research_run (run_id, tool_calls, outcome, issues, at_ms)
             VALUES (?1,?2,?3,?4,?5)",
            params![
                request.invocation.run.0,
                observed.tool_calls,
                if observed.result.is_ok() {
                    "accepted"
                } else {
                    "error"
                },
                serde_json::to_string(&observed.issues)?,
                now,
            ],
        )?;
        Ok(())
    }

    pub(crate) fn store_draft(
        &self,
        run: &RunId,
        stored: &super::investigate::Stored,
    ) -> Result<()> {
        let db = self.db.lock().expect("compose usage lock");
        db.execute(
            "INSERT INTO morning_draft VALUES (?1,?2,?3)
             ON CONFLICT(run_id) DO UPDATE SET stored=excluded.stored, at_ms=excluded.at_ms",
            params![run.0, serde_json::to_string(stored)?, self.clock.now_ms()],
        )?;
        Ok(())
    }

    /// The checked draft of one morning, once its research has finished.
    pub(crate) fn draft(&self, run: &RunId) -> Result<Option<super::investigate::Stored>> {
        use rusqlite::OptionalExtension;
        let db = self.db.lock().expect("compose usage lock");
        let stored: Option<String> = db
            .query_row(
                "SELECT stored FROM morning_draft WHERE run_id=?1",
                [&run.0],
                |r| r.get(0),
            )
            .optional()?;
        Ok(stored.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// All model calls of one morning run, research and compression, as the
    /// call log recorded them.
    pub fn usage(&self, run: &RunId) -> Result<MorningUsage> {
        let db = self.db.lock().expect("compose usage lock");
        Ok(db.query_row(
            "SELECT count(*), coalesce(sum(i),0), coalesce(sum(o),0), sum(r), count(i),
             (SELECT coalesce(sum(tool_calls),0) FROM morning_research_run WHERE run_id=?1)
             FROM (SELECT input_tokens i, output_tokens o, reasoning_tokens r FROM morning_usage WHERE run_id=?1
                   UNION ALL SELECT input_tokens, output_tokens, reasoning_tokens FROM morning_research WHERE run_id=?1)",
            [&run.0],
            |r| {
                Ok(MorningUsage {
                    calls: r.get::<_, i64>(0)? as u32,
                    metered_calls: r.get::<_, i64>(4)? as u32,
                    input_tokens: r.get::<_, i64>(1)? as u64,
                    output_tokens: r.get::<_, i64>(2)? as u64,
                    reasoning_tokens: r.get::<_, Option<i64>>(3)?.map(|n| n as u64),
                    memory_reads: r.get::<_, i64>(5)? as u32,
                })
            },
        )?)
    }
}

/// Token totals of one morning summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MorningUsage {
    pub calls: u32,
    /// Calls whose provider reported usage.
    pub metered_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: Option<u64>,
    /// Memory tool calls the research made.
    pub memory_reads: u32,
}

impl std::fmt::Display for MorningUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} model calls ({} with usage), input {} tokens, output {} tokens",
            self.calls, self.metered_calls, self.input_tokens, self.output_tokens
        )?;
        if let Some(reasoning) = self.reasoning_tokens {
            write!(f, " (reasoning {reasoning})")?;
        }
        write!(f, ", {} memory reads", self.memory_reads)
    }
}

/// The executor's model with the morning step's research, checks and
/// compression around it.
pub(crate) struct Compose {
    pub(crate) inner: Arc<dyn Think>,
    /// The model for the morning step; the host's model unless provisioned.
    pub(crate) model: Arc<dyn Think>,
    /// The same step's research turns, with memory tools.
    pub(crate) research: Arc<dyn cynosure_llm_client::ModelStep>,
    pub(crate) memory: Arc<cynosure_memory_store::MemoryStore>,
    pub(crate) state: Arc<ComposeState>,
}

impl Think for Compose {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        if !is_compose(&request.spec) {
            return self.inner.think(request);
        }
        Box::pin(async move {
            let run = request.invocation.run.clone();
            match self.compose(request).await {
                Ok(value) => {
                    self.state.succeeded(&run);
                    match self.state.usage(&run) {
                        Ok(usage) => eprintln!("morning summary {}: {usage}", run.0),
                        Err(err) => eprintln!("morning summary usage: {err}"),
                    }
                    Ok(value)
                }
                Err(err) => {
                    self.state.failed(&run);
                    Err(err)
                }
            }
        })
    }

    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        if !is_compose(&request.spec) {
            return self.inner.think_metered(request);
        }
        Box::pin(async move {
            Ok(Metered {
                value: self.think(request).await?,
                usage: None,
            })
        })
    }
}

/// What the compression call reads: the candidates, the draft without its
/// dependency details, and the order the host computed.
#[derive(Serialize)]
struct Compression<'a> {
    #[serde(flatten)]
    candidates: &'a Candidates,
    draft: DraftView<'a>,
    decision_order: Vec<String>,
}

#[derive(Serialize)]
struct DraftView<'a> {
    picture: &'a str,
    include: &'a [super::investigate::Reason],
    exclude: &'a [super::investigate::Reason],
}

impl Compose {
    /// Research once per morning run: a retry after a failed compression
    /// reuses the stored draft instead of reading memory again.
    async fn investigate(
        &self,
        request: &ThinkRequest,
        candidates: &Candidates,
    ) -> Result<super::investigate::Stored> {
        use super::investigate as research;
        let run = &request.invocation.run;
        if let Some(stored) = self.state.draft(run)? {
            return Ok(stored);
        }
        let reader = self.memory.reader();
        let agent = cynosure_llm_client::MemoryThink::open(
            self.research.clone(),
            reader.clone(),
            research::STEPS,
        )?;
        let ask = ThinkRequest {
            assistant_name: None,
            invocation: request.invocation.clone(),
            spec: research::spec(),
            inputs: [("candidates".into(), candidates.encode())].into(),
        };
        let check_reader = reader.clone();
        let observed = agent
            .run_observed_recovering(
                ask.clone(),
                cynosure_llm_client::ObservedOptions {
                    history: true,
                    ..Default::default()
                },
                move |value, _| {
                    let draft = research::Draft::decode(value).map_err(|_| {
                        cynosure_llm_client::FinalRejection {
                            code: "morning_draft_shape",
                            feedback: None,
                        }
                    })?;
                    research::check(candidates, &draft, &check_reader).map_err(research::rejection)
                },
            )
            .await;
        self.state.record_research(&ask, &observed)?;
        let draft = research::Draft::decode(&observed.result?)?;
        let ranks = research::order(candidates, &draft);
        let text = research::render(candidates, &draft, &ranks);
        let memory = self.memory.clone();
        let (run_id, for_memory, draft_for_memory) =
            (run.0.clone(), candidates.clone(), draft.clone());
        let entity = tokio::task::spawn_blocking(move || {
            research::remember(&memory, &run_id, &for_memory, &draft_for_memory, &text)
        })
        .await??;
        let stored = research::Stored {
            draft,
            ranks,
            entity: entity.0,
        };
        self.state.store_draft(run, &stored)?;
        Ok(stored)
    }

    async fn compose(&self, request: ThinkRequest) -> Result<Value> {
        let candidates = Candidates::decode(&request.inputs)?;
        let stored = self.investigate(&request, &candidates).await?;
        let order = stored.order();
        let compression = Compression {
            candidates: &candidates,
            draft: DraftView {
                picture: &stored.draft.picture,
                include: &stored.draft.include,
                exclude: &stored.draft.exclude,
            },
            decision_order: order.clone(),
        };
        let mut request = request;
        request.inputs.insert(
            "candidates".into(),
            Value::Text(serde_json::to_string(&compression)?),
        );
        let task = request.spec.task.clone();
        let mut attempt = request;
        let mut last = vec![];
        for call in 0..CALLS {
            let reply = self.model.think_metered(attempt.clone()).await;
            let Metered { value, usage } = match reply {
                Ok(reply) => reply,
                Err(err) => {
                    self.state.record(&attempt, None, "error", 0)?;
                    return Err(err);
                }
            };
            let filling = match Filling::decode(&value) {
                // The order is the host's, from the draft's facts.
                Ok(filling) => Filling {
                    decisions: order.clone(),
                    ..filling
                },
                Err(err) => {
                    self.state.record(&attempt, usage, "error", 0)?;
                    return Err(err);
                }
            };
            let diagnostics = check(&candidates, &filling);
            if diagnostics.is_empty() {
                self.state.record(&attempt, usage, "accepted", 0)?;
                return Ok(filling.encode());
            }
            self.state
                .record(&attempt, usage, "diagnostics", diagnostics.len())?;
            if call + 1 < CALLS {
                attempt.spec.task = feedback(&task, &filling, &diagnostics);
            }
            last = diagnostics;
        }
        Err(Box::new(WidgetCheckError(last)))
    }
}

/// The task again with the rejected filling and where it failed.
fn feedback(task: &str, filling: &Filling, diagnostics: &[WidgetDiagnostic]) -> String {
    use std::fmt::Write;
    let mut out = format!(
        "{task}\n\nYour previous filling failed the widget checks:\n{}\nDiagnostics (pointer into that filling: problem; hint):\n",
        serde_json::to_string(filling).unwrap_or_default()
    );
    for item in diagnostics {
        let _ = writeln!(out, "- {item}");
    }
    out.push_str("Fix exactly those fields and return the whole filling again.");
    out
}

/// A deterministic stand-in for the model, for tests and the offline archive
/// preview only. It is never installed as a fallback for a real model.
pub struct StubModel;

impl StubModel {
    pub fn fill(candidates: &Candidates) -> Filling {
        let mut tasks: Vec<_> = candidates.tasks.iter().collect();
        tasks.sort_by_key(|t| t.carried.is_none());
        let mut actions = 0;
        let tasks = tasks
            .into_iter()
            .filter(|t| {
                if t.kind == TaskKind::Action {
                    actions += 1;
                    actions <= candidates.task_limit
                } else {
                    true
                }
            })
            .map(|t| TaskPick {
                id: t.id.clone(),
                note: None,
            })
            .collect();
        // Optional or delegable by title; everything else needs the manager.
        let kind = |title: &str| {
            let title = title.to_lowercase();
            if ["синк", "sync", "демо", "обзор", "рассылк"]
                .iter()
                .any(|w| title.contains(w))
            {
                2
            } else if ["маркетинг", "кампани", "статус"]
                .iter()
                .any(|w| title.contains(w))
            {
                1
            } else {
                0
            }
        };
        let labels = ["нужны вы", "можно поручить", "по желанию"];
        let used: Vec<usize> = {
            let mut used: Vec<_> = candidates.meetings.iter().map(|m| kind(&m.title)).collect();
            used.sort();
            used.dedup();
            used
        };
        Filling {
            decisions: candidates.decisions.iter().map(|d| d.id.clone()).collect(),
            tasks,
            mail: candidates.receipts.iter().map(|r| r.id.clone()).collect(),
            folded: vec![],
            groups: used.iter().map(|&k| labels[k].into()).collect(),
            meetings: candidates
                .meetings
                .iter()
                .map(|m| MeetingPick {
                    index: m.index,
                    group: used.iter().position(|&k| k == kind(&m.title)).unwrap_or(0) as u32,
                    note: None,
                })
                .collect(),
        }
    }
}

impl Think for StubModel {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        if super::investigate::is_investigation(&request.spec) {
            return Box::pin(async move { super::investigate::stub(&request).await });
        }
        Box::pin(async move {
            if !is_compose(&request.spec) {
                return Err("the stub only fills the morning summary".into());
            }
            Ok(Self::fill(&Candidates::decode(&request.inputs)?).encode())
        })
    }
}

#[cfg(test)]
mod tests;
