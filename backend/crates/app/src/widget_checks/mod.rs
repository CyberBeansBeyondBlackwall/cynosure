//! Static checks of what the agent puts into widgets. Like the workflow
//! checker, each check is a pure function over typed fields plus an entity
//! lookup; failures come back as diagnostics with a JSON pointer and an
//! optional hint, for the agent to fix. They are never shown to the user.
pub mod prompt;

use std::collections::{BTreeSet, HashSet};

use cynosure_contract::{
    chat::{ChatBody, ChatDraft, ChatEntityId, ChatText, DecisionPage, DecisionReceipt, TextPart},
    types::EntityId,
    widget::{DayGrouping, ProfileFocus, WidgetCode, WidgetDiagnostic},
};
use cynosure_memory_store::MemoryReader;
use uuid::Uuid;

use crate::{
    Result,
    assistant_work::AssistantWork,
    todo::{Candidate, Selection, TodoContent, TodoRow, TodoView},
};

/// Day groups beyond this are noise in the legend.
pub const MAX_DAY_GROUPS: usize = 4;
/// Profile focus bounds; the rest stays under «Подробнее».
pub const FOCUS: std::ops::RangeInclusive<usize> = 1..=3;

/// Resolves entity references. A lookup failure is an operational error,
/// not evidence that the entity is missing.
pub trait Entities {
    fn exists(&self, id: Uuid) -> Result<bool>;
}

impl Entities for MemoryReader {
    fn exists(&self, id: Uuid) -> Result<bool> {
        Ok(self.slot_entity(&EntityId(id.to_string()))?.is_some())
    }
}

/// Diagnostics returned to the agent as one error, for producers that reject
/// a filling instead of publishing it.
#[derive(Debug)]
pub struct WidgetCheckError(pub Vec<WidgetDiagnostic>);

impl std::fmt::Display for WidgetCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("widget check failed")?;
        for item in &self.0 {
            write!(f, "\n{item}")?;
        }
        Ok(())
    }
}
impl std::error::Error for WidgetCheckError {}

/// Wrap non-empty diagnostics as an error for the agent.
pub fn into_result(diagnostics: Vec<WidgetDiagnostic>) -> Result<()> {
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(Box::new(WidgetCheckError(diagnostics)))
    }
}

fn join(base: &str, segment: impl std::fmt::Display) -> String {
    let segment = segment.to_string().replace('~', "~0").replace('/', "~1");
    format!("{base}/{segment}")
}

struct Checker<'a, E: ?Sized> {
    entities: &'a E,
    out: Vec<WidgetDiagnostic>,
}

impl<'a, E: Entities + ?Sized> Checker<'a, E> {
    fn new(entities: &'a E) -> Self {
        Self {
            entities,
            out: vec![],
        }
    }

    fn push(&mut self, code: WidgetCode, pointer: String, message: &str, hint: Option<&str>) {
        self.out.push(WidgetDiagnostic {
            code,
            pointer,
            message: message.into(),
            hint: hint.map(Into::into),
        });
    }

    fn entity(&mut self, pointer: String, id: Option<Uuid>) -> Result<()> {
        let found = match id {
            Some(id) => self.entities.exists(id)?,
            None => false,
        };
        if !found {
            self.push(
                WidgetCode::UnknownEntity,
                pointer,
                "The referenced entity is not in the user's memory.",
                Some("Link an existing entity by its memory ID; create a new person as an entity with at least an email first. Never invent an ID or use a name as one."),
            );
        }
        Ok(())
    }

    fn entity_str(&mut self, pointer: String, id: &str) -> Result<()> {
        self.entity(pointer, Uuid::parse_str(id).ok())
    }

    fn plain(&mut self, pointer: String, text: &str) {
        if markup(text) {
            self.push(
                WidgetCode::Markup,
                pointer,
                "The field contains markup.",
                Some("Write plain text. Put links in the typed entity fields; the widget renders them."),
            );
        }
    }

    fn text(&mut self, pointer: &str, text: &ChatText) -> Result<()> {
        for (i, part) in text.iter().enumerate() {
            let at = join(pointer, i);
            match part {
                TextPart::Text { text } => self.plain(join(&at, "text"), text),
                TextPart::Entity { id, label } => {
                    self.entity(join(&at, "id"), Some(id.0))?;
                    self.plain(join(&at, "label"), label);
                }
            }
        }
        Ok(())
    }

    fn object(&mut self, pointer: String, text: &str) {
        if !has_object(text) {
            self.push(
                WidgetCode::MissingObject,
                pointer,
                "The action has no object.",
                Some("Name the action and what it applies to: «Спросил Морозова», «Морозову не пишу», «Оффер согласован»."),
            );
        }
    }

    fn heading(&mut self, pointer: String, text: &str) {
        if text.contains(['?', '？', '¿', '⁇', '⁈', '⁉', '‽']) {
            self.push(
                WidgetCode::QuestionHeading,
                pointer,
                "A report row heading is a question.",
                Some("Use a noun topic, e.g. «Перенос встречи по e-commerce». Questions belong only in decisions."),
            );
        }
    }

    /// A caption or subline must add a fact that is not already visible.
    fn caption(&mut self, pointer: &str, caption: &ChatText, visible: &[&str]) -> Result<()> {
        self.text(pointer, caption)?;
        let shown = flat(caption);
        if visible.iter().any(|target| repeats(&shown, target)) {
            self.push(
                WidgetCode::RepeatedCaption,
                pointer.into(),
                "The caption repeats the heading or the message text.",
                Some("Omit the caption, or keep only a fact that is missing from the text and changes the decision, e.g. «маржа останется 18%»."),
            );
        }
        if shown.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
            self.push(
                WidgetCode::MultilineCaption,
                pointer.into(),
                "The caption spans more than one line.",
                Some("Keep the caption to one short line on a phone."),
            );
        }
        Ok(())
    }

    fn draft(&mut self, pointer: &str, draft: &ChatDraft, question: &str) -> Result<()> {
        self.caption(
            &join(pointer, "caption"),
            &draft.caption,
            &[question, &draft.text],
        )
    }

    fn decision(&mut self, pointer: &str, page: &DecisionPage) -> Result<()> {
        let card = join(pointer, "card");
        let question = flat(&page.card.question);
        self.text(&join(&card, "question"), &page.card.question)?;
        let text = page.card.draft.as_ref().map_or("", |d| d.text.as_str());
        if let Some(extra) = &page.card.extra {
            self.caption(&join(&card, "extra"), extra, &[&question, text])?;
        }
        if let Some(draft) = &page.card.draft {
            self.draft(&join(&card, "draft"), draft, &question)?;
        }
        if let Some(
            DecisionReceipt::Completed { action, .. } | DecisionReceipt::Failed { action },
        ) = &page.receipt
        {
            let at = join(&join(pointer, "receipt"), "action");
            self.plain(at.clone(), action);
            self.object(at, action);
        }
        Ok(())
    }

    fn task_links(&mut self, pointer: String, links: usize, allowed: usize) {
        if links > allowed {
            self.push(
                WidgetCode::TaskLinks,
                pointer,
                "The task row has more than one link.",
                Some("The whole task text opens the task; keep at most one entity link and move people and meetings into the task. Only a mail task links both the person and the subject."),
            );
        }
    }

    fn todo_row(&mut self, pointer: &str, row: &TodoRow) -> Result<()> {
        let why = join(pointer, "why");
        self.plain(why.clone(), &row.why);
        let content = join(pointer, "content");
        match &row.content {
            TodoContent::Action { title, entity } => {
                let at = join(&content, "title");
                self.plain(at.clone(), title);
                self.object(at.clone(), title);
                if let Some(id) = entity {
                    self.entity_str(join(&content, "entity"), id)?;
                }
                let extra = urls(title) + urls(&row.why);
                let at = if urls(title) > 0 { at } else { why };
                self.task_links(at, usize::from(entity.is_some()) + extra, 1);
            }
            TodoContent::Mail { person, .. } => {
                if let Some(id) = person {
                    self.entity_str(join(&content, "person"), id)?;
                }
                self.task_links(why, 2 + urls(&row.why), 2);
            }
        }
        Ok(())
    }
}

/// A decision page as shown in a carousel; `pointer` is its root.
pub fn decision(entities: &dyn Entities, page: &DecisionPage) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    checker.decision("", page)?;
    Ok(checker.out)
}

/// Decisions and «Сделано без вас» rows of a morning or decisions message.
pub fn message(entities: &dyn Entities, body: &ChatBody) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    for (i, page) in body.pages().iter().enumerate() {
        checker.decision(&join("/pages", i), page)?;
    }
    if let ChatBody::Morning { done, .. } = body {
        for (i, row) in done.iter().enumerate() {
            let at = join("/done", i);
            let action = join(&at, "action");
            checker.text(&action, &row.action)?;
            checker.object(action, &flat(&row.action));
            checker.text(&join(&at, "reason"), &row.reason)?;
        }
    }
    Ok(checker.out)
}

/// Task candidates as the agent submits them to [`crate::UserHost::admit_todos`].
pub fn todo_candidates(
    entities: &dyn Entities,
    candidates: &[Candidate],
) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    for (i, candidate) in candidates.iter().enumerate() {
        let at = join("", i);
        let why = join(&at, "why");
        checker.plain(why.clone(), &candidate.why);
        match &candidate.selection {
            Selection::HandsOnly { title, entity, .. } => {
                let title_at = join(&at, "title");
                checker.plain(title_at.clone(), title);
                checker.object(title_at.clone(), title);
                if let Some(id) = entity {
                    checker.entity_str(join(&at, "entity"), id)?;
                }
                let links = usize::from(entity.is_some()) + urls(title) + urls(&candidate.why);
                let at = if urls(title) > 0 { title_at } else { why };
                checker.task_links(at, links, 1);
            }
            Selection::Reply { person } => {
                if let Some(id) = person {
                    checker.entity_str(join(&at, "person"), id)?;
                }
                checker.task_links(why, 2 + urls(&candidate.why), 2);
            }
        }
    }
    Ok(checker.out)
}

/// The «Задачи» widget as served.
pub fn todos(entities: &dyn Entities, view: &TodoView) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    for (name, rows) in [
        ("mail", &view.mail),
        ("actions", &view.actions),
        ("monday", &view.monday),
        ("waiting", &view.waiting),
    ] {
        for (i, row) in rows.iter().enumerate() {
            checker.todo_row(&join(&join("", name), i), row)?;
        }
    }
    Ok(checker.out)
}

/// «Работа ассистента»: report rows, statuses and the plan.
pub fn assistant_work(
    entities: &dyn Entities,
    report: &AssistantWork,
) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    for (name, rows) in [("mail", &report.mail), ("other", &report.other)] {
        for (i, row) in rows.iter().enumerate() {
            let at = join(&join("", name), i);
            let action = join(&at, "action");
            checker.text(&action, &row.action)?;
            checker.object(action, &flat(&row.action));
            checker.text(&join(&at, "note"), &row.note)?;
            if let Some(mail) = &row.mail {
                let mail_at = join(&at, "mail");
                checker.heading(join(&mail_at, "subject"), &mail.subject);
                checker.entity_str(join(&join(&mail_at, "person"), "id"), &mail.person.id)?;
            }
        }
    }
    for (i, row) in report.statuses.iter().enumerate() {
        let at = join("/statuses", i);
        let action = join(&at, "action");
        checker.text(&action, &row.action)?;
        checker.object(action, &flat(&row.action));
        checker.entity_str(join(&join(&at, "person"), "id"), &row.person.id)?;
    }
    for (i, run) in report.plan.iter().enumerate() {
        let at = join("/plan", i);
        for (field, text) in [("label", &run.label), ("done_label", &run.done_label)] {
            checker.plain(join(&at, field), text);
            checker.object(join(&at, field), text);
        }
    }
    Ok(checker.out)
}

/// The agent's selection for a profile sheet.
pub fn profile(entities: &dyn Entities, focus: &ProfileFocus) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    checker.entity("/entity".into(), Some(focus.entity.0))?;
    if !FOCUS.contains(&focus.focus.len()) {
        checker.push(
            WidgetCode::FocusCount,
            "/focus".into(),
            "Profile focus must have one to three fields.",
            Some("Choose the one to three fields that matter in the context the profile was opened from; the rest stays under «Подробнее»."),
        );
    }
    let mut seen = HashSet::new();
    for (i, field) in focus.focus.iter().enumerate() {
        if !seen.insert(*field) {
            checker.push(
                WidgetCode::FocusDuplicate,
                join("/focus", i),
                "The field is already in focus.",
                Some("List each field once."),
            );
        }
    }
    if let Some(note) = &focus.note {
        checker.plain("/note".into(), note);
    }
    Ok(checker.out)
}

/// A Day grouping against the meetings that the Day view shows.
pub fn day_grouping(
    entities: &dyn Entities,
    grouping: &DayGrouping,
    meetings: &[ChatEntityId],
) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    if grouping.groups.len() > MAX_DAY_GROUPS {
        checker.push(
            WidgetCode::TooManyGroups,
            "/groups".into(),
            "The Day has more than four groups.",
            Some("Use three or four groups that serve this widget's purpose, e.g. «нужны вы / можно поручить / по желанию», or leave the Day ungrouped."),
        );
    }
    let mut ids = BTreeSet::new();
    let mut labels = HashSet::new();
    for (i, group) in grouping.groups.iter().enumerate() {
        let at = join("/groups", i);
        if group.id.0.trim().is_empty() || !ids.insert(&group.id) {
            checker.push(
                WidgetCode::GroupId,
                join(&at, "id"),
                "The group ID is blank or repeated.",
                Some("Give each group a distinct ID."),
            );
        }
        let label = group.label.split_whitespace().collect::<Vec<_>>().join(" ");
        if label.is_empty() || !labels.insert(label.to_lowercase()) {
            checker.push(
                WidgetCode::GroupLabel,
                join(&at, "label"),
                "The group has no legend label, or repeats another group's label.",
                Some("Give each group a short, distinct legend label."),
            );
        }
        checker.plain(join(&at, "label"), &group.label);
    }
    let shown: HashSet<_> = meetings.iter().collect();
    let mut used = HashSet::new();
    for (meeting, group) in &grouping.assignments {
        let at = join("/assignments", meeting.0);
        checker.entity(at.clone(), Some(meeting.0))?;
        if !shown.contains(meeting) {
            checker.push(
                WidgetCode::GroupAssignment,
                at.clone(),
                "The meeting is not in this Day.",
                Some("Assign only meetings that the Day shows; free time is not a meeting."),
            );
        }
        if ids.contains(group) {
            used.insert(group);
        } else {
            checker.push(
                WidgetCode::GroupAssignment,
                at,
                "The meeting is assigned to an undeclared group.",
                Some("Declare the group with a legend label, or assign the meeting to an existing group."),
            );
        }
    }
    for (i, group) in grouping.groups.iter().enumerate() {
        if !used.contains(&group.id) {
            checker.push(
                WidgetCode::GroupAssignment,
                join("/groups", i),
                "No meeting is in this group.",
                Some("Remove the group from the legend, or assign a meeting to it."),
            );
        }
    }
    Ok(checker.out)
}

fn flat(text: &ChatText) -> String {
    text.iter()
        .map(|part| match part {
            TextPart::Text { text } => text.as_str(),
            TextPart::Entity { label, .. } => label.as_str(),
        })
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

/// Words that carry no object: negation and other particles.
const PARTICLES: [&str; 9] = [
    "не", "ни", "уже", "тоже", "бы", "же", "ли", "not", "already",
];

/// An action line names a verb and what it applies to, so it needs at least
/// two meaningful words. «Не спрашиваю» alone reads as «не спрашиваю вас».
fn has_object(text: &str) -> bool {
    words(text)
        .filter(|w| !PARTICLES.contains(&w.as_str()))
        .count()
        >= 2
}

/// Russian inflects word endings, so compare short stems.
fn stem(word: &str) -> String {
    word.chars().take(5).collect()
}

fn content(text: &str) -> Vec<String> {
    words(text)
        .filter(|w| w.chars().count() >= 3 || w.chars().all(|c| c.is_ascii_digit()))
        .map(|w| stem(&w))
        .collect()
}

/// Most of the caption's meaningful words are already visible.
fn repeats(caption: &str, visible: &str) -> bool {
    let caption = content(caption);
    if caption.is_empty() {
        return false;
    }
    let visible: HashSet<_> = content(visible).into_iter().collect();
    let found = caption.iter().filter(|w| visible.contains(*w)).count();
    found * 3 >= caption.len() * 2
}

fn urls(text: &str) -> usize {
    text.split_whitespace()
        .filter(|w| {
            let w = w.trim_start_matches(['(', '[', '<', '«', '"']);
            ["http://", "https://", "mailto:", "www.", "tg://"]
                .iter()
                .any(|p| w.to_lowercase().starts_with(p))
        })
        .count()
        + text.matches("](").count()
}

fn markup(text: &str) -> bool {
    text.contains("](")
        || text.contains("```")
        || text.contains("**")
        || text.match_indices('<').any(|(i, _)| {
            let Some((tag, _)) = text[i + 1..].split_once('>') else {
                return false;
            };
            let tag = tag.trim_start_matches('/');
            // An address printed as <person@example.test> is text, not a tag.
            tag.starts_with("!--")
                || tag.split_whitespace().next().is_some_and(|name| {
                    let name = name.trim_end_matches('/');
                    name.starts_with(|c: char| c.is_ascii_alphabetic())
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
        })
}

#[cfg(test)]
mod morning_tests;
#[cfg(test)]
mod tests;
