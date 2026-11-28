import { expect, test } from "@playwright/test";
import type { ChatHistory, TodoStatus, TodoView } from "../generated/api";

test("dropped task text is struck through and pending ticks can be reversed", async ({
  page,
}) => {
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
  const scope = (await page.request.get("/api/chat")).headers()[
    "x-cynosure-outbox-scope"
  ];
  if (!scope) throw new Error("Missing synthetic fixture outbox scope");
  await page.route("**/api/chat/events?*", (route) => route.abort());
  await page.route(/\/api\/chat\?/, (route) =>
    route.fulfill({
      headers: { "x-cynosure-outbox-scope": scope },
      json: history,
    }),
  );
  const writes: { id: string; from: TodoStatus; to: TodoStatus }[] = [];
  let release!: () => void;
  const hold = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/todo", async (route) => {
    const request = route.request();
    if (request.method() === "POST") {
      const update = request.postDataJSON() as (typeof writes)[number];
      writes.push(update);
      await hold;
      const task = view.actions.find((row) => row.id === update.id);
      if (!task || task.status !== update.from)
        return route.fulfill({ status: 409 });
      task.status = update.to;
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ json: view });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");

  const tasks = page.locator(`#todo-${id}`);
  const dropped = tasks.locator('.todo-row[data-state="dropped"] .todo-body');
  await expect(dropped).toContainText("Ответить на письмо");
  await expect(dropped).toContainText("Нужен ответ руководителя");
  await expect(dropped).toHaveCSS("text-decoration-line", "line-through");
  await expect(
    tasks.locator('.todo-row[data-state="done"] .todo-body'),
  ).toHaveCSS("text-decoration-line", "none");

  const task = tasks
    .locator(".todo-row")
    .filter({ hasText: "Проверить ответ" });
  try {
    await task.getByRole("checkbox", { name: "Снять отметку" }).click();
    await expect(task).toHaveAttribute("data-state", "open");
    await task.getByRole("checkbox", { name: "Отметить сделанным" }).click();
    await expect(task).toHaveAttribute("data-state", "done");
  } finally {
    release();
  }
  await expect
    .poll(() => writes.slice())
    .toEqual([
      { id: "second", from: "done", to: "open" },
      { id: "second", from: "open", to: "done" },
    ]);
  await expect
    .poll(() => view.actions.find((row) => row.id === "second")?.status)
    .toBe("done");
  await page.reload();
  await expect(task).toHaveAttribute("data-state", "done");
});
