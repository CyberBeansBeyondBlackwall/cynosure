import { expect, type Page, test } from "@playwright/test";
import type {
  ChatDay,
  ChatHistory,
  ChatMessage,
  EntityProfile,
  ProfileRelated,
} from "../generated/api";
import { toggleTheme } from "./theme";

// Synthetic day: every name, address and meeting is made up for this test.
const line = (text: string) => ({ text, source: "synthetic" });
const at = (time: string) => `2026-12-10T${time}:00Z`;
const meeting = (title: string, from: string, to: string, group: number) => ({
  kind: "meeting" as const,
  title,
  start: at(from),
  end: at(to),
  group,
});
const day: ChatDay = {
  date: "2026-12-10",
  time_zone: "UTC",
  day: [
    meeting("Планёрка отдела", "10:00", "10:30", 0),
    meeting("Разбор кампании", "11:00", "11:45", 1),
    { kind: "free", start: at("11:45"), end: at("12:30") },
    meeting("Синк с поддержкой", "12:30", "13:00", 2),
    meeting("Бюджет квартала", "15:00", "16:00", 0),
  ],
  day_groups: [
    { label: "нужны вы" },
    { label: "можно поручить" },
    { label: "по желанию" },
  ],
};
const ids = {
  meeting: "00000000-0000-4000-8000-0000000000a1",
  task: "00000000-0000-4000-8000-0000000000a2",
  person: (i: number) => `00000000-0000-4000-8000-00000000010${i}`,
  repeat: (i: number) => `00000000-0000-4000-8000-00000000020${i}`,
};
const repeatTitle = "Планёрка направления";
const repeatStarts = [
  "2026-12-02T08:00:00Z",
  "2026-12-08T22:30:00Z",
  "2026-12-09T08:00:00Z",
];
const people = [
  "Анна Тестова",
  "Борис Пробный",
  "Вера Образцова",
  "Глеб Макетов",
  "Дина Шаблонова",
] as const;
const related = (
  kind: ProfileRelated["kind"],
  id: string,
  title: string,
): ProfileRelated => ({
  id,
  kind,
  title: line(title),
  due: null,
  status: null,
  waiting: null,
  relation_sources: ["synthetic"],
});
const profile = (
  rest: Partial<EntityProfile> & Pick<EntityProfile, "id" | "kind" | "name">,
): EntityProfile => ({
  role: null,
  relationship: null,
  email: null,
  start: null,
  end: null,
  details: [],
  focus: [],
  agent_note: null,
  facts: [],
  related: [],
  related_truncated: false,
  ...rest,
});
const profiles: Record<string, EntityProfile> = {
  [ids.meeting]: profile({
    id: ids.meeting,
    kind: "meeting",
    name: line("Планёрка отдела"),
    start: line(at("10:00")),
    end: line(at("10:30")),
    transcript: [
      {
        offset: "00:00:04",
        text: "Начали сверять сроки.",
        source: "segment-1",
      },
      {
        offset: "00:01:08",
        text: "Отчёт будет к пятнице.",
        source: "segment-2",
      },
    ],
    details: [{ field: "about", value: line("Еженедельные статусы и сроки.") }],
    focus: [
      { field: "agenda", value: line("Сдвиг срока по договору поставки") },
    ],
    agent_note: line(
      "Прогноза к встрече не будет — спросить, что успеют показать.",
    ),
    related: [
      ...people.map((name, i) => related("person", ids.person(i), name)),
      related(
        "meeting",
        "00000000-0000-4000-8000-0000000000b1",
        "Прошлая планёрка",
      ),
    ],
  }),
  [ids.person(0)]: profile({
    id: ids.person(0),
    kind: "person",
    name: line(people[0] ?? ""),
    role: line("Руководитель продаж"),
    relationship: line("подчинённая"),
    email: line("anna@example.invalid"),
    facts: [line("Работает с ключевыми клиентами")],
    related: [
      related("task", ids.task, "Подготовить отчёт"),
      ...repeatStarts.map((start, i) => ({
        ...related("meeting", ids.repeat(i), repeatTitle),
        start: line(start),
      })),
    ],
  }),
  [ids.task]: profile({
    id: ids.task,
    kind: "task",
    name: line("Подготовить отчёт"),
    details: [
      { field: "context", value: line("Отчёт нужен к встрече о бюджете.") },
    ],
    focus: [{ field: "due", value: line("2026-12-12") }],
    related: [
      related("person", ids.person(0), people[0] ?? ""),
      related("meeting", ids.meeting, "Планёрка отдела"),
    ],
  }),
};

function message(
  position: number,
  body: ChatMessage["body"],
  reply?: string,
): ChatMessage {
  return {
    id: `m${position}`,
    position: String(position),
    at_ms: "1796896800000",
    body,
    reply_to: reply ? { message: reply, page: null } : null,
    read_by_user: true,
  };
}
const history: ChatHistory = {
  messages: [
    message(1, {
      kind: "morning",
      date: day.date,
      time_zone: day.time_zone,
      pages: [],
      done: [],
      day: day.day,
      day_groups: day.day_groups,
    }),
    message(2, {
      kind: "user",
      text: "/день",
      read_by_assistant: true,
      reaction: null,
    }),
    message(
      3,
      { kind: "service", text: [{ kind: "text", text: "День" }] },
      "m2",
    ),
  ],
  pending_count: 0,
  next_before: null,
  cursor: "3",
};

async function mock(page: Page, chatHistory = history) {
  await page.route(/\/api\/chat\?/, (r) =>
    r.fulfill({
      json: chatHistory,
      headers: {
        "x-cynosure-outbox-scope": "synthetic",
        "x-cynosure-time-zone": "Europe/Moscow",
      },
    }),
  );
  await page.route("**/api/chat/events?*", (r) =>
    r.fulfill({ contentType: "text/event-stream", body: ": idle\n\n" }),
  );
  await page.route("**/api/chat/day?*", (r) => r.fulfill({ json: day }));
  await page.route("**/api/entity-profile/meeting?*", (r) => {
    const title = new URL(r.request().url()).searchParams.get("title");
    return title === "Планёрка отдела"
      ? r.fulfill({ json: { id: ids.meeting } })
      : r.fulfill({ status: 404, json: { error: "not found" } });
  });
  await page.route(/\/api\/entity-profile\?/, (r) => {
    const id = new URL(r.request().url()).searchParams.get("id") ?? "";
    const data = profiles[id];
    return data
      ? r.fulfill({ json: data })
      : r.fulfill({ status: 404, json: { error: "not found" } });
  });
}

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});

test("person meetings show local dates and distinguish same-day starts", async ({
  page,
}) => {
  const mention = message(1, {
    kind: "assistant",
    text: [{ kind: "entity", id: ids.person(0), label: people[0] }],
  });
  await mock(page, { ...history, messages: [mention], cursor: "1" });
  await page.goto("/");
  await page.getByRole("button", { name: people[0] }).click();
  const dialog = page.locator("dialog.chat-sheet");
  await dialog.getByText("Подробнее", { exact: true }).click();
  const labels = [
    "02.12.2026",
    "09.12.2026, 01:30",
    "09.12.2026, 11:00",
  ] as const;
  await expect(dialog.locator("time.entity-related-date")).toHaveText(labels);
  for (const label of labels) {
    await expect(
      dialog.getByRole("button", { name: `${repeatTitle}, ${label}` }),
    ).toBeVisible();
  }
  expect(
    await dialog
      .locator("time.entity-related-date")
      .evaluateAll((dates) =>
        dates.map((date) => date.getAttribute("datetime")),
      ),
  ).toEqual(repeatStarts);
  const requested = page.waitForRequest(
    (request) =>
      new URL(request.url()).searchParams.get("id") === ids.repeat(1),
  );
  await dialog
    .getByRole("button", { name: `${repeatTitle}, ${labels[1]}` })
    .click();
  await requested;
});

test("the meeting gist opens a sheet with the full transcript", async ({
  page,
}) => {
  const gist = message(1, {
    kind: "assistant",
    text: [
      { kind: "text", text: "Встреча «" },
      { kind: "entity", id: ids.meeting, label: "Планёрка отдела" },
      { kind: "text", text: "» закончилась. Суть: согласовали сроки." },
    ],
  });
  await mock(page, { ...history, messages: [gist], cursor: "1" });
  await page.goto("/");
  await page.getByRole("button", { name: "Планёрка отдела" }).click();
  const sheet = page.locator("dialog.chat-sheet");
  await expect(
    sheet.getByRole("heading", { name: "Планёрка отдела" }),
  ).toBeVisible();
  await expect(sheet.getByText("Начали сверять сроки.")).toBeHidden();
  await sheet.getByText("Расшифровка").click();
  await expect(sheet.locator(".entity-transcript li")).toHaveText([
    /00:00:04.*Начали сверять сроки\./,
    /00:01:08.*Отчёт будет к пятнице\./,
  ]);
});

for (const theme of ["dark", "light"] as const) {
  test(`day groups, meeting, person and task sheets at 390×844 (${theme})`, async ({
    page,
  }) => {
    await mock(page);
    await page.goto("/");
    if (theme === "light") await toggleTheme(page);
    const shots = process.env.CYNOSURE_SHEETS_SCREENSHOTS;
    const morning = page.locator(".chat-widget").first();
    const legend = morning.getByRole("list", { name: "Группы встреч" });
    await expect(legend.getByRole("listitem")).toHaveText([
      "нужны вы",
      "можно поручить",
      "по желанию",
    ]);
    const grid = morning.getByRole("list", { name: /^Встречи/ });
    await expect(grid.getByRole("listitem")).toHaveCount(4);
    await expect(grid.locator("[data-group='0']")).toHaveCount(2);
    // A meeting's bar has its legend swatch's colour.
    const swatch = await legend
      .locator("li[data-group='1'] i")
      .evaluate((el) => getComputedStyle(el).backgroundColor);
    const bar = await grid
      .locator("li[data-group='1']")
      .evaluate(
        (el) => getComputedStyle(el, "::before").borderInlineStartColor,
      );
    expect(bar).toBe(swatch);
    const first = await grid.getByRole("listitem").first().boundingBox();
    expect(first?.height).toBeGreaterThanOrEqual(36);
    await morning
      .getByRole("heading", { name: "День" })
      .scrollIntoViewIfNeeded();
    if (shots) await page.screenshot({ path: `${shots}/day-${theme}.png` });

    await grid.getByRole("button", { name: /Планёрка отдела/ }).click();
    const dialog = page.locator("dialog.chat-sheet");
    await expect(
      dialog.getByRole("heading", { name: "Планёрка отдела" }),
    ).toBeVisible();
    await expect(dialog.getByText(/· нужны вы$/)).toBeVisible();
    // The first sheet has no button: scrim, handle and Esc close it.
    await expect(dialog.locator(".chat-sheet-nav button")).toHaveCount(0);
    await expect(dialog.getByRole("button", { name: "Закрыть" })).toHaveCount(
      0,
    );
    const titles = dialog.locator(".entity-section-title:visible");
    await expect(titles).toHaveText(["О встрече", "Участники", "К обсуждению"]);
    await expect(
      dialog.getByText("Прогноза к встрече не будет", { exact: false }),
    ).toBeVisible();
    await expect(dialog.getByRole("button", { name: people[3] })).toBeHidden();
    await expect(dialog.getByRole("button", { name: people[0] })).toHaveCSS(
      "text-decoration-style",
      "dotted",
    );
    const height = (await dialog.boundingBox())?.height;
    if (shots) await page.screenshot({ path: `${shots}/meeting-${theme}.png` });
    await dialog.getByText("ещё 2", { exact: true }).click();
    await expect(dialog.getByRole("button", { name: people[4] })).toBeVisible();
    await expect(
      dialog.getByRole("button", { name: "Прошлая планёрка" }),
    ).toBeHidden();
    await dialog.getByText("Подробнее", { exact: true }).click();
    await expect(
      dialog.getByRole("button", { name: "Прошлая планёрка" }),
    ).toBeVisible();
    expect((await dialog.boundingBox())?.height).toBe(height);

    await dialog.getByRole("button", { name: people[0] }).click();
    await expect(
      dialog.getByRole("heading", { name: people[0] }),
    ).toBeVisible();
    await expect(
      dialog.getByText("Руководитель продаж · подчинённая"),
    ).toBeVisible();
    await expect(
      dialog.getByRole("link", { name: "anna@example.invalid" }),
    ).toHaveAttribute("href", "mailto:anna@example.invalid");
    await expect(
      dialog
        .locator(".chat-sheet-nav")
        .getByRole("button", { name: "Планёрка отдела" }),
    ).toBeVisible();
    expect((await dialog.boundingBox())?.height).toBe(height);
    if (shots) await page.screenshot({ path: `${shots}/person-${theme}.png` });
    await dialog.getByText("Подробнее", { exact: true }).click();
    await dialog.getByRole("button", { name: "Подготовить отчёт" }).click();
    await expect(
      dialog.getByRole("heading", { name: "Подготовить отчёт" }),
    ).toBeVisible();
    await expect(dialog.locator(".entity-section-title:visible")).toHaveText([
      "Контекст",
      "Люди",
      "Встречи",
    ]);
    await expect(dialog.getByText("Срок · 12.12.2026")).toBeVisible();
    if (shots) await page.screenshot({ path: `${shots}/task-${theme}.png` });

    // Esc walks back one sheet at a time, then closes.
    await page.keyboard.press("Escape");
    await expect(
      dialog.getByRole("heading", { name: people[0] }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(
      dialog.getByRole("heading", { name: "Планёрка отдела" }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();

    // `/день` shows the same widget in the feed.
    const command = page.locator(".chat-widget").nth(1);
    await expect(command.getByRole("heading", { name: "День" })).toBeVisible();
    await expect(
      command
        .getByRole("list", { name: "Группы встреч" })
        .getByRole("listitem"),
    ).toHaveCount(3);
    await command.getByRole("button", { name: /Синк с поддержкой/ }).click();
    // No meeting entity: the sheet still shows when it is.
    await expect(
      dialog.getByRole("heading", { name: "Синк с поддержкой" }),
    ).toBeVisible();
    await page.mouse.click(195, 20);
    await expect(dialog).toBeHidden();
  });
}
