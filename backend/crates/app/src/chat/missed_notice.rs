use cynosure_contract::chat::{DecisionCard, TextPart};
use serde::{Deserialize, Serialize};

pub(crate) const SERVICE_WAIT: &str = "сервис пока не отвечает";
pub(crate) const SERVICE_RETRY: &str = "Сделаю, как только он ответит.";

#[derive(Deserialize, Serialize)]
pub(crate) struct MissedNotice {
    action: String,
    single: String,
    reason: String,
    next: String,
}

impl MissedNotice {
    pub(super) fn action_label(card: &DecisionCard) -> String {
        let title: String = card
            .question
            .iter()
            .map(|part| match part {
                TextPart::Text { text } => text.as_str(),
                TextPart::Entity { label, .. } | TextPart::Mail { label, .. } => label.as_str(),
            })
            .collect();
        let title = clean(&title);
        card.draft
            .as_ref()
            .filter(|draft| {
                draft
                    .caption
                    .iter()
                    .all(|part| matches!(part, TextPart::Text { text } if text.is_empty()))
            })
            .and_then(|draft| draft.text.lines().map(clean).find(|line| !line.is_empty()))
            .unwrap_or(title)
    }

    pub(crate) fn new(card: &DecisionCard, reason: &str, next: &str) -> Self {
        let action = Self::action_label(card);
        let not_done = card
            .yes_not_done
            .as_deref()
            .map(clean)
            .filter(|s| !s.is_empty());
        let outcome = card
            .yes_outcome
            .as_deref()
            .map(clean)
            .filter(|s| !s.is_empty() && !matches!(s.as_str(), "Принято" | "Отклонено"));
        // Authored outcome phrases are first-person verb forms. Quoting such
        // a phrase keeps its wording intact inside a list of actions.
        let grouped_action = not_done.as_ref().or(outcome.as_ref()).map_or_else(
            || lower_initial(&action),
            |phrase| format!("«{}»", lower_initial(phrase)),
        );
        let single = if let Some(lead) = not_done {
            format!("{lead}: {reason}. {next}")
        } else {
            format!(
                "Ещё не выполнил решение: «{action}». {}. {next}",
                upper_initial(reason)
            )
        };
        Self {
            action: grouped_action,
            single,
            reason: reason.into(),
            next: next.into(),
        }
    }

    pub(crate) fn rejected(card: Option<&DecisionCard>, text: &str) -> Self {
        let mut notice = card.map_or_else(
            || Self {
                action: "подтвердить решение".into(),
                single: text.into(),
                reason: String::new(),
                next: String::new(),
            },
            |card| Self::new(card, "", ""),
        );
        if let Some(card) = card {
            notice.single = format!("«{}». {text}", Self::action_label(card));
        }
        let (reason, next) = text.split_once(". ").unwrap_or((text, ""));
        notice.reason = lower_initial(reason.trim_end_matches('.'));
        notice.next = next.into();
        notice
    }

    pub(crate) fn single(&self) -> &str {
        &self.single
    }
}

fn clean(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['?', '.', '!'])
        .to_owned()
}

fn lower_initial(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

fn upper_initial(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn action_count(count: usize) -> String {
    let count_words = [
        "",
        "одно",
        "два",
        "три",
        "четыре",
        "пять",
        "шесть",
        "семь",
        "восемь",
        "девять",
        "десять",
    ];
    let number = count_words
        .get(count)
        .map_or_else(|| count.to_string(), |n| (*n).into());
    let noun = match (count % 100, count % 10) {
        (11..=14, _) => "действий",
        (_, 1) => "действие",
        (_, 2..=4) => "действия",
        _ => "действий",
    };
    format!("{number} {noun}")
}

pub(super) fn render(notices: &[&MissedNotice]) -> String {
    if let [notice] = notices {
        return notice.single().to_owned();
    }
    let count = action_count(notices.len());
    let mut reasons: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut next = Vec::new();
    for notice in notices {
        let reason = notice.reason.as_str();
        if let Some((_, actions)) = reasons.iter_mut().find(|(text, _)| *text == reason) {
            actions.push(&notice.action);
        } else {
            reasons.push((reason, vec![&notice.action]));
        }
        if !notice.next.is_empty() && !next.contains(&notice.next.as_str()) {
            next.push(notice.next.as_str());
        }
    }
    let actions = reasons
        .into_iter()
        .map(|(reason, actions)| format!("{} — {reason}", actions.join(", ")))
        .collect::<Vec<_>>()
        .join(", а ");
    format!("Ещё не выполнил {count}: {actions}. {}", next.join(" "))
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_cards_authored_action_for_each_entry() {
        let mut card = DecisionCard {
            question: cynosure_contract::chat::plain("Подтвердить заявку?"),
            extra: None,
            draft: None,
            yes_label: "Да".into(),
            no_label: "Нет".into(),
            yes_outcome: Some("Выдам доступ".into()),
            no_outcome: None,
            yes_not_done: Some("Ещё не выдал доступ".into()),
            no_not_done: None,
        };
        let first = MissedNotice::new(&card, SERVICE_WAIT, SERVICE_RETRY);
        card.yes_not_done = None;
        card.yes_outcome = Some("Отправлю письмо".into());
        let second = MissedNotice::new(&card, SERVICE_WAIT, SERVICE_RETRY);
        assert_eq!(
            render(&[&first, &second]),
            "Ещё не выполнил два действия: «ещё не выдал доступ», «отправлю письмо» — сервис пока не отвечает. Сделаю, как только он ответит."
        );
    }

    #[test]
    fn uses_russian_plural_forms() {
        for (count, expected) in [
            (1, "одно действие"),
            (2, "два действия"),
            (3, "три действия"),
            (4, "четыре действия"),
            (5, "пять действий"),
            (11, "11 действий"),
            (21, "21 действие"),
            (24, "24 действия"),
        ] {
            assert_eq!(action_count(count), expected);
        }
    }
}
