import { expect, test } from "@playwright/test";
import type {
  ChatDecision,
  ChatHistory,
  ChatMessage,
  DecisionPage,
  EntityProfile,
} from "../generated/api";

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
      json: history(new URL(r.request().url()).searchParams.has("before")),
    }),
  );
  await page.route("**/api/chat/events?*", (r) => r.abort());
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
      role: null,
      facts: [{ text: "Подтверждённый факт", source: "synthetic" }],
      related: [],
      related_truncated: false,
    };
    return r.fulfill({ json: data });
  });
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
  await expect(dialog.getByText("Подтверждённый факт")).toBeVisible();
  await expect(dialog.getByText("Связано")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Закрыть" }).click();
  await visible().getByRole("button", { name: "Да", exact: true }).click();
  await expect(visible()).toHaveAttribute("data-state", "approved");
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
  await visible().getByRole("button", { name: "Нет", exact: true }).click();
  await expect(visible()).toHaveAttribute("data-state", "rejected");
  await expect(visible()).toHaveAttribute("data-page", "p2");
  expect(await height()).toBe(max);
  await deck.getByRole("button", { name: "Предыдущее" }).click();
  await expect(visible()).toHaveAttribute("data-page", "p1");
  expect(requests.map((r) => r.answer)).toEqual(["yes", "no"]);
  await page.getByText("Синтетический отчёт", { exact: true }).click();
  await expect(dialog.getByText("Тестовое правило")).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: /Отменить|Изменить/ }),
  ).toHaveCount(0);
});
