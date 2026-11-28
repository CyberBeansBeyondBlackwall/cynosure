import { expect, test } from "@playwright/test";
import type {
  ChatChange,
  ChatDecision,
  ChatHistory,
  ChatMessage,
  DecisionPage,
  EntityProfile,
} from "../generated/api";
import { toggleTheme } from "./theme";

const id = "00000000-0000-4000-8000-000000000001";
const person = "00000000-0000-4000-8000-000000000002";
const text = (text: string) => ({ kind: "text", text }) as const;
function row(
  position: number,
  body: ChatMessage["body"],
  read_by_user = true,
): ChatMessage {
  return {
    id: position === 1 ? id : `m${position}`,
    position: String(position),
    at_ms: "1796882400000",
    body,
    reply_to: null,
    read_by_user,
  };
}
function pageCard(index: number): DecisionPage {
  return {
    id: `p${index}`,
    revision: 7,
    state: "pending",
    kind: "draft_review",
    previous_drafts: [],
    undoable: false,
    card: {
      question: [
        text("Написать "),
        { kind: "entity", id: person, label: "Тестовому адресату" },
        text(` (${index})?`),
      ],
      extra: null,
      draft: {
        caption: [text("Черновик")],
        text:
          index === 2
            ? "Полный текст черновика.\n".repeat(7)
            : "Короткий черновик.",
      },
      yes_label: "Одобрить",
      no_label: "Отклонить",
    },
  };
}

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});
test("phone carousel retains its maximum height and selected page; older unread and typed sheets work", async ({
  page,
  context,
}) => {
  const pages = [pageCard(1), pageCard(2)];
  let message = row(
    1,
    {
      kind: "morning",
      date: "2026-12-10",
      time_zone: "Europe/Moscow",
      pages,
      day: [],
      done: [
        {
          action: [text("Синтетический отчёт")],
          reason: [text("По расписанию")],
          rule: "Тестовое правило",
        },
      ],
    },
    false,
  );
  const history = (before: boolean): ChatHistory => ({
    messages: before
      ? [message]
      : Array.from({ length: 25 }, (_, i) =>
          row(i + 2, { kind: "assistant", text: [text(`Запись ${i + 2}`)] }),
        ),
    next_before: before ? null : "2",
    cursor: "50",
    pending_count: pages.filter((p) => p.state === "pending").length,
  });
  const requests: ChatDecision[] = [];
  await page.route(/\/api\/chat\?/, (r) =>
    r.fulfill({
      headers: { "x-cynosure-outbox-scope": "synthetic" },
      json: history(new URL(r.request().url()).searchParams.has("before")),
    }),
  );
  let push: (change: ChatChange) => void = () => {};
  const event = new Promise<ChatChange>((resolve) => {
    push = resolve;
  });
  await page.route("**/api/chat/events?*", async (r) => {
    if (new URL(r.request().url()).searchParams.get("after") !== "50")
      return r.abort();
    const change = await event;
    return r.fulfill({
      contentType: "text/event-stream",
      body: `id: 51\nevent: chat\ndata: ${JSON.stringify(change)}\n\n`,
    });
  });
  await page.route(`**/api/chat/messages/${id}*`, (r) =>
    r.fulfill({ json: message }),
  );
  await page.route(`**/api/chat/messages/${id}/read`, (r) => {
    message = { ...message, read_by_user: true };
    return r.fulfill({ json: message });
  });
  await page.route("**/api/chat/decisions", (r) => {
    const decision: ChatDecision = r.request().postDataJSON();
    requests.push(decision);
    const current = pages.find((p) => p.id === decision.target.page);
    if (
      !current ||
      current.revision !== decision.target.revision ||
      decision.target.message !== id
    )
      return r.fulfill({ status: 409 });
    current.state = decision.answer === "yes" ? "approved" : "rejected";
    return r.fulfill({ status: 204 });
  });
  await page.route(`**/api/entity-profile?id=${person}`, (r) => {
    const data: EntityProfile = {
      id: person,
      name: { text: "Тестовый адресат", source: "synthetic" },
      role: { text: "Координатор", source: "synthetic" },
      relationship: { text: "Коллега", source: "synthetic" },
      kind: "person",
      start: null,
      end: null,
      email: { text: "user@example.invalid", source: "synthetic" },
      focus: [],
      details: [],
      agent_note: null,
      facts: [{ text: "Подтверждённый факт", source: "synthetic" }],
      related: Array.from({ length: 5 }, (_, i) => ({
        id: `synthetic-task-${i}`,
        kind: "task",
        title: { text: `Тестовая задача ${i + 1}`, source: "synthetic" },
        due: null,
        status: null,
        waiting: null,
        relation_sources: ["synthetic"],
      })),
      related_truncated: false,
    };
    return r.fulfill({ json: data });
  });
  await page.route("**/api/entity-profile?id=synthetic-task-3", (route) =>
    route.fulfill({
      json: {
        id: "synthetic-task-3",
        kind: "task",
        name: { text: "Тестовая задача 4", source: "synthetic" },
        role: null,
        relationship: null,
        email: null,
        start: null,
        end: null,
        facts: [],
        details: [],
        related: [],
        related_truncated: false,
        focus: [
          { field: "status", value: { text: "В работе", source: "synthetic" } },
        ],
        agent_note: {
          text: "Попросить владельца подтвердить срок",
          source: "synthetic",
        },
      },
    }),
  );
  await page.goto("/");
  const deck = page.locator(".chat-deck");
  await expect(deck).toBeInViewport();
  await expect.poll(() => message.read_by_user).toBe(true);
  const height = () => deck.evaluate((el) => el.getBoundingClientRect().height);
  const max = await height();
  const visible = () => deck.locator(".chat-card:not([inert])");
  const viewport = deck.locator(".chat-viewport");
  await visible().getByRole("button", { name: "Тестовому адресату" }).click();
  const dialog = page.getByRole("dialog");
  await expect(
    dialog.getByRole("heading", { name: "Тестовый адресат" }),
  ).toBeVisible();
  await expect(dialog.getByText("Координатор · Коллега")).toBeVisible();
  await expect(
    dialog.getByRole("link", { name: "user@example.invalid" }),
  ).toHaveAttribute("href", "mailto:user@example.invalid");
  await expect(dialog.getByText("Подтверждённый факт")).toBeHidden();
  await dialog.getByText("Подробнее", { exact: true }).click();
  await expect(dialog.getByText("Подтверждённый факт")).toBeVisible();
  const panel = await dialog.boundingBox();
  await expect(
    dialog.getByRole("button", { name: "Тестовая задача 4" }),
  ).toBeHidden();
  await dialog.getByText("ещё 2", { exact: true }).click();
  expect((await dialog.boundingBox())?.height).toBe(panel?.height);
  const opener = dialog.getByRole("button", { name: "Тестовая задача 4" });
  await opener.focus();
  await page.keyboard.press("Enter");
  await expect(
    dialog.getByRole("heading", { name: "Тестовая задача 4" }),
  ).toBeVisible();
  await expect(
    dialog.getByText("Попросить владельца подтвердить срок"),
  ).toBeVisible();
  await expect(
    dialog
      .locator(".chat-sheet-nav")
      .getByRole("button", { name: "Тестовый адресат" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(opener).toBeFocused();
  await opener.click();
  await dialog
    .locator(".chat-sheet-nav")
    .getByRole("button", { name: "Тестовый адресат" })
    .click();
  await expect(opener).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await visible().getByRole("button", { name: "Да", exact: true }).click();
  await expect(visible()).toHaveAttribute("data-state", "approved");
  const marker = deck.locator('.chat-dots [aria-current="true"]');
  await expect(marker).toHaveCSS("background-color", "rgb(133, 209, 159)");
  await expect(marker).not.toHaveAttribute("data-held");
  await expect(visible()).toHaveAttribute("data-page", "p1");
  expect(await height()).toBe(max);
  await viewport.scrollIntoViewIfNeeded();
  const box = await viewport.boundingBox();
  if (!box) throw new Error("No carousel geometry");
  const session = await context.newCDPSession(page);
  const x = box.x + box.width * 0.8;
  const y = box.y + box.height / 2;
  await session.send("Input.dispatchTouchEvent", {
    type: "touchStart",
    touchPoints: [{ x, y }],
  });
  await session.send("Input.dispatchTouchEvent", {
    type: "touchMove",
    touchPoints: [{ x: x - 30, y }],
  });
  await session.send("Input.dispatchTouchEvent", {
    type: "touchMove",
    touchPoints: [{ x: x - 125, y }],
  });
  await session.send("Input.dispatchTouchEvent", {
    type: "touchEnd",
    touchPoints: [],
  });
  await expect(visible()).toHaveAttribute("data-page", "p2");
  expect(await height()).toBe(max);
  const previous = pages[0];
  if (!previous) throw new Error("Missing first page");
  previous.undoable = true;
  push({
    sequence: "51",
    created: false,
    notification: null,
    pending_count: 1,
    message,
  });
  await expect(
    deck.locator('[data-page="p1"] button', { hasText: "отменить" }),
  ).toHaveCount(1);
  await expect(visible()).toHaveAttribute("data-page", "p2");
  expect(await height()).toBe(max);
  await visible().getByRole("button", { name: "Нет", exact: true }).click();
  await expect(visible()).toHaveAttribute("data-state", "rejected");
  await expect(marker).toHaveCSS("background-color", "rgb(255, 172, 180)");
  await expect(visible()).toHaveAttribute("data-page", "p2");
  expect(await height()).toBe(max);
  await deck.getByRole("button", { name: "Предыдущее" }).click();
  await expect(visible()).toHaveAttribute("data-page", "p1");
  expect(requests.map((r) => r.answer)).toEqual(["yes", "no"]);
  // The shared legacy payload is not evidence for the web work report.
  await expect(
    page.getByText("Синтетический отчёт", { exact: true }),
  ).toHaveCount(0);
});

test("dark morning digest is one surface and the day grid places typed calendar intervals", async ({
  page,
}) => {
  const longTitle =
    "Согласование требований к лабораторному оборудованию и графика поставок на следующий квартал";
  const meeting = (title: string, from: string, to: string) => ({
    kind: "meeting" as const,
    title,
    start: `2026-12-10T${from}:00Z`,
    end: `2026-12-10T${to}:00Z`,
  });
  const history: ChatHistory = {
    messages: [
      row(1, {
        kind: "morning",
        date: "2026-12-10",
        time_zone: "Asia/Kolkata",
        pages: [pageCard(1), pageCard(2)].map((p, i) => ({
          ...p,
          card: {
            ...p.card,
            question:
              i === 0
                ? [
                    text("Отправить материалы "),
                    { kind: "entity", id: person, label: "Ольге" },
                    text("?"),
                  ]
                : [text("Подтвердить бронирование?")],
            extra: [text("Материалы проверены · ответ ждут сегодня")],
            draft: null,
          },
        })),
        done: [
          ["Собрал список заявок на поставку", "По утреннему расписанию"],
          ["Отправил сводку по качеству", ""],
          ["Записал сроки проверки", "По согласованному правилу"],
        ].map(([action, reason]) => ({
          action: [text(action ?? "")],
          reason: [text(reason ?? "")],
          rule: "Расписание",
        })),
        day: [
          meeting("Синхронизация команды", "04:30", "05:30"),
          meeting(longTitle, "05:00", "06:00"),
          {
            kind: "free",
            start: "2026-12-10T06:00:00Z",
            end: "2026-12-10T07:00:00Z",
          },
          meeting("Лаборатория", "07:00", "08:30"),
          meeting("Приёмка", "10:00", "11:00"),
        ],
      }),
    ],
    pending_count: 2,
    next_before: null,
    cursor: "1",
  };
  await page.setViewportSize({ width: 390, height: 844 });
  await page.emulateMedia({ colorScheme: "light" });
  await page.route(/\/api\/chat\?/, (r) =>
    r.fulfill({
      json: history,
      headers: { "x-cynosure-outbox-scope": "synthetic" },
    }),
  );
  await page.route("**/api/chat/events?*", (r) =>
    r.fulfill({ contentType: "text/event-stream", body: ": idle\n\n" }),
  );
  await page.goto("/");
  const widget = page.locator(".chat-widget");
  await expect(widget).toHaveCount(1);
  await expect(widget.locator("h2")).toHaveText([
    "Решения",
    "Задачи",
    "Работа ассистента",
    "День",
  ]);
  await expect(widget.locator(".chat-deck")).toHaveCount(1);
  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
  await expect(widget).toHaveCSS("background-color", "rgb(23, 23, 23)");
  const form = page.locator(".chat-compose");
  const chip = form.getByRole("button", { name: "2 решения" });
  await expect(chip).toHaveCSS("background-color", "rgb(246, 173, 130)");
  await toggleTheme(page);
  await expect(chip).toHaveCSS("background-color", "rgb(167, 68, 18)");
  await toggleTheme(page);
  await chip.click();
  await expect(chip).toHaveCount(0);
  await expect(
    widget.getByRole("heading", { name: "Решения" }),
  ).toBeInViewport();
  await expect(
    widget.getByRole("button", { name: "Следующее" }),
  ).toBeInViewport();
  const box = async (locator: ReturnType<typeof page.locator>) => {
    const rect = await locator.boundingBox();
    if (!rect) throw new Error("Missing layout box");
    return rect;
  };
  const shell = await box(widget);
  const discuss = await box(widget.getByRole("button", { name: "Обсудить" }));
  expect(
    Math.abs(discuss.x + discuss.width / 2 - shell.x - shell.width / 2),
  ).toBeLessThan(1);
  const grid = widget.getByRole("list", { name: /Asia\/Kolkata/ });
  // Only meetings are drawn, 64px an hour; free time has no label.
  await expect(grid.getByRole("listitem")).toHaveCount(4);
  const [first, second, afterGap] = await Promise.all(
    Array.from({ length: 3 }, (_, i) => box(grid.getByRole("listitem").nth(i))),
  );
  if (!first || !second || !afterGap) throw new Error("Missing calendar boxes");
  await expect(grid.getByText("10:00", { exact: true })).toBeVisible();
  await expect(grid.getByText("10:30", { exact: true })).toBeVisible();
  expect(first.height).toBeCloseTo(64);
  expect(second.y - first.y).toBeCloseTo(32);
  expect(second.x).toBeGreaterThanOrEqual(first.x + first.width - 0.1);
  expect(afterGap.y - first.y).toBeCloseTo(160);
  expect(afterGap.width).toBeGreaterThan(first.width);
  await expect(grid.getByText("Свободно")).toHaveCount(0);
  const entry = grid.getByRole("button", { name: new RegExp(longTitle) });
  const screenshot = process.env.CYNOSURE_MORNING_SCREENSHOT;
  if (screenshot) await page.screenshot({ path: screenshot });
  const lightScreenshot = process.env.CYNOSURE_MORNING_LIGHT_SCREENSHOT;
  const decision = widget.getByRole("heading", { name: "Решения" });
  await expect(decision).toHaveAttribute("data-section", "decision");
  await expect(decision).toHaveAttribute("data-attention", "");
  await expect(decision).toHaveCSS("color", "rgb(246, 173, 130)");
  await expect(widget.getByRole("button", { name: "Ольге" })).toHaveCSS(
    "text-decoration-style",
    "dotted",
  );
  await expect(widget.getByRole("heading", { name: "День" })).toHaveCSS(
    "color",
    "rgb(127, 208, 222)",
  );
  await toggleTheme(page);
  await expect(widget).toHaveCSS("background-color", "rgb(255, 255, 255)");
  await expect(decision).toHaveCSS("color", "rgb(167, 68, 18)");
  if (lightScreenshot) await page.screenshot({ path: lightScreenshot });
  await page.setViewportSize({ width: 320, height: 700 });
  expect(
    await page.locator(".chat-thread").evaluate((el) => el.scrollWidth),
  ).toBe(320);
  expect(
    await entry
      .locator("span")
      .evaluate((el) => el.scrollWidth > el.clientWidth),
  ).toBe(true);
  await grid.getByRole("button", { name: /Синхронизация команды/ }).focus();
  await page.keyboard.press("Tab");
  await expect(entry).toBeFocused();
  await expect(entry).toHaveCSS("outline-style", "solid");
  await page.keyboard.press("Enter");
  const sheet = page.getByRole("dialog");
  await expect(sheet.getByRole("heading", { name: longTitle })).toBeVisible();
  await expect(sheet.getByText(/10:30.*11:30/)).toBeVisible();
  // The sheet slides in on first open; measure where it settles.
  await sheet.evaluate((el) =>
    Promise.all(
      // A re-render can cancel the animation; that also settles it.
      el
        .getAnimations()
        .map((a) => a.finished.catch(() => undefined)),
    ),
  );
  const bounds = await box(sheet);
  expect(bounds.y + bounds.height).toBe(700);
  await page.keyboard.press("Escape");
  await expect(entry).toBeFocused();
});
