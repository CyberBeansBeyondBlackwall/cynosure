import { expect, test } from "@playwright/test";
import type { ChatHistory, TodoView } from "../generated/api";

test("dropping a task strikes its title and why text", async ({ page }) => {
  const id = "00000000-0000-4000-8000-000000000001";
  const history: ChatHistory = {
    messages: [
      {
        id,
        position: "1",
        at_ms: "1796882400000",
        body: {
          kind: "morning",
          date: "2026-12-10",
          time_zone: "Europe/Moscow",
          pages: [],
          done: [],
          day: [],
        },
        reply_to: null,
        read_by_user: true,
      },
    ],
    next_before: null,
    cursor: "1",
    pending_count: 0,
  };
  const view: TodoView = {
    active: 0,
    mail: [],
    actions: [
      {
        id: "example",
        source: "synthetic",
        why: "Нужен ответ руководителя",
        status: "dropped",
        carried: null,
        content: { kind: "action", title: "Ответить на письмо", entity: null },
      },
      {
        id: "second",
        source: "synthetic",
        why: "Второе письмо",
        status: "done",
        carried: null,
        content: { kind: "action", title: "Проверить ответ", entity: null },
      },
    ],
    monday: [],
    waiting: [],
    overflow: 0,
  };
  await page.route(/\/api\/chat\?/, (route) =>
    route.fulfill({
      headers: { "x-cynosure-outbox-scope": "synthetic" },
      json: history,
    }),
  );
  await page.route("**/api/todo", (route) => route.fulfill({ json: view }));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");

  const tasks = page.locator("#todo-" + id);
  const dropped = tasks.locator('.todo-row[data-state="dropped"] .todo-body');
  await expect(dropped).toContainText("Ответить на письмо");
  await expect(dropped).toContainText("Нужен ответ руководителя");
  await expect(dropped).toHaveCSS("text-decoration-line", "line-through");
  await expect(
    tasks.locator('.todo-row[data-state="done"] .todo-body'),
  ).toHaveCSS("text-decoration-line", "none");
});
