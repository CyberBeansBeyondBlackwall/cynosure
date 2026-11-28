use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
};

use cynosure_base_types::{ComponentCatalog, ComponentError};
use cynosure_contract::types::{
    Bindings, ComponentDescription, ComponentName, EntityId, Type, Value,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, EventId, MemoryReader, MemoryStore, Result, SlotEventKind, projection};

const TAG: &str = "memory.Tag";
pub(crate) const MARKS: &str = "memory.TagMarks";
const MATCH: &str = "memory.UncertainMatch";
const PHANTOM: &str = "phantom";
const APPROVED: &str = "approved";
const REJECTED: &str = "rejected";
const PENDING: &str = "pending";
const SAME: &str = "same";
const DISTINCT: &str = "distinct";

fn states(names: &[&str]) -> Type {
    Type::Sum(names.iter().map(|name| ((*name).into(), None)).collect())
}

fn definitions() -> [ComponentDescription; 3] {
    [
        (
            TAG,
            vec![
                ("label", Type::Text),
                ("status", states(&[PHANTOM, APPROVED, REJECTED])),
            ],
        ),
        (MARKS, vec![("tags", Type::List(Box::new(Type::EntityRef)))]),
        (
            MATCH,
            vec![
                ("from", Type::EntityRef),
                ("into", Type::EntityRef),
                ("status", states(&[PENDING, SAME, DISTINCT])),
            ],
        ),
    ]
    .map(|(name, fields)| ComponentDescription {
        name: name.into(),
        fields: fields
            .into_iter()
            .map(|(name, kind)| (name.into(), kind))
            .collect(),
    })
}

/// Opt into the structure components before opening a new database. This
/// adds schemas, not predefined tags. Do not include them in the flow allowlist.
pub fn register_structure_components(
    catalog: &mut ComponentCatalog,
) -> std::result::Result<(), ComponentError> {
    let mut extended = catalog.clone();
    for definition in definitions() {
        extended.register(definition)?;
    }
    *catalog = extended;
    Ok(())
}

pub(crate) fn check_setup(
    catalog: &ComponentCatalog,
    flow: &BTreeSet<ComponentName>,
) -> Result<bool> {
    let defs = definitions();
    let actual = defs.each_ref().map(|d| catalog.description(&d.name).ok());
    if actual.iter().all(Option::is_none) {
        return Ok(false);
    }
    if !defs
        .iter()
        .zip(actual)
        .all(|(expected, actual)| Some(expected) == actual && !flow.contains(&expected.name))
    {
        return Err(Error::Invalid(
            "structure schemas must be registered together and cannot be flow-writable",
        ));
    }
    Ok(true)
}

/// Agent-facing write capability. It can propose but cannot curate structure.
#[derive(Clone)]
pub struct ProposalWriter(Arc<MemoryStore>);

/// Keep this capability in the host's authenticated user-decision handler.
/// The host, not SQLite or the model, authenticates users and authorizes calls.
#[derive(Clone)]
pub struct Curator(Arc<MemoryStore>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceKind {
    ApproveTag,
    RejectTag,
    MergeSynonym,
    ConfirmMatch,
    KeepSeparate,
}

#[derive(Clone, Debug)]
pub struct CurationChoice {
    origin: Weak<MemoryStore>,
    kind: ChoiceKind,
    question: Revision,
    endpoints: Option<(Revision, Revision)>,
}

impl CurationChoice {
    pub fn kind(&self) -> ChoiceKind {
        self.kind
    }
    pub fn question(&self) -> &EntityId {
        &self.question.id
    }
    /// Source and destination for synonym and match choices.
    pub fn endpoints(&self) -> Option<(&EntityId, &EntityId)> {
        self.endpoints
            .as_ref()
            .map(|(from, into)| (&from.id, &into.id))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionKind {
    PhantomTag { label: String },
    UncertainMatch { from: EntityId, into: EntityId },
}

#[derive(Clone, Debug)]
pub enum QuestionAnswer {
    Accepted,
    Rejected,
    SynonymMerge(EventId),
}

#[derive(Clone, Debug)]
pub struct OpenQuestion {
    pub id: EntityId,
    /// Proposal event (and exclusive pagination cursor).
    pub event: EventId,
    /// Immutable source ID; retrieve the evidence with MemoryReader::source.
    pub evidence: String,
    pub kind: QuestionKind,
    pub choices: [CurationChoice; 2],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Revision {
    id: EntityId,
    event: EventId,
}

impl MemoryStore {
    pub fn proposal_writer(self: &Arc<Self>) -> Result<ProposalWriter> {
        self.require_structure()?;
        Ok(ProposalWriter(self.clone()))
    }

    pub fn curator(self: &Arc<Self>) -> Result<Curator> {
        self.require_structure()?;
        Ok(Curator(self.clone()))
    }

    fn require_structure(&self) -> Result<()> {
        if !self.structure_enabled {
            return Err(Error::Invalid(
                "structure components are not enabled for this database",
            ));
        }
        Ok(())
    }
}

fn propose_tag(
    store: &MemoryStore,
    db: &Connection,
    source: &str,
    id: &EntityId,
    label: &str,
) -> Result<EventId> {
    let label = label.trim();
    if label.is_empty() {
        return Err(Error::Invalid("empty tag label"));
    }
    require_new(db, id)?;
    set_structure(
        store,
        db,
        source,
        id,
        TAG,
        PHANTOM,
        [("label", Value::Text(label.into()))],
    )
}

fn associate(
    store: &MemoryStore,
    db: &Connection,
    source: &str,
    entity: &EntityId,
    tag: &EntityId,
) -> Result<EventId> {
    ordinary(db, entity)?;
    let root = projection::require_entity(db, tag)?;
    let Some((_, data)) = component(db, &root, TAG)? else {
        return Err(Error::Invalid("association target is not a tag"));
    };
    if status(&data)? == REJECTED {
        return Err(Error::Invalid("cannot associate a rejected tag"));
    }
    store.append(
        db,
        source,
        &SlotEventKind::AddTag {
            entity: entity.clone(),
            tag: tag.clone(),
        },
        None,
    )
}

pub(crate) fn mark_chat_tag(
    store: &MemoryStore,
    db: &Connection,
    source: &str,
    entity: &EntityId,
    label: &str,
) -> Result<()> {
    store.require_structure()?;
    let mut stmt = db.prepare(
        "SELECT entity, json_extract(data, '$.data.label.data'), json_extract(data, '$.data.status.data.variant')
        FROM memory_slot WHERE type_id = ?1",
    )?;
    let known = stmt.query_map([TAG], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut matches = Vec::new();
    for row in known {
        let (id, stored, state) = row?;
        if stored.to_lowercase() == label.to_lowercase() {
            matches.push((EntityId(id), state));
        }
    }
    let tag = match matches.as_slice() {
        [] => {
            let id = store.reserve_entity_on(db, "chat-tag", &format!("{source}/{label}"))?;
            propose_tag(store, db, source, &id, label)?;
            id
        }
        [(id, state)] if state != REJECTED => id.clone(),
        [_] => return Err(Error::Invalid("cannot associate a rejected tag")),
        _ => return Err(Error::Invalid("ambiguous tag label")),
    };
    if let Some((_, tags)) = marks(db, entity)? {
        for id in tags {
            if projection::canonical(db, &id)?.as_ref() == Some(&tag) {
                return Ok(());
            }
        }
    }
    associate(store, db, source, entity, &tag)?;
    Ok(())
}

impl ProposalWriter {
    /// Use a fresh ID assigned by the host, never an existing entity or alias.
    pub fn propose_tag(&self, source: &str, id: &EntityId, label: &str) -> Result<EventId> {
        self.0
            .write_tx(|db| propose_tag(&self.0, db, source, id, label))
    }

    /// Add a mark for an existing, non-rejected tag and ordinary entity. Store
    /// the original tag ID even if it currently resolves to a synonym's root.
    pub fn associate(&self, source: &str, entity: &EntityId, tag: &EntityId) -> Result<EventId> {
        self.0
            .write_tx(|db| associate(&self.0, db, source, entity, tag))
    }

    /// Record a possible match between two ordinary entities. The source
    /// should cite the evidence and the uncertainty, not just the conclusion.
    pub fn propose_match(
        &self,
        source: &str,
        id: &EntityId,
        from: &EntityId,
        into: &EntityId,
    ) -> Result<EventId> {
        self.0.write_tx(|db| {
            require_new(db, id)?;
            if ordinary(db, from)? == ordinary(db, into)? {
                return Err(Error::Invalid("match endpoints already share an identity"));
            }
            set_structure(
                &self.0,
                db,
                source,
                id,
                MATCH,
                PENDING,
                [
                    ("from", Value::EntityRef(from.clone())),
                    ("into", Value::EntityRef(into.clone())),
                ],
            )
        })
    }
}

impl MemoryReader {
    /// Return distinct canonical IDs marked with `tag`, in ID order. Either
    /// a tag's canonical ID or its alias is accepted. An unknown, rejected,
    /// or (with `approved_only`) phantom tag yields no results. `after` is
    /// exclusive. A database without structure schemas also yields no results.
    pub fn find_tagged(
        &self,
        tag: &EntityId,
        approved_only: bool,
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        if !self.0.structure_enabled || limit == 0 {
            return Ok(Vec::new());
        }
        self.0.read_tx(|db| {
            let Some(root) = projection::canonical(db, tag)? else {
                return Ok(Vec::new());
            };
            let Some((_, data)) = component(db, &root, TAG)? else {
                return Ok(Vec::new());
            };
            let state = status(&data)?;
            if state == REJECTED || (approved_only && state != APPROVED) {
                return Ok(Vec::new());
            }
            let mut stmt = db.prepare(
                "SELECT DISTINCT c.entity FROM memory_entity t
                CROSS JOIN memory_link l ON l.target = t.id
                JOIN memory_slot c ON c.rowid = l.component
                WHERE t.canonical = ?1 AND c.type_id = ?2 AND l.field = 'tags' AND c.entity > ?3
                ORDER BY c.entity LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                params![root.0, MARKS, after.map_or("", |id| &id.0), limit],
                |row| row.get(0).map(EntityId),
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn question_answer(&self, proposal: EventId) -> Result<Option<QuestionAnswer>> {
        self.0.read_tx(|db| {
            let mut stmt = db.prepare("SELECT e.seq, target.entity, e.change FROM memory_event_entity target JOIN memory_event_entity related ON related.entity=target.entity JOIN memory_event e ON e.seq=related.seq WHERE target.seq=?1 AND related.seq>?1 AND NOT EXISTS (SELECT 1 FROM memory_event undo WHERE undo.undo_of=e.seq) ORDER BY related.seq")?;
            let rows = stmt.query_map([proposal], |r| Ok((r.get::<_, EventId>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
            for row in rows {
                let (event, entity, change) = row?;
                match serde_json::from_str::<SlotEventKind>(&change)? {
                    SlotEventKind::Set {slot, ..} if matches!(slot.type_id.0.as_str(), TAG | MATCH) => {
                        let data = structure_data(&serde_json::to_string(&slot.value)?)?;
                        match status(&data)? {
                            APPROVED | SAME => return Ok(Some(QuestionAnswer::Accepted)),
                            REJECTED | DISTINCT => return Ok(Some(QuestionAnswer::Rejected)),
                            _ => (),
                        }
                    }
                    SlotEventKind::MergeTag {from, ..} if from.0 == entity => return Ok(Some(QuestionAnswer::SynonymMerge(event))),
                    _ => (),
                }
            }
            Ok(None)
        })
    }

    /// List unresolved proposals in proposal-event order. Choices capture the
    /// identities and revisions shown in this snapshot, not just entity IDs.
    pub fn open_questions(&self, after: EventId, limit: u32) -> Result<Vec<OpenQuestion>> {
        if !self.0.structure_enabled || limit == 0 {
            return Ok(Vec::new());
        }
        self.0.read_tx(|db| {
            let mut stmt = db.prepare(
                "SELECT c.entity, c.type_id, c.data, c.seq, e.source FROM memory_slot c
                JOIN memory_event e ON e.seq = c.seq
                WHERE c.seq > ?1 AND (c.type_id = ?2 OR c.type_id = ?3) ORDER BY c.seq",
            )?;
            let mut rows = stmt.query(params![after, TAG, MATCH])?;
            let mut output = Vec::new();
            while output.len() < limit as usize {
                let Some(row) = rows.next()? else {
                    break;
                };
                let id = EntityId(row.get(0)?);
                let component: String = row.get(1)?;
                let data: Bindings = structure_data(&row.get::<_, String>(2)?)?;
                let (kind, kinds, endpoints) = match (component.as_str(), status(&data)?) {
                    (TAG, PHANTOM) => {
                        let Some(Value::Text(label)) = data.get("label") else {
                            return Err(invalid_data());
                        };
                        (
                            QuestionKind::PhantomTag {
                                label: label.clone(),
                            },
                            [ChoiceKind::ApproveTag, ChoiceKind::RejectTag],
                            None,
                        )
                    }
                    (MATCH, PENDING) => {
                        let (from, into) = match_endpoints(db, &data)?;
                        if from.id == into.id {
                            continue;
                        }
                        let kind = QuestionKind::UncertainMatch {
                            from: from.id.clone(),
                            into: into.id.clone(),
                        };
                        (
                            kind,
                            [ChoiceKind::ConfirmMatch, ChoiceKind::KeepSeparate],
                            Some((from, into)),
                        )
                    }
                    _ => continue,
                };
                let revision = revision(db, &id)?;
                output.push(OpenQuestion {
                    id,
                    event: row.get(3)?,
                    evidence: row.get(4)?,
                    kind,
                    choices: kinds.map(|kind| CurationChoice {
                        origin: Arc::downgrade(&self.0),
                        kind,
                        question: revision.clone(),
                        endpoints: endpoints.clone(),
                    }),
                });
            }
            Ok(output)
        })
    }

    /// Make a merge choice targeting a selected approved tag. Use a choice
    /// from the displayed phantom question so target selection cannot refresh
    /// a stale source silently. Show the returned endpoints before confirmation.
    pub fn synonym_choice(
        &self,
        phantom: &CurationChoice,
        into: &EntityId,
    ) -> Result<CurationChoice> {
        if phantom.kind != ChoiceKind::ApproveTag
            || !Weak::ptr_eq(&phantom.origin, &Arc::downgrade(&self.0))
        {
            return Err(Error::Invalid(
                "expected a phantom tag choice from this store",
            ));
        }
        self.0.read_tx(|db| {
            require_revision(db, &phantom.question)?;
            let into = revision(db, into)?;
            require_status(db, &into.id, TAG, APPROVED)?;
            Ok(CurationChoice {
                origin: phantom.origin.clone(),
                kind: ChoiceKind::MergeSynonym,
                question: phantom.question.clone(),
                endpoints: Some((phantom.question.clone(), into)),
            })
        })
    }
}

impl Curator {
    /// Apply exactly the choice shown to the authenticated user. Use an
    /// immutable source recording the user's decision. A stale choice fails
    /// without appending an event; request a new snapshot before retrying.
    pub fn decide(&self, source: &str, choice: &CurationChoice) -> Result<EventId> {
        if !Weak::ptr_eq(&choice.origin, &Arc::downgrade(&self.0)) {
            return Err(Error::Invalid(
                "curation choice belongs to another store handle",
            ));
        }
        self.0.write_tx(|db| {
            require_revision(db, &choice.question)?;
            let id = &choice.question.id;
            match choice.kind {
                ChoiceKind::ApproveTag | ChoiceKind::RejectTag => {
                    let data = require_status(db, id, TAG, PHANTOM)?;
                    let next = if choice.kind == ChoiceKind::ApproveTag {
                        APPROVED
                    } else {
                        REJECTED
                    };
                    set_structure(&self.0, db, source, id, TAG, next, data)
                }
                ChoiceKind::MergeSynonym => {
                    let (_, into) = choice.endpoints.as_ref().ok_or_else(invalid_data)?;
                    require_revision(db, into)?;
                    require_status(db, id, TAG, PHANTOM)?;
                    require_status(db, &into.id, TAG, APPROVED)?;
                    self.0.append(
                        db,
                        source,
                        &SlotEventKind::MergeTag {
                            from: id.clone(),
                            into: into.id.clone(),
                        },
                        None,
                    )
                }
                ChoiceKind::ConfirmMatch | ChoiceKind::KeepSeparate => {
                    let data = require_status(db, id, MATCH, PENDING)?;
                    let (from, into) = match_endpoints(db, &data)?;
                    if from.id == into.id
                        || choice.endpoints.as_ref() != Some(&(from.clone(), into.clone()))
                    {
                        return Err(stale());
                    }
                    let next = if choice.kind == ChoiceKind::ConfirmMatch {
                        // Keep recorded endpoints raw, so replay uses the same
                        // addressed entities even if older merges are undone.
                        self.0.append(
                            db,
                            source,
                            &SlotEventKind::Merge {
                                from: reference(&data, "from")?.clone(),
                                into: reference(&data, "into")?.clone(),
                            },
                            None,
                        )?;
                        SAME
                    } else {
                        DISTINCT
                    };
                    set_structure(&self.0, db, source, id, MATCH, next, data)
                }
            }
        })
    }

    /// Undo the specific synonym merge, never a merge selected by current ID.
    pub fn undo_tag_merge(&self, source: &str, merge: EventId) -> Result<EventId> {
        self.0.write_tx(|db| {
            if !is_tag_merge(db, merge)? {
                return Err(Error::Invalid("not a tag merge event"));
            }
            self.0
                .append(db, source, &SlotEventKind::UndoMerge { merge }, None)
        })
    }
}

fn require_new(db: &Connection, id: &EntityId) -> Result<()> {
    if !crate::write::is_reserved(db, id)? {
        return Err(Error::Invalid("proposal requires a reserved entity"));
    }
    if projection::canonical(db, id)?.is_some() {
        return Err(Error::Invalid("proposal requires a fresh entity ID"));
    }
    Ok(())
}

fn ordinary(db: &Connection, id: &EntityId) -> Result<EntityId> {
    let root = projection::require_entity(db, id)?;
    check_not_structural(db, &root)?;
    Ok(root)
}

fn check_not_structural(db: &Connection, id: &EntityId) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS (SELECT 1 FROM memory_slot WHERE entity = ?1 AND type_id IN (?2, ?3))",
        params![id.0, TAG, MATCH],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Error::Invalid(
            "tag and match identities require the structure API",
        ));
    }
    Ok(())
}

impl MemoryStore {
    pub(crate) fn check_generic(&self, db: &Connection, change: &SlotEventKind) -> Result<()> {
        match change {
            SlotEventKind::Create { .. } => {}
            SlotEventKind::Set {
                entity,
                name,
                slot: cynosure_contract::slot::Slot { type_id, .. },
            }
            | SlotEventKind::Remove {
                entity,
                name,
                type_id,
            } => {
                if reserved(name.as_str()) || reserved(&type_id.0) {
                    return Err(Error::Invalid("use the structure API"));
                }
                if let Some(root) = projection::canonical(db, entity)? {
                    check_not_structural(db, &root)?;
                }
            }
            SlotEventKind::Merge { from, into } => {
                let from = ordinary(db, from)?;
                let into = ordinary(db, into)?;
                if self.structure_enabled && match_requires_curation(db, &from, &into)? {
                    return Err(Error::Invalid("match requires a user decision"));
                }
            }
            SlotEventKind::UndoMerge { merge } => {
                if is_tag_merge(db, *merge)? {
                    return Err(Error::Invalid("use the structure API"));
                }
            }
            SlotEventKind::AddTag { .. } | SlotEventKind::MergeTag { .. } => {
                return Err(Error::Invalid("use the structure API"));
            }
        }
        Ok(())
    }
}

fn match_requires_curation(db: &Connection, from: &EntityId, into: &EntityId) -> Result<bool> {
    // Check both directions and all aliases; changing which ID addresses an
    // endpoint must not bypass a pending or rejected match decision.
    let mut stmt = db.prepare(
        "SELECT c.data FROM memory_entity a
        CROSS JOIN memory_link x ON x.target = a.id
        JOIN memory_slot c ON c.rowid = x.component AND c.type_id = ?3
        JOIN memory_link y ON y.component = c.rowid AND y.field <> x.field
        JOIN memory_entity b ON b.id = y.target
        WHERE a.canonical = ?1 AND b.canonical = ?2",
    )?;
    let mut rows = stmt.query(params![from.0, into.0, MATCH])?;
    while let Some(row) = rows.next()? {
        let data: Bindings = structure_data(&row.get::<_, String>(0)?)?;
        if matches!(status(&data)?, PENDING | DISTINCT) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_tag_merge(db: &Connection, merge: EventId) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT json_extract(e.change, '$.operation') = 'merge_tag'
        FROM memory_merge m JOIN memory_event e ON e.seq = m.seq WHERE m.seq = ?1",
            [merge],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn revision(db: &Connection, entity: &EntityId) -> Result<Revision> {
    let id = projection::require_entity(db, entity)?;
    let event = db.query_row(
        "SELECT max(i.seq) FROM memory_entity e
        CROSS JOIN memory_event_entity i ON i.entity = e.id WHERE e.canonical = ?1",
        [&id.0],
        |r| r.get(0),
    )?;
    Ok(Revision { id, event })
}

fn require_revision(db: &Connection, expected: &Revision) -> Result<()> {
    if &revision(db, &expected.id)? != expected {
        return Err(stale());
    }
    Ok(())
}

fn match_endpoints(db: &Connection, data: &Bindings) -> Result<(Revision, Revision)> {
    Ok((
        revision(db, reference(data, "from")?)?,
        revision(db, reference(data, "into")?)?,
    ))
}

fn require_status(db: &Connection, id: &EntityId, kind: &str, expected: &str) -> Result<Bindings> {
    let (_, data) = component(db, id, kind)?.ok_or_else(stale)?;
    if status(&data)? != expected {
        return Err(stale());
    }
    Ok(data)
}

fn stale() -> Error {
    Error::Invalid("curation choice is stale; refresh the question")
}
fn invalid_data() -> Error {
    Error::Invalid("invalid stored structure component")
}

fn status(data: &Bindings) -> Result<&str> {
    match data.get("status") {
        Some(Value::Sum {
            variant,
            payload: None,
        }) => Ok(variant),
        _ => Err(invalid_data()),
    }
}

fn reference<'a>(data: &'a Bindings, field: &str) -> Result<&'a EntityId> {
    match data.get(field) {
        Some(Value::EntityRef(id)) => Ok(id),
        _ => Err(invalid_data()),
    }
}

fn set_structure(
    store: &MemoryStore,
    db: &Connection,
    source: &str,
    id: &EntityId,
    component: &str,
    state: &str,
    data: impl IntoIterator<Item = (impl Into<String>, Value)>,
) -> Result<EventId> {
    let mut data: Bindings = data
        .into_iter()
        .map(|(key, value)| (key.into(), value))
        .collect();
    data.insert(
        "status".into(),
        Value::Sum {
            variant: state.into(),
            payload: None,
        },
    );
    store.append(
        db,
        source,
        &SlotEventKind::record(id.clone(), component, data)?,
        None,
    )
}

fn component(
    db: &Connection,
    id: &EntityId,
    component: &str,
) -> Result<Option<(EventId, Bindings)>> {
    let row: Option<(EventId, String)> = db
        .query_row(
            "SELECT seq, data FROM memory_slot WHERE entity = ?1 AND type_id = ?2",
            params![id.0, component],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(seq, data)| Ok((seq, structure_data(&data)?)))
        .transpose()
}

pub(crate) fn marks(db: &Connection, id: &EntityId) -> Result<Option<(EventId, Vec<EntityId>)>> {
    let Some((seq, mut data)) = component(db, id, MARKS)? else {
        return Ok(None);
    };
    let Some(Value::List(tags)) = data.remove("tags") else {
        return Err(invalid_data());
    };
    let tags = tags
        .into_iter()
        .map(|tag| match tag {
            Value::EntityRef(id) => Ok(id),
            _ => Err(invalid_data()),
        })
        .collect::<Result<_>>()?;
    Ok(Some((seq, tags)))
}

pub(crate) fn mark_data(mut tags: Vec<EntityId>) -> Bindings {
    tags.sort_unstable();
    tags.dedup();
    [(
        "tags".into(),
        Value::List(tags.into_iter().map(Value::EntityRef).collect()),
    )]
    .into()
}

pub(crate) fn merge_marks(db: &Connection, from: &EntityId, into: &EntityId) -> Result<()> {
    if let Some((a, mut source)) = marks(db, from)?
        && let Some((b, dest)) = marks(db, into)?
    {
        source.extend(dest);
        projection::set(
            db,
            a.max(b),
            into,
            &MARKS.try_into().expect("structure name"),
            &cynosure_contract::slot::Slot {
                type_id: MARKS.into(),
                value: Value::Record(mark_data(source)),
            },
        )?;
    }
    Ok(())
}

impl CurationChoice {
    /// Opaque presentation key, not authorization. Re-read a choice from the
    /// selected user's store and compare this key before applying it.
    pub fn presentation_key(&self) -> String {
        let endpoints = self
            .endpoints
            .as_ref()
            .map(|(from, into)| ((&from.id, from.event), (&into.id, into.event)));
        serde_json::json!([
            format!("{:?}", self.kind),
            &self.question.id,
            self.question.event,
            endpoints
        ])
        .to_string()
    }
}

impl MemoryReader {
    /// Approved canonical tags and their labels in ID order.
    pub fn approved_tags(
        &self,
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<(EntityId, String)>> {
        self.list_tags(APPROVED, after, limit)
    }

    pub fn phantom_tags(
        &self,
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<(EntityId, String)>> {
        self.list_tags(PHANTOM, after, limit)
    }

    fn list_tags(
        &self,
        status: &str,
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<(EntityId, String)>> {
        if !self.0.structure_enabled {
            return Ok(Vec::new());
        }
        self.0.read_tx(|db| {
            let mut stmt = db.prepare(
                "SELECT entity, json_extract(data, '$.data.label.data')
                FROM memory_slot WHERE type_id = ?1 AND entity > ?2
                AND json_extract(data, '$.data.status.data.variant') = ?3 ORDER BY entity LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                params![TAG, after.map_or("", |id| &id.0), status, limit],
                |row| Ok((EntityId(row.get(0)?), row.get(1)?)),
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Browse canonical entities by current component/source text and optional
    /// approved tag. Apply both filters before pagination in one snapshot.
    pub fn browse_entities(
        &self,
        text: &str,
        tag: Option<&EntityId>,
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        self.0.read_tx(|db| {
            let root = if let Some(tag) = tag {
                let Some(root) = projection::canonical(db, tag)? else {
                    return Ok(Vec::new());
                };
                let Some((_, data)) = component(db, &root, TAG)? else {
                    return Ok(Vec::new());
                };
                if status(&data)? != APPROVED {
                    return Ok(Vec::new());
                }
                Some(root.0)
            } else {
                None
            };
            let text = text.trim();
            let phrase = format!("\"{}\"", text.replace('"', "\"\""));
            let mut stmt = db.prepare(
                "SELECT e.id FROM memory_entity e
                WHERE e.id > ?1 AND e.id = e.canonical
                AND (?2 IS NULL OR e.id IN (
                    SELECT c.entity FROM memory_link l
                    JOIN memory_entity t ON t.id = l.target
                    JOIN memory_slot c ON c.rowid = l.component
                    WHERE t.canonical = ?2 AND c.type_id = ?3 AND l.field = 'tags'))
                AND (?4 OR e.id IN (
                    SELECT c.entity FROM memory_slot_fts f
                    JOIN memory_slot c ON c.rowid = f.rowid WHERE memory_slot_fts MATCH ?5
                    UNION SELECT c.entity FROM memory_source_fts f
                    JOIN memory_source s ON s.rowid = f.rowid
                    JOIN memory_event m ON m.source = s.id
                    JOIN memory_slot c ON c.seq = m.seq WHERE memory_source_fts MATCH ?5))
                ORDER BY e.id LIMIT ?6",
            )?;
            let rows = stmt.query_map(
                params![
                    after.map_or("", |id| &id.0),
                    root,
                    MARKS,
                    text.is_empty(),
                    phrase,
                    limit
                ],
                |row| row.get(0).map(EntityId),
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

fn reserved(s: &str) -> bool {
    matches!(s, TAG | MARKS | MATCH)
}

fn structure_data(raw: &str) -> Result<Bindings> {
    match serde_json::from_str(raw)? {
        Value::Record(data) => Ok(data),
        _ => Err(invalid_data()),
    }
}
