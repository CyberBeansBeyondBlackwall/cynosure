//! The research half of the morning step: the agent reads the window and
//! what stayed open, queries memory itself, and writes a full draft. The host
//! checks the draft, stores it next to the summary (and in memory, where the
//! debug «Память» view shows it), records the dependencies it found as links,
//! and orders the decisions by those facts. Compression into widgets follows
//! in [`super::compose`].
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use cynosure_contract::{
    ContractFuture,
    slot::{Slot, SlotChange, SlotName},
    think::{Effort, Think, ThinkRequest, ThinkSpec},
    types::{EntityId, Type, Value},
    widget::{WidgetCode, WidgetDiagnostic},
};
use cynosure_llm_client::{
    FinalRejection, ModelStep, Step, StepFuture, ThinkError, ToolMode, ToolTurn,
};
use cynosure_memory_store::{MemoryReader, MemoryStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::compose::{Candidates, DecisionCandidate, json, typed};
use crate::{
    Result,
    triage::mail_card::{self, MailCard},
};

/// Marks the research spec; the wrapper never matches a spec by its wording.
pub(crate) const MARKER: &str = "cynosure:morning-investigation\n";
/// Research reads and weighs more than compression, so it thinks harder.
pub const EFFORT: Effort = Effort::Medium;
/// Model turns of one investigation, the last one answer-only.
pub(crate) const STEPS: u32 = 12;
/// Outcomes one decision may list; more would not fit a calm sheet.
const MAX_OUTCOMES: usize = 8;
const MAX_LINE: usize = 160;

/// Slots on a decision's letter that hold what the agent found. The memory
/// catalog is frozen per database, so these are plain named slots of the
/// built-in `EntityRef` and `Text` types; every reference is a memory link.
pub(crate) const MOVES: &str = "decision.moves.";
pub(crate) const WAITS: &str = "decision.waits_for.";
const DRAFT_NAMESPACE: &str = "morning-draft";
pub(crate) const DRAFT_SLOT: &str = "morning_draft";
const DRAFT_TITLE: &str = "morning_draft.title";
const DRAFT_DECISION: &str = "morning_draft.decision.";

const TASK: &str = "You prepare the manager's morning summary the way a chief of staff prepares a briefing: first the full picture, then a hard selection. This step writes the full picture; a later step compresses it into the summary's widgets.
`candidates` (JSON) holds the window and the continuity:
- `window`: the interval since the previous morning summary (or, on the first morning, since yesterday's start). `letters` are the letters that arrived in it, `receipts` what the assistant did by scenario.
- continuity: every still-pending `decisions` item (who asked, when first, `repeats` = letters that asked the same again, and what an earlier morning found), open `tasks`, `previous` (what the last summary showed and promised and is still open), today's `meetings` and `plan`.
Ids of entities (`letter`, `entity`, `repeats`, `entities`) are memory ids. Use the read-only memory tools to get the context that is missing where it changes what the manager should do: read_entity and links/backlinks around a decision's letter (people, assignments, meetings, earlier letters), search_text for a topic across letters, history for when something was asked, promised or changed. Send at most eight tool calls per turn, in several turns if needed; you need not read everything.
Return, in Russian:
- picture: the full picture grouped by topic (a person, assignment, client or meeting that several items share): what changed since the previous summary, what is still open and why, what is connected to what. Short paragraphs of plain text; every claim from candidates or tool results.
- decisions: every pending decision exactly once, by its id:
  - outcomes: the other things that move forward once the manager answers, whatever the answer: work someone else can start or finish, a letter that can be answered, a task that unblocks, another decision that becomes answerable. One short line each, future tense, the actor as subject, calm and positive: «Олег заведёт доступ к CRM», «Анна начнёт онбординг», «Отвечу Олегу». `entity`: the memory id of the task, meeting or person the outcome is about — the manager opens it from the line, so it must be an entity with a Task, Person, ProfileMeeting or ProfileMailbox slot, found in memory, never invented. Count only other things: not the decision's own action restated (if the decision is «поручить Ирине КП», «Ирина подготовит КП» is the decision itself), not the manager's own follow-up, not its own letters or repeats, nothing vague or merely possible. A decision that another pending decision waits for moves that one forward too. Empty when nothing else depends on it — most decisions move nothing else, and that is fine.
  - waits_for: ids of other pending decisions that must be answered before this one makes sense (access for a new hire waits for the offer). When B waits for A, A's outcomes include B's next step.
  - reason: one line with the facts that place it: who waits since when, what it unblocks, what deadline.
  - card: required only for a decision with mail_card_source, otherwise null. Use the original subject and excerpt, prepared request and memory to recover its wording. Use the displayed requester for grammatical number. Read relevant memory entities to link them. If the request already describes all important facts, return null for caption.
- include: what must reach the summary today and why (subject and reason).
- exclude: what you considered and leave out of the summary, and why: routine, already done, a duplicate of another item, nothing to do.
Never invent people, ids or facts; say in the picture what you could not find. Return the full investigation, including every input decision id exactly once, even after feedback about a single card.";

pub(crate) fn spec() -> ThinkSpec {
    ThinkSpec {
        task: format!("{MARKER}{TASK}\n{}", mail_card::PROMPT),
        inputs: [("candidates".into(), Type::Text)].into(),
        response: draft_type(),
        effort: Some(EFFORT),
    }
}

pub fn is_investigation(spec: &ThinkSpec) -> bool {
    spec.task.starts_with(MARKER)
}

/// The agent's full picture before compression.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub picture: String,
    pub decisions: Vec<Finding>,
    pub include: Vec<Reason>,
    pub exclude: Vec<Reason>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub outcomes: Vec<Outcome>,
    pub waits_for: Vec<String>,
    pub reason: String,
    #[serde(default)]
    pub(crate) card: Option<MailCard>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub text: String,
    pub entity: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    pub subject: String,
    pub reason: String,
}

pub(crate) fn draft_type() -> Type {
    let list = |t| Type::List(Box::new(t));
    let record = |fields: &[(&str, Type)]| {
        Type::Record(
            fields
                .iter()
                .map(|(k, t)| ((*k).into(), t.clone()))
                .collect(),
        )
    };
    let reason = record(&[("subject", Type::Text), ("reason", Type::Text)]);
    record(&[
        ("picture", Type::Text),
        (
            "decisions",
            list(record(&[
                ("id", Type::Text),
                (
                    "outcomes",
                    list(record(&[("text", Type::Text), ("entity", Type::Text)])),
                ),
                ("waits_for", list(Type::Text)),
                ("reason", Type::Text),
                ("card", mail_card::schema()),
            ])),
        ),
        ("include", list(reason.clone())),
        ("exclude", list(reason)),
    ])
}

impl Draft {
    pub fn decode(value: &Value) -> Result<Self> {
        Ok(serde_json::from_value(json(value))?)
    }
    pub fn encode(&self) -> Value {
        typed(
            &draft_type(),
            &serde_json::to_value(self).expect("draft JSON"),
        )
        .expect("draft matches its type")
    }
}

/// Why a draft cannot be used, as feedback the model can act on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    Decisions,
    UnknownEntity,
    Outcome,
    Waits,
    MailCards(Vec<WidgetDiagnostic>),
    MailCardCheck,
}

impl Problem {
    fn rejection(self) -> FinalRejection {
        let (code, feedback) = match self {
            Self::Decisions => (
                "morning_draft_decisions",
                "\nThe previous draft did not list every pending decision exactly once by its id. Return the whole draft again with each pending decision id once.",
            ),
            Self::UnknownEntity => (
                "morning_draft_entity",
                "\nAn outcome cited an entity id that is not in memory, or one that is not a task, meeting or person (it needs a Task, Person, ProfileMeeting or ProfileMailbox slot). Use only such ids from the candidates or tool results, or leave that outcome out. Return the whole draft again.",
            ),
            Self::Outcome => (
                "morning_draft_outcome",
                "\nAn outcome was empty, longer than one short line, pointed at the decision's own letter, or a decision had more than eight outcomes. Return the whole draft again.",
            ),
            Self::MailCards(issues) => {
                let mut rejection =
                    mail_card::reject_diagnostics("invalid_morning_mail_card", &issues);
                if let Some(feedback) = &mut rejection.feedback {
                    feedback.to_mut().push_str("\nThe decisions array must still include every pending decision from candidates exactly once. Use the decision IDs in the diagnostics to locate the affected cards.");
                }
                return rejection;
            }
            Self::MailCardCheck => {
                return FinalRejection {
                    code: "morning_mail_card_check",
                    feedback: None,
                };
            }
            Self::Waits => (
                "morning_draft_waits",
                "\nwaits_for named an unknown decision, the decision itself, or formed a cycle. Return the whole draft again.",
            ),
        };
        FinalRejection {
            code,
            feedback: Some(feedback.into()),
        }
    }
}

/// Every reference must resolve; the dependency graph must be usable.
pub(crate) fn check(
    candidates: &Candidates,
    draft: &Draft,
    reader: &MemoryReader,
) -> std::result::Result<(), Problem> {
    let pending: HashMap<_, _> = candidates
        .decisions
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();
    let mut seen = HashSet::new();
    for finding in &draft.decisions {
        if !pending.contains_key(finding.id.as_str()) || !seen.insert(finding.id.as_str()) {
            return Err(Problem::Decisions);
        }
    }
    if seen.len() != pending.len() {
        return Err(Problem::Decisions);
    }
    let canonical = |id: &str| -> std::result::Result<String, Problem> {
        match reader.slot_entity(&EntityId(id.trim().into())) {
            Ok(Some(entity)) => Ok(entity.id.0),
            _ => Err(Problem::UnknownEntity),
        }
    };
    // The line opens the entity's profile, which exists only for these.
    let openable = |id: &str| -> std::result::Result<String, Problem> {
        match reader.slot_entity(&EntityId(id.trim().into())) {
            Ok(Some(entity))
                if entity.slots.values().any(|e| {
                    matches!(
                        e.slot.type_id.0.as_str(),
                        "Task" | "Person" | "ProfileMeeting" | "ProfileMailbox"
                    )
                }) =>
            {
                Ok(entity.id.0)
            }
            _ => Err(Problem::UnknownEntity),
        }
    };
    let mut letters = HashMap::new();
    for decision in &candidates.decisions {
        if let Some(letter) = &decision.letter {
            letters.insert(decision.id.as_str(), canonical(letter)?);
        }
    }
    let mut issues = Vec::new();
    for (index, finding) in draft.decisions.iter().enumerate() {
        let decision = pending[finding.id.as_str()];
        match (&decision.mail_card_source, &finding.card) {
            (Some(_), Some(card)) => {
                let found = card
                    .diagnostics(reader, decision.request.as_deref().unwrap_or_default())
                    .map_err(|_| Problem::MailCardCheck)?;
                issues.extend(found.into_iter().map(|mut issue| {
                    issue.pointer = format!("/decisions/{index}{}", issue.pointer);
                    issue.message = format!("Decision {}. {}", finding.id, issue.message);
                    issue
                }));
            }
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => issues.push(WidgetDiagnostic {
                code: WidgetCode::DecisionQuestion,
                pointer: format!("/decisions/{index}/card"),
                message: format!("Decision {}. A card is required when the candidate has mail_card_source. Otherwise return null.", finding.id),
                hint: None,
            }),
        }
        if finding.outcomes.len() > MAX_OUTCOMES {
            return Err(Problem::Outcome);
        }
        let own = letters.get(finding.id.as_str());
        for outcome in &finding.outcomes {
            let text = outcome.text.trim();
            if text.is_empty() || text.chars().count() > MAX_LINE || text.contains('\n') {
                return Err(Problem::Outcome);
            }
            let target = openable(&outcome.entity)?;
            if own == Some(&target) {
                return Err(Problem::Outcome);
            }
        }
        for other in &finding.waits_for {
            if other == &finding.id || !pending.contains_key(other.as_str()) {
                return Err(Problem::Waits);
            }
        }
    }
    if !issues.is_empty() {
        return Err(Problem::MailCards(issues));
    }
    if cyclic(draft) {
        return Err(Problem::Waits);
    }
    Ok(())
}

pub(crate) fn rejection(problem: Problem) -> FinalRejection {
    problem.rejection()
}

fn cyclic(draft: &Draft) -> bool {
    let edges: HashMap<_, _> = draft
        .decisions
        .iter()
        .map(|f| (f.id.as_str(), &f.waits_for))
        .collect();
    // 0 unvisited, 1 on the stack, 2 done.
    fn visit<'a>(
        node: &'a str,
        edges: &HashMap<&'a str, &'a Vec<String>>,
        state: &mut HashMap<&'a str, u8>,
    ) -> bool {
        match state.get(node) {
            Some(1) => return true,
            Some(2) => return false,
            _ => {}
        }
        state.insert(node, 1);
        for next in edges.get(node).into_iter().flat_map(|v| v.iter()) {
            if visit(next.as_str(), edges, state) {
                return true;
            }
        }
        state.insert(node, 2);
        false
    }
    let mut state = HashMap::new();
    edges.keys().any(|node| visit(node, &edges, &mut state))
}

/// What places one decision in the order, all from memory and the draft.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rank {
    pub id: String,
    /// Not waiting for another pending decision.
    pub ready: bool,
    /// How many other things move forward after the answer.
    pub moves: usize,
    /// When the request first arrived; the longest wait goes first.
    pub since: Option<String>,
    pub repeats: usize,
}

/// Order: ready before blocked, more moved forward first, longer wait first,
/// more repeats first; the collector's order breaks remaining ties.
pub(crate) fn order(candidates: &Candidates, draft: &Draft) -> Vec<Rank> {
    let findings: HashMap<_, _> = draft.decisions.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut ranks: Vec<_> = candidates
        .decisions
        .iter()
        .enumerate()
        .map(|(index, d)| {
            let finding = findings.get(d.id.as_str());
            (
                index,
                Rank {
                    id: d.id.clone(),
                    ready: finding.is_none_or(|f| f.waits_for.is_empty()),
                    moves: finding.map_or(0, |f| f.outcomes.len()),
                    since: d.since.clone(),
                    repeats: d.repeats.len(),
                },
            )
        })
        .collect();
    let instant = |since: &Option<String>| {
        since
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|at| at.timestamp_millis())
            .unwrap_or(i64::MAX)
    };
    ranks.sort_by_key(|(index, r)| {
        (
            !r.ready,
            Reverse(r.moves),
            instant(&r.since),
            Reverse(r.repeats),
            *index,
        )
    });
    ranks.into_iter().map(|(_, r)| r).collect()
}

/// What a decision asks, in its most specific words.
fn label(decision: &DecisionCandidate) -> &str {
    decision.request.as_deref().unwrap_or(&decision.question)
}

/// The draft as one readable text, for the «Память» view and the record.
pub(crate) fn render(candidates: &Candidates, draft: &Draft, ranks: &[Rank]) -> String {
    use std::fmt::Write;
    let questions: HashMap<_, _> = candidates
        .decisions
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect();
    let findings: HashMap<_, _> = draft.decisions.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut out = String::new();
    let window = &candidates.window;
    let _ = writeln!(
        out,
        "Черновик утренней сводки {}\nОкно: {} — {}{}\n",
        candidates.date,
        window.since,
        window.until,
        if window.previous_morning.is_some() {
            " (с прошлой сводки)"
        } else {
            " (прошлой сводки нет — с начала вчерашнего дня)"
        }
    );
    let _ = writeln!(out, "КАРТИНА\n{}\n", draft.picture.trim());
    let _ = writeln!(out, "РЕШЕНИЯ — порядок");
    for (i, rank) in ranks.iter().enumerate() {
        let decision = questions.get(rank.id.as_str());
        let finding = findings.get(rank.id.as_str());
        let _ = writeln!(
            out,
            "{}. {}\n   {}; сдвинет {}; ждёт с {}; повторов {}",
            i + 1,
            decision.map_or(rank.id.as_str(), |d| label(d)),
            if rank.ready {
                "готово".to_string()
            } else {
                let after: Vec<_> = finding
                    .map(|f| {
                        f.waits_for
                            .iter()
                            .map(|w| questions.get(w.as_str()).map_or(w.as_str(), |d| label(d)))
                            .collect()
                    })
                    .unwrap_or_default();
                format!("ждёт другого решения: {}", after.join("; "))
            },
            rank.moves,
            rank.since.as_deref().unwrap_or("—"),
            rank.repeats,
        );
        if let Some(finding) = finding {
            for outcome in &finding.outcomes {
                let _ = writeln!(out, "   → {}", outcome.text);
            }
            if !finding.reason.trim().is_empty() {
                let _ = writeln!(out, "   {}", finding.reason.trim());
            }
        }
    }
    for (title, items) in [
        ("В СВОДКУ", &draft.include),
        ("НЕ В СВОДКУ", &draft.exclude),
    ] {
        let _ = writeln!(out, "\n{title}");
        for item in items {
            let _ = writeln!(out, "- {}: {}", item.subject.trim(), item.reason.trim());
        }
    }
    out
}

/// Store the draft as a memory entity and the dependencies as links on each
/// decision's letter. Returns the draft entity. Safe to repeat: the source ID
/// is derived from the text, and links are rewritten to the latest finding.
pub(crate) fn remember(
    memory: &Arc<MemoryStore>,
    run: &str,
    candidates: &Candidates,
    draft: &Draft,
    text: &str,
) -> Result<EntityId> {
    let source = format!(
        "{DRAFT_NAMESPACE}:{run}:{:x}",
        Sha256::digest(text.as_bytes())
    );
    memory.put_source(&source, text)?;
    let draft_entity = memory.reserve_entity(DRAFT_NAMESPACE, run)?;
    let set = |entity: &EntityId, name: String, slot: Slot| -> Result<()> {
        memory.apply_trusted_slot(
            &source,
            SlotChange::Set {
                entity: entity.clone(),
                name: name.try_into()?,
                slot,
            },
        )?;
        Ok(())
    };
    let text_slot = |s: &str| Slot {
        type_id: "Text".into(),
        value: Value::Text(s.into()),
    };
    let link = |id: &str| Slot {
        type_id: "EntityRef".into(),
        value: Value::EntityRef(EntityId(id.into())),
    };
    set(
        &draft_entity,
        DRAFT_TITLE.into(),
        text_slot(&format!("Черновик утренней сводки {}", candidates.date)),
    )?;
    set(&draft_entity, DRAFT_SLOT.into(), text_slot(text))?;
    let reader = memory.reader();
    let letters: BTreeMap<_, _> = candidates
        .decisions
        .iter()
        .filter_map(|d| Some((d.id.as_str(), d.letter.as_deref()?)))
        .collect();
    for (i, letter) in candidates
        .decisions
        .iter()
        .filter_map(|d| d.letter.as_deref())
        .enumerate()
    {
        set(
            &draft_entity,
            format!("{DRAFT_DECISION}{}", i + 1),
            link(letter),
        )?;
    }
    for finding in &draft.decisions {
        let Some(letter) = letters.get(finding.id.as_str()) else {
            continue;
        };
        let entity = EntityId((*letter).into());
        let mut keep = HashSet::new();
        for (i, outcome) in finding.outcomes.iter().enumerate() {
            let name = format!("{MOVES}{}", i + 1);
            set(&entity, name.clone(), link(outcome.entity.trim()))?;
            set(
                &entity,
                format!("{name}.text"),
                text_slot(outcome.text.trim()),
            )?;
            keep.insert(name.clone());
            keep.insert(format!("{name}.text"));
        }
        for (i, other) in finding
            .waits_for
            .iter()
            .filter_map(|w| letters.get(w.as_str()))
            .enumerate()
        {
            let name = format!("{WAITS}{}", i + 1);
            set(&entity, name.clone(), link(other))?;
            keep.insert(name);
        }
        // An earlier morning's finding that no longer holds is removed.
        if let Some(current) = reader.slot_entity(&entity)? {
            for (name, entry) in current.slots {
                let name: String = name.into();
                if (name.starts_with(MOVES) || name.starts_with(WAITS)) && !keep.contains(&name) {
                    memory.apply_trusted_slot(
                        &source,
                        SlotChange::Remove {
                            entity: current.id.clone(),
                            name: SlotName::try_from(name)?,
                            type_id: entry.slot.type_id,
                        },
                    )?;
                }
            }
        }
    }
    Ok(draft_entity)
}

/// What an earlier morning recorded on a decision's letter.
pub(crate) fn known(
    reader: &MemoryReader,
    letter: &EntityId,
) -> Result<(Vec<Outcome>, Vec<String>)> {
    let Some(entity) = reader.slot_entity(letter)? else {
        return Ok((vec![], vec![]));
    };
    let mut outcomes = BTreeMap::new();
    let mut waits = BTreeMap::new();
    for (name, entry) in &entity.slots {
        let name = name.as_str();
        let index = |rest: &str| rest.parse::<u32>().ok();
        if let Some(rest) = name.strip_prefix(MOVES) {
            if let Some(i) = rest.strip_suffix(".text").and_then(index)
                && let Value::Text(text) = &entry.slot.value
            {
                outcomes.entry(i).or_insert((None, None)).0 = Some(text.clone());
            } else if let Some(i) = index(rest)
                && let Value::EntityRef(target) = &entry.slot.value
            {
                outcomes.entry(i).or_insert((None, None)).1 = Some(target.0.clone());
            }
        } else if let Some(i) = name.strip_prefix(WAITS).and_then(index)
            && let Value::EntityRef(target) = &entry.slot.value
        {
            waits.insert(i, target.0.clone());
        }
    }
    Ok((
        outcomes
            .into_values()
            .filter_map(|(text, entity)| {
                Some(Outcome {
                    text: text?,
                    entity: entity?,
                })
            })
            .collect(),
        waits.into_values().collect(),
    ))
}

/// Findings stored next to one morning's summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub draft: Draft,
    pub ranks: Vec<Rank>,
    /// The draft's memory entity.
    pub entity: String,
}

impl Stored {
    pub(crate) fn order(&self) -> Vec<String> {
        self.ranks.iter().map(|r| r.id.clone()).collect()
    }
}

/// A model without tools, as one research turn. For test and offline models
/// only; a live model is given as a [`ModelStep`] and reads memory itself.
pub(crate) struct ThinkStep(pub(crate) Arc<dyn Think>);

impl ModelStep for ThinkStep {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        _: &'a [ToolTurn],
        _: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            self.0
                .think_metered(request.clone())
                .await
                .map(|m| Step::Final(m.value))
                .map_err(|_| ThinkError::Configuration("morning research model failed"))
        })
    }
}

/// The stub's draft: the facts as they are, nothing found beyond them.
pub(crate) fn stub_draft(candidates: &Candidates) -> Draft {
    Draft {
        picture: format!(
            "{} решений ждут ответа, {} задач открыто.",
            candidates.decisions.len(),
            candidates.tasks.len()
        ),
        decisions: candidates
            .decisions
            .iter()
            .map(|d: &DecisionCandidate| Finding {
                id: d.id.clone(),
                outcomes: d.known_outcomes.clone(),
                waits_for: vec![],
                reason: String::new(),
                card: None,
            })
            .collect(),
        include: vec![],
        exclude: vec![],
    }
}

pub(crate) fn stub(request: &ThinkRequest) -> ContractFuture<'_, Value> {
    Box::pin(async move { Ok(stub_draft(&Candidates::decode(&request.inputs)?).encode()) })
}

#[cfg(test)]
mod tests;
