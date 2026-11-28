import { expect, test } from "bun:test";
import type { DecisionCard, DecisionPage } from "../generated/api";
import { decisionOutcome, decisionQuestion, plain } from "../src/chat-cards";
import { movesLabel, sinceLabel, waitLine } from "../src/decision-words";

test("the moves link agrees in number with its count", () => {
  const cases: [number, string][] = [
    [1, "Сдвинет ещё 1 дело"],
    [2, "Сдвинет ещё 2 дела"],
    [4, "Сдвинет ещё 4 дела"],
    [5, "Сдвинет ещё 5 дел"],
    [11, "Сдвинет ещё 11 дел"],
    [12, "Сдвинет ещё 12 дел"],
    [14, "Сдвинет ещё 14 дел"],
    [21, "Сдвинет ещё 21 дело"],
    [22, "Сдвинет ещё 22 дела"],
    [25, "Сдвинет ещё 25 дел"],
    [111, "Сдвинет ещё 111 дел"],
  ];
  for (const [n, label] of cases) expect(movesLabel(n)).toBe(label);
});

const zone = "Europe/Moscow";
const at = (s: string) => Date.parse(s);
// The demo morning: Thursday, 10 December 2026, 08:00 in Moscow.
const morning = at("2026-12-10T08:00:00+03:00");

test("a wait reads as the hour today, the weekday this week, else the date", () => {
  expect(sinceLabel(at("2026-12-10T07:15:00+03:00"), morning, zone)).toBe(
    "с 07:15",
  );
  expect(sinceLabel(at("2026-12-09T18:00:00+03:00"), morning, zone)).toBe(
    "со среды",
  );
  expect(sinceLabel(at("2026-12-08T09:00:00+03:00"), morning, zone)).toBe(
    "со вторника",
  );
  expect(sinceLabel(at("2026-12-07T08:38:00+03:00"), morning, zone)).toBe(
    "с понедельника",
  );
  expect(sinceLabel(at("2026-12-04T10:00:00+03:00"), morning, zone)).toBe(
    "с пятницы",
  );
  expect(sinceLabel(at("2026-12-03T10:00:00+03:00"), morning, zone)).toBe(
    "с 3 декабря",
  );
  // The local day decides, not the UTC one: 01:00 in Moscow is still Monday.
  expect(sinceLabel(at("2026-12-07T01:00:00+03:00"), morning, zone)).toBe(
    "с понедельника",
  );
});

test("a repeated request names who waits, without a counter", () => {
  const repeats = {
    count: 6,
    latest_received_at: at("2026-12-09T15:00:00+03:00"),
    requester: "Олег Синтетов",
    since: at("2026-12-07T15:24:00+03:00"),
  };
  const line = waitLine(repeats, morning, zone, false);
  expect(line).toBe("Олег Синтетов ждёт ответа с понедельника");
  expect(line).not.toMatch(/\d|снова|уже/);
  expect(waitLine({ ...repeats, requester: undefined }, morning, zone)).toBe(
    "Ждут ответа с понедельника",
  );
  expect(
    waitLine(
      { ...repeats, requester: "Организаторы конференции" },
      morning,
      zone,
      true,
    ),
  ).toBe("Организаторы конференции ждут ответа с понедельника");
  expect(
    waitLine(
      { ...repeats, requester: "Команда проекта" },
      morning,
      zone,
      false,
    ),
  ).toBe("Команда проекта ждёт ответа с понедельника");
  // A card recorded before the wait was known keeps quiet.
  expect(
    waitLine({ count: 1, latest_received_at: repeats.since }, morning, zone),
  ).toBeUndefined();
});

test("saved mail titles keep their links and use an action in the infinitive", () => {
  const linked = { kind: "entity", id: "p1", label: "Синтетов" } as const;
  const card: DecisionCard = {
    question: [
      { kind: "text", text: "Подтверждаем ли запрос от " },
      linked,
      { kind: "text", text: "?" },
    ],
    draft: null,
    extra: null,
    yes_label: "Подтвердить действие",
    no_label: "Отказать",
  };
  const question = decisionQuestion(card);
  expect(plain(question)).toBe("Подтвердить запрос от Синтетов?");
  expect(question[1]).toBe(linked);
  expect(
    plain(
      decisionQuestion({
        ...card,
        question: [
          { kind: "text", text: "Отметить письмо для ручной проверки?" },
        ],
        draft: {
          caption: [{ kind: "text", text: "Отчёт за неделю" }],
          text: "Текст письма",
        },
      }),
    ),
  ).toBe("Подтвердить запрос по письму «Отчёт за неделю»?");
});

test("decision outcomes report state without repeating the question or receipt action", () => {
  const page: DecisionPage = {
    id: "p1",
    revision: 1,
    kind: "exact_approval",
    card: {
      question: [{ kind: "text", text: "Дать Сергею К. доступ к CRM?" }],
      draft: null,
      extra: null,
      yes_label: "Подтвердить действие",
      no_label: "Отказать",
    },
    previous_drafts: [],
    state: "approved",
    undoable: false,
  };
  const deadline = 1;
  const executed = 2;
  const when = (ms: number) => (ms === deadline ? "09:03" : "09:04");
  const card = {
    ...page.card,
    yes_outcome: "Выдам доступ",
    no_outcome: "Откажу",
  };
  const cases: [Partial<DecisionPage>, string][] = [
    [{ card, change_until: deadline }, "Выдам доступ в 09:03"],
    [{ card, state: "rejected", change_until: deadline }, "Откажу в 09:03"],
    [
      {
        card: { ...card, no_outcome: "Отклонено" },
        state: "rejected",
        change_until: deadline,
      },
      "Отклонено",
    ],
    [
      { card: { ...card, yes_outcome: "Принято" }, change_until: deadline },
      "Выполню в 09:03",
    ],
    [{ change_until: deadline }, "Выполню в 09:03"],
    [{ receipt: { kind: "delayed" } }, "Выполню, как только смогу"],
    [{ state: "rejected", change_until: deadline }, "Отклонено"],
    [{ card, state: "rejected" }, "Отклонено"],
    [
      {
        card,
        receipt: {
          kind: "completed",
          action: "Доступ к CRM выдан",
          at_ms: executed,
        },
      },
      "Выполнено в 09:04",
    ],
    [{ receipt: { kind: "failed", action: "Запуск" } }, "Не удалось выполнить"],
    [{ state: "revising" }, "На доработке"],
    [{ state: "closed" }, "Закрыто"],
    [{}, "Принято"],
  ];
  for (const [outcome, label] of cases)
    expect(decisionOutcome({ ...page, ...outcome }, when)).toBe(label);
});
