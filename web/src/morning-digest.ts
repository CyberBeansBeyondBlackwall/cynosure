import { h, type VNode } from "snabbdom";
import type { DigestDay, Inbox } from "../generated/api";

export function morningDigest(
  day: DigestDay,
  inbox: Inbox,
  questions: VNode[],
) {
  const clock = new Intl.DateTimeFormat("ru-RU", {
    hour: "2-digit",
    minute: "2-digit",
    timeZone: day.time_zone,
  });
  const calendar = new Intl.DateTimeFormat("ru-RU", {
    day: "numeric",
    month: "long",
    timeZone: day.time_zone,
  });
  const time = (at: string) =>
    h("time", { attrs: { datetime: at } }, clock.format(new Date(at)));
  const date = (at: string) => calendar.format(new Date(at));
  const decisions = [
    ...inbox.asks.map((ask) => `Черновик для ${ask.draft.recipient}`),
    ...inbox.approvals.map((approval) => approval.subject ?? approval.title),
  ];
  function group(title: string, rows: VNode[], empty: string) {
    return h("details", { key: title }, [
      h("summary", `${title} · ${rows.length}`),
      rows.length ? h("ul", rows) : h("p.muted", empty),
    ]);
  }
  return h("section.card.morning-digest", { key: day.scheduled_at }, [
    h("h2", "Утренняя сводка"),
    h("p.muted", [
      `${date(day.scheduled_at)} · `,
      time(day.scheduled_at),
      ` · ${day.time_zone}`,
    ]),
    group(
      "Встречи",
      day.meetings.map((meeting) => {
        const crossesDate = date(meeting.start) !== date(meeting.end);
        return h("li", [
          crossesDate ? `${date(meeting.start)}, ` : "",
          time(meeting.start),
          " – ",
          crossesDate ? `${date(meeting.end)}, ` : "",
          time(meeting.end),
          ` · ${meeting.title}`,
        ]);
      }),
      "Нет встреч на этот день.",
    ),
    group(
      "Ожидают вашего решения",
      decisions.map((label) =>
        h("li", [h("a", { attrs: { href: "#pending-decisions" } }, label)]),
      ),
      "Нет ожидающих решений.",
    ),
    group(
      "Просроченные поручения",
      day.overdue.map((task) =>
        h("li", `${task.title} · срок ${date(task.due)}`),
      ),
      "Нет просроченных поручений.",
    ),
    h("h3", "Со вчерашнего дня"),
    h("ul", [
      h("li", `Учтено входящих писем: ${day.mail_since_yesterday}`),
      h(
        "li",
        `Завершилось встреч по календарю: ${day.meetings_since_yesterday}`,
      ),
    ]),
    ...(questions.length ? [h("h3", "Вопросы о структуре"), ...questions] : []),
  ]);
}
