//! Static checks of what the agent puts into widgets. Like the workflow
//! checker, each check is a pure function over typed fields plus an entity
//! lookup; failures come back as diagnostics with a JSON pointer and an
//! optional hint, for the agent to fix. They are never shown to the user.
pub mod prompt;

use std::collections::{BTreeSet, HashSet};

use cynosure_contract::{
    chat::{
        ChatBody, ChatDraft, ChatText, DAY_GROUPS_MAX, DayEntry, DayGroup, DecisionPage,
        DecisionReceipt, TextPart,
    },
    types::EntityId,
    widget::{ProfileFocus, WidgetCode, WidgetDiagnostic},
};
use cynosure_memory_store::MemoryReader;
use uuid::Uuid;

use crate::{
    Result,
    assistant_work::AssistantWork,
    todo::{Candidate, Selection, TodoContent, TodoRow, TodoView},
};

/// Profile focus bounds; the rest stays under «Подробнее».
pub const FOCUS: std::ops::RangeInclusive<usize> = 1..=3;

/// One initial filling and two opportunities to correct it.
pub(crate) const FILLING_ATTEMPTS: usize = 3;

pub(crate) fn filling_feedback(
    task: &str,
    filling: &impl serde::Serialize,
    diagnostics: &[WidgetDiagnostic],
) -> String {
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

pub(crate) fn check_scenario_title(title: Option<&str>) -> Option<WidgetDiagnostic> {
    let message = match title {
        Some(title)
            if !title.is_empty()
                && title == title.trim()
                && title.chars().count() <= 30
                && !title.chars().any(char::is_control)
                && !title.contains(['?', '\u{2028}', '\u{2029}'])
                && !markup(title) =>
        {
            if !title
                .to_lowercase()
                .split(|c: char| !c.is_alphabetic())
                .any(first_person)
            {
                return None;
            }
            "The scenario name contains a first-person form."
        }
        _ => "The scenario name must be plain, single-line text of at most 30 characters.",
    };
    Some(WidgetDiagnostic {
        code: WidgetCode::ScenarioTitle,
        pointer: "/title".into(),
        message: message.into(),
        hint: Some("Use a short noun phrase, for example «Срочные письма».".into()),
    })
}

// Catch the common Russian forms used to describe assistant steps. Some
// conjugations overlap with nouns, so keep this check conservative.
fn first_person(word: &str) -> bool {
    let verb = word
        .strip_suffix("сь")
        .or_else(|| word.strip_suffix("ся"))
        .unwrap_or(word);
    if matches!(verb, "маю" | "краю" | "раю" | "чаю" | "заем" | "заём") {
        return false;
    }
    matches!(
        verb,
        "я" | "мы"
            | "буду"
            | "будем"
            | "могу"
            | "можем"
            | "ищу"
            | "ищем"
            | "пишу"
            | "пишем"
            | "вижу"
            | "видим"
            | "жду"
            | "ждём"
            | "слежу"
            | "следим"
            | "решу"
            | "решим"
            | "скажу"
            | "покажу"
            | "сообщу"
            | "уведомлю"
            | "получу"
            | "помогу"
            | "отвечу"
            | "хочу"
            | "отправлю"
            | "отправим"
            | "обновлю"
            | "обновим"
            | "проверю"
            | "проверим"
            | "отметим"
            | "отмечу"
            | "принесу"
            | "оповещу"
    ) || ["аю", "яю", "ирую", "ею", "даём", "аем", "яем", "ируем"]
        .iter()
        .any(|ending| verb.ends_with(ending))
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
                TextPart::Mail { label, .. } => self.plain(join(&at, "label"), label),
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
        for (field, phrase) in [
            ("yes_outcome", page.card.yes_outcome.as_deref()),
            ("no_outcome", page.card.no_outcome.as_deref()),
        ] {
            // A published card can predate outcome phrases.
            if let Some(phrase) = phrase {
                self.out.extend(check_decision_phrase(
                    join(&card, field),
                    &question,
                    Some(phrase),
                    false,
                ));
            }
        }
        for (field, phrase) in [
            ("yes_not_done", page.card.yes_not_done.as_deref()),
            ("no_not_done", page.card.no_not_done.as_deref()),
        ] {
            if let Some(phrase) = phrase {
                self.out.extend(check_decision_phrase(
                    join(&card, field),
                    &question,
                    Some(phrase),
                    true,
                ));
            }
        }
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

/// Newly authored cards need an explicit phrase for both answers.
pub(crate) fn decision_outcomes(
    question: &ChatText,
    yes: Option<&str>,
    no: Option<&str>,
) -> Vec<WidgetDiagnostic> {
    let question = flat(question);
    [
        check_decision_phrase("/card/yes_outcome".into(), &question, yes, false),
        check_decision_phrase("/card/no_outcome".into(), &question, no, false),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Newly authored action outcomes also need a standalone delay phrase.
pub(crate) fn decision_not_done(
    question: &ChatText,
    outcomes: [Option<&str>; 2],
    phrases: [Option<&str>; 2],
) -> Vec<WidgetDiagnostic> {
    let question = flat(question);
    ["/card/yes_not_done", "/card/no_not_done"]
        .into_iter()
        .zip(outcomes)
        .zip(phrases)
        .filter_map(|((pointer, outcome), phrase)| {
            let action = outcome
                .is_some_and(|outcome| !matches!(outcome.trim(), "" | "Принято" | "Отклонено"));
            if action || phrase.is_some() {
                check_decision_phrase(pointer.into(), &question, phrase, true)
            } else {
                None
            }
        })
        .collect()
}

fn check_decision_phrase(
    pointer: String,
    question: &str,
    phrase: Option<&str>,
    not_done: bool,
) -> Option<WidgetDiagnostic> {
    let limit = if not_done { 60 } else { 30 };
    let (code, message) = match phrase {
        None => (
            WidgetCode::DecisionOutcome,
            "The outcome phrase is missing.",
        ),
        Some(phrase) if phrase.trim().is_empty() => {
            (WidgetCode::DecisionOutcome, "The outcome phrase is empty.")
        }
        Some(phrase) if phrase.chars().count() > limit => (
            WidgetCode::DecisionOutcome,
            "The outcome phrase exceeds the character limit.",
        ),
        Some(phrase) if phrase.contains(['\n', '\r', '\u{2028}', '\u{2029}']) => (
            WidgetCode::DecisionOutcome,
            "The outcome phrase spans more than one line.",
        ),
        Some(phrase) if markup(phrase) => (WidgetCode::Markup, "The outcome contains markup."),
        Some(phrase)
            if not_done
                && (!words(phrase).any(|word| word == "не")
                    || phrase.trim_end().ends_with(['.', '?', '!', ':', '…'])) =>
        {
            (
                WidgetCode::DecisionOutcome,
                "Use a negative phrase without final punctuation.",
            )
        }
        Some(phrase) => {
            let title: Vec<_> = words(question).collect();
            let outcome: Vec<_> = words(phrase).collect();
            if title.is_empty() || !outcome.windows(title.len()).any(|part| part == title) {
                return None;
            }
            (
                WidgetCode::DecisionOutcome,
                "The outcome repeats the question.",
            )
        }
    };
    Some(WidgetDiagnostic {
        code,
        pointer,
        message: message.into(),
        hint: Some(if not_done {
            "Write a plain Russian phrase of at most 60 characters naming the same action in first-person negative past tense, e.g. «Ещё не выдал доступ». Omit the cause, timing and final punctuation."
        } else {
            "Write one plain Russian phrase of at most 30 characters about what will actually happen, e.g. «Выдам доступ». If nothing will happen, use the bare state «Принято» or «Отклонено»."
        }.into()),
    })
}

/// Validate agent-authored mail presentation before it can reach a card.
pub fn mail_card(
    entities: &dyn Entities,
    question: &ChatText,
    caption: Option<&ChatText>,
    message: &str,
) -> Result<Vec<WidgetDiagnostic>> {
    let mut checker = Checker::new(entities);
    checker.text("/card/question", question)?;
    let title = flat(question);
    let action = words(&title).next().unwrap_or_default();
    let generic = matches!(
        action.as_str(),
        "проверить"
            | "отметить"
            | "разобрать"
            | "рассмотреть"
            | "обработать"
            | "просмотреть"
            | "прочитать"
            | "одобрить"
            | "подтвердить"
            | "согласовать"
            | "ответить"
            | "переслать"
    ) && words(&title).skip(1).all(|word| {
        matches!(
            word.as_str(),
            "это"
                | "на"
                | "для"
                | "вручную"
                | "ручной"
                | "проверки"
                | "письмо"
                | "письме"
                | "почту"
                | "сообщение"
                | "запрос"
                | "действие"
                | "черновик"
                | "запроса"
                | "отправку"
                | "входящее"
        )
    });
    if !title.trim().ends_with('?')
        || title.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
        || !["ть", "ти", "чь", "ться", "тись", "чься"]
            .iter()
            .any(|end| action.ends_with(end))
        || !has_object(&title)
        || generic
    {
        checker.push(
            WidgetCode::DecisionQuestion,
            "/card/question".into(),
            "The title must ask a concrete action with its object.",
            Some(
                "Write «Согласовать скидку 12% «Ромашка-Ритейл»?» instead of «Проверить письмо?».",
            ),
        );
    }
    let length = title.chars().count();
    if length > 60 {
        checker.push(
            WidgetCode::DecisionQuestion,
            "/card/question".into(),
            &format!("The title has {length} characters. The limit is 60."),
            Some("Keep the action and its object. Move supporting details into the message or omit them if already visible."),
        );
    }
    if has_second_clause(&title) {
        checker.push(
            WidgetCode::DecisionQuestion,
            "/card/question".into(),
            "The title contains a second clause.",
            Some("Ask one question about one action and its object. Put the follow-up action or explanation in the message."),
        );
    }
    if let Some(caption) = caption {
        checker.caption("/card/extra", caption, &[&title, message])?;
        let shown = flat(caption);
        if !repeats(&shown, &title) && !repeats(&shown, message) && repeats_quantity(&title, &shown)
        {
            checker.push(
                WidgetCode::RepeatedCaption,
                "/card/extra".into(),
                "A date or quantity in the caption is already in the title.",
                Some("Keep each detail in one place. Omit the caption if it adds no decision-relevant fact."),
            );
        }
    }
    Ok(checker.out)
}

fn has_second_clause(title: &str) -> bool {
    let mut quote_depth: usize = 0;
    let outside_quotes: String = title
        .chars()
        .filter(|ch| match ch {
            '«' => {
                quote_depth += 1;
                false
            }
            '»' => {
                quote_depth = quote_depth.saturating_sub(1);
                false
            }
            _ => quote_depth == 0,
        })
        .collect();
    let body = outside_quotes
        .trim()
        .strip_suffix('?')
        .unwrap_or(&outside_quotes);
    let mut chars = body.chars().peekable();
    let mut previous = ' ';
    while let Some(ch) = chars.next() {
        if matches!(ch, '?' | '!' | ';' | '—')
            || (matches!(ch, ',' | ':')
                && !(previous.is_ascii_digit() && chars.peek().is_some_and(char::is_ascii_digit)))
        {
            return true;
        }
        previous = ch;
    }
    if body
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| {
            let Some(word) = pair[0].strip_suffix('.') else {
                return false;
            };
            word.chars().count() > 1
                && !["тыс", "млн", "руб", "им", "ул", "г"].contains(&word)
                && pair[1].starts_with(char::is_uppercase)
        })
    {
        return true;
    }
    let mut tokens = words(body).peekable();
    while let Some(word) = tokens.next() {
        if matches!(word.as_str(), "и" | "или" | "либо")
            && tokens.peek().is_some_and(|next| {
                ["ть", "ти", "чь", "ться", "тись", "чься"]
                    .iter()
                    .any(|end| next.ends_with(end))
                    && !["ость", "часть", "сеть", "печать"]
                        .iter()
                        .any(|end| next.ends_with(end))
            })
        {
            return true;
        }
    }
    false
}

/// Catch a repeated date or quantity even in a caption with additional facts.
fn repeats_quantity(title: &str, caption: &str) -> bool {
    let title = content(title);
    let caption = content(caption);
    let digit = |word: &String| word.chars().all(|ch| ch.is_ascii_digit());
    caption.windows(2).any(|pair| {
        (digit(&pair[0]) || digit(&pair[1])) && title.windows(2).any(|other| other == pair)
    })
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
    if let ChatBody::Morning {
        done,
        day,
        day_groups,
        ..
    } = body
    {
        checker.out.extend(day_grouping(day, day_groups));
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

/// A one-line note or caption over plain text: it must add a fact that is
/// not in `visible`, fit one line and carry no markup.
pub fn caption_diagnostics(
    pointer: &str,
    caption: &ChatText,
    visible: &[&str],
) -> Vec<WidgetDiagnostic> {
    struct Plain;
    impl Entities for Plain {
        fn exists(&self, _: Uuid) -> Result<bool> {
            Ok(false)
        }
    }
    let mut checker = Checker::new(&Plain);
    // Plain text has no entity parts, so no lookup can fail.
    let _ = checker.caption(pointer, caption, visible);
    checker.out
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
    for (name, rows) in [
        ("mail", &report.mail),
        ("other", &report.other),
        ("folded", &report.folded),
    ] {
        for (i, row) in rows.iter().enumerate() {
            let at = join(&join("", name), i);
            let action = join(&at, "action");
            checker.text(&action, &row.action)?;
            checker.object(action, &flat(&row.action));
            checker.text(&join(&at, "note"), &row.note)?;
            if let Some(mail) = &row.mail {
                let mail_at = join(&at, "mail");
                checker.heading(join(&mail_at, "subject"), &mail.subject);
                if let Some(id) = &mail.person.id {
                    checker.entity_str(join(&join(&mail_at, "person"), "id"), id)?;
                }
            }
        }
    }
    for (i, row) in report.statuses.iter().enumerate() {
        let at = join("/statuses", i);
        let action = join(&at, "action");
        checker.text(&action, &row.action)?;
        checker.object(action, &flat(&row.action));
        if let Some(id) = &row.person.id {
            checker.entity_str(join(&join(&at, "person"), "id"), id)?;
        }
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

/// The Day legend and the meetings' groups as the chat publishes them:
/// `day_groups` and each `DayEntry::Meeting::group`, an index into it.
pub fn day_grouping(day: &[DayEntry], groups: &[DayGroup]) -> Vec<WidgetDiagnostic> {
    let mut out = vec![];
    let mut push = |code, pointer: String, message: &str, hint: &str| {
        out.push(WidgetDiagnostic {
            code,
            pointer,
            message: message.into(),
            hint: Some(hint.into()),
        })
    };
    if groups.len() > DAY_GROUPS_MAX {
        push(
            WidgetCode::TooManyGroups,
            "/day_groups".into(),
            "The Day has more than four groups.",
            "Use three or four groups that serve this widget's purpose, e.g. «нужны вы / можно поручить / по желанию», or leave the Day ungrouped.",
        );
    }
    let mut labels = HashSet::new();
    for (i, group) in groups.iter().enumerate() {
        let at = join(&join("/day_groups", i), "label");
        let label = group.label.split_whitespace().collect::<Vec<_>>().join(" ");
        if label.is_empty() || !labels.insert(label.to_lowercase()) {
            push(
                WidgetCode::GroupLabel,
                at.clone(),
                "The group has no legend label, or repeats another group's label.",
                "Give each group a short, distinct legend label.",
            );
        }
        if markup(&group.label) {
            push(
                WidgetCode::Markup,
                at,
                "The legend label contains markup.",
                "Write plain text; the widget owns layout and links.",
            );
        }
    }
    let mut used = BTreeSet::new();
    for (i, entry) in day.iter().enumerate() {
        let DayEntry::Meeting {
            group: Some(group), ..
        } = entry
        else {
            continue;
        };
        if usize::from(*group) < groups.len() {
            used.insert(usize::from(*group));
        } else {
            push(
                WidgetCode::GroupAssignment,
                join(&join("/day", i), "group"),
                "The meeting names a group that the legend does not declare.",
                "Declare the group with a legend label, or put the meeting in an existing group.",
            );
        }
    }
    for i in (0..groups.len()).filter(|i| !used.contains(i)) {
        push(
            WidgetCode::GroupAssignment,
            join("/day_groups", i),
            "No meeting is in this group.",
            "Remove the group from the legend, or put a meeting in it.",
        );
    }
    out
}

fn flat(text: &ChatText) -> String {
    text.iter()
        .map(|part| match part {
            TextPart::Text { text } => text.as_str(),
            TextPart::Entity { label, .. } | TextPart::Mail { label, .. } => label.as_str(),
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
