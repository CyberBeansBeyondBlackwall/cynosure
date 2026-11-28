import { expect, type Page, test } from "@playwright/test";
import type { ChatHistory, ChatMessage, EntityProfile } from "../generated/api";

const targetId = "00000000-0000-4000-8000-000000000011";
const noticeId = "00000000-0000-4000-8000-000000000012";
const personId = "00000000-0000-4000-8000-000000000013";
const question = "Выступить на конференции 18 февраля?";
const person = "Анна Тестова";
const serverText = "HTTP 502 Synthetic gateway details";
const target: ChatMessage = {
  id: targetId,
  position: "1",
  at_ms: "1796882400000",
  body: {
    kind: "decisions",
    pages: [
      {
        id: "test-page",
        revision: 1,
        state: "closed",
        kind: "exact_approval",
        previous_drafts: [],
        undoable: false,
        card: {
          question: [{ kind: "text", text: question }],
          extra: null,
          draft: null,
          yes_label: "Да",
          no_label: "Нет",
        },
      },
    ],
  },
  reply_to: null,
  read_by_user: true,
};
const history: ChatHistory = {
  messages: [
    target,
    {
      id: noticeId,
      position: "2",
      at_ms: "1796882400000",
      body: {
        kind: "service",
        text: [
          { kind: "text", text: "Решение о конференции закрыто. " },
          { kind: "entity", id: personId, label: person },
        ],
      },
      reply_to: { message: targetId, page: "test-page" },
      read_by_user: true,
    },
  ],
  next_before: null,
  cursor: "2",
  pending_count: 0,
};
async function mockChat(page: Page) {
  await page.route(/\/api\/chat\?/, (route) =>
    route.fulfill({
      headers: { "x-cynosure-outbox-scope": "synthetic" },
      json: history,
    }),
  );
  await page.route("**/api/chat/events?*", (route) =>
    route.fulfill({ contentType: "text/event-stream", body: ": idle\n\n" }),
  );
}

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});

test("a linked decision quietly opens after gateway retries", async ({
  page,
}) => {
  await mockChat(page);
  let attempts = 0;
  await page.route(`**/api/chat/messages/${targetId}?*`, (route) => {
    attempts++;
    if (attempts < 3)
      return route.fulfill({
        status: attempts === 1 ? 502 : 503,
        json: { error: serverText },
      });
    return route.fulfill({
      json: {
        ...target,
        body: {
          kind: "assistant",
          text: [{ kind: "text", text: "Загруженная карточка" }],
        },
      },
    });
  });
  await page.goto("/");
  const notice = page.locator(`[data-message="${noticeId}"]`);
  await notice.getByRole("link", { name: question }).click();
  await expect(notice.getByRole("status")).toHaveText(
    "Не получилось открыть, пробую ещё раз…",
  );
  await expect(page.getByText("Загруженная карточка")).toBeVisible();
  expect(attempts).toBe(3);
  await expect(notice.getByRole("status")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByText(serverText)).toHaveCount(0);
});

test("a failed linked decision keeps its feedback beside the link", async ({
  page,
}) => {
  await mockChat(page);
  let attempts = 0;
  await page.route(`**/api/chat/messages/${targetId}?*`, (route) => {
    attempts++;
    if (attempts === 1) return route.abort("failed");
    return route.fulfill({ status: 504, json: { error: serverText } });
  });
  await page.goto("/");
  const notice = page.locator(`[data-message="${noticeId}"]`);
  await notice.getByRole("link", { name: question }).click();
  await expect(notice.getByRole("status")).toHaveText(
    "Не получилось открыть. Попробуйте ещё раз.",
  );
  expect(attempts).toBe(3);
  await expect(page.locator(".chat-compose").getByRole("status")).toHaveCount(
    0,
  );
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByText(serverText)).toHaveCount(0);
});

test("a sheet read survives a transient failure without an error box", async ({
  page,
}) => {
  await mockChat(page);
  let attempts = 0;
  const profile: EntityProfile = {
    id: personId,
    kind: "person",
    name: { text: person, source: "synthetic" },
    role: { text: "Координатор", source: "synthetic" },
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
  };
  await page.route("**/api/entity-profile?*", (route) => {
    attempts++;
    return attempts === 1
      ? route.fulfill({ status: 503, json: { error: serverText } })
      : route.fulfill({ json: profile });
  });
  await page.goto("/");
  await page.getByRole("button", { name: person }).click();
  const sheet = page.getByRole("dialog");
  await expect(sheet.getByRole("heading", { name: person })).toBeVisible();
  await expect(sheet.getByText("Координатор")).toBeVisible();
  expect(attempts).toBe(2);
  await expect(sheet.getByRole("alert")).toHaveCount(0);
  await expect(sheet.getByText(serverText)).toHaveCount(0);
});
