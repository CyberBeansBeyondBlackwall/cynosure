import { expect, test } from "@playwright/test";
import type { AssistantWork, ChatHistory } from "../generated/api";
import { toggleTheme } from "./theme";

for (const theme of ["dark", "light"] as const) {
  test(`synthetic work report links, bulk groups and plan at 390×844 in ${theme}`, async ({
    page,
  }) => {
    const text = (value: string) => [{ kind: "text" as const, text: value }];
    const scenario = {
      title: "Контроль поручений",
      name: "deadline-control",
      rule_revision: "synthetic",
    };
    const person = { id: "p-1", name: "Сотрудник 1" };
    const report: AssistantWork = {
      time_zone: "Europe/Moscow",
      mail: [
        {
          id: "effect",
          action: text("Записано локальное напоминание"),
          note: text("Письмо не отправлялось"),
          scenario,
          mail: { person, subject: "Срок поставки", source: "synthetic" },
        },
      ],
      other: [],
      statuses: Array.from({ length: 4 }, (_, i) => ({
        person: { id: `p-${i + 1}`, name: `Сотрудник ${i + 1}` },
        action: text("Получен статус"),
      })),
      archived: { Рассылки: 2 },
      folded: [],
      plan: [
        {
          id: "schedule",
          at: "2026-12-10T11:50:00Z",
          label: "Проверю поручения и сроки",
          done_label: "Проверил поручения и сроки",
          state: "triggered",
          scenario,
        },
        {
          id: "later",
          at: "2099-12-10T15:00:00Z",
          label: "Соберу утреннюю сводку",
          done_label: "Собрал утреннюю сводку",
          state: "planned",
          scenario,
        },
      ],
    };
    const history: ChatHistory = {
      cursor: "1",
      next_before: null,
      pending_count: 0,
      messages: [
        {
          id: "morning",
          position: "1",
          at_ms: "1796882400000",
          read_by_user: true,
          reply_to: null,
          body: {
            kind: "morning",
            date: "2026-12-10",
            time_zone: report.time_zone,
            pages: [],
            done: [],
            day: [],
          },
        },
      ],
    };
    await page.setViewportSize({ width: 390, height: 844 });
    await page.route(/\/api\/chat\?/, (r) =>
      r.fulfill({
        json: history,
        headers: { "x-cynosure-outbox-scope": "synthetic" },
      }),
    );
    await page.route("**/api/chat/events?*", (r) =>
      r.fulfill({ contentType: "text/event-stream", body: ": idle\n\n" }),
    );
    await page.route("**/api/assistant-work?*", (r) =>
      r.fulfill({ json: report }),
    );
    await page.route("**/api/assistant-work/conversation/synthetic", (r) =>
      r.fulfill({
        json: {
          sender: person.name,
          received: "2026-12-09 17:30",
          body: "Срок поставки изменился.",
        },
      }),
    );
    await page.goto("/");
    if (theme === "light") await toggleTheme(page);
    const section = page.locator(".assistant-work");
    // The run was triggered: the plan item reads in the past tense.
    const plan = section.locator(".work-plan").first();
    const later = section.locator(".work-plan").nth(1);
    await expect(later).not.toHaveAttribute("data-past");
    await expect(later.getByText("Соберу утреннюю сводку")).toBeVisible();
    await expect(later.locator(".work-mark")).toHaveText("18:00");
    await expect(plan).toHaveAttribute("data-past", "");
    await expect(plan.getByText("Проверил поручения и сроки")).toBeVisible();
    await expect(plan.getByText("Проверю поручения и сроки")).toHaveCount(0);
    await expect(plan.locator(".work-mark svg.chat-icon")).toBeVisible();
    await expect(plan.locator(".work-mark")).toHaveAttribute("title", "14:50");
    await expect(section.getByRole("button", { name: person.name })).toHaveCSS(
      "text-decoration-style",
      "dashed",
    );
    await expect(
      section.getByRole("button", { name: "Срок поставки" }),
    ).toHaveCSS("text-decoration-style", "solid");
    await section.getByRole("button", { name: person.name }).click();
    const dialog = page.getByRole("dialog");
    await expect(
      dialog.getByRole("heading", { name: person.name }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await section.getByRole("button", { name: "Срок поставки" }).click();
    await expect(dialog.getByText("Срок поставки изменился.")).toBeVisible();
    await expect(dialog.getByText("Письмо не отправлялось")).toBeVisible();
    await expect(
      dialog.getByRole("button", { name: "Открыть сценарий" }),
    ).toBeHidden();
    const frame = await dialog.boundingBox();
    const handle = dialog.locator(".chat-sheet-handle");
    const handleTop = (await handle.boundingBox())?.y;
    await dialog.locator("summary").click();
    expect(await dialog.boundingBox()).toEqual(frame);
    expect((await handle.boundingBox())?.y).toBe(handleTop);
    await expect(dialog.locator(".chat-sheet-scroll")).toHaveCSS(
      "overflow-y",
      "auto",
    );
    await expect(
      dialog.getByRole("button", { name: "Открыть сценарий", exact: true }),
    ).toBeVisible();
    await expect(dialog.getByRole("button", { name: /отменить/i })).toHaveCount(
      0,
    );
    await page.keyboard.press("Escape");
    await expect(
      section.getByText("4 статуса от команды, 2 письма — в архив"),
    ).toBeVisible();
    await section.getByRole("button", { name: "Остальное" }).click();
    await expect(
      dialog.getByRole("button", { name: "Сотрудник 4" }),
    ).toBeHidden();
    await dialog.getByText("ещё 1").click();
    await expect(
      dialog.getByRole("button", { name: "Сотрудник 4" }),
    ).toBeVisible();
    await expect(dialog.getByText("Рассылки · 2")).toBeVisible();
    await page.keyboard.press("Escape");
    await section.getByRole("button", { name: scenario.title }).first().click();
    await expect(
      dialog.getByRole("heading", { name: scenario.title }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    expect(
      await page.locator(".chat-thread").evaluate((el) => el.scrollWidth),
    ).toBe(390);
  });
}

// No intercepted routes: exercise POST, chat event replay, history and saved report.
test("one durable Assistant Work widget per /работа in the thread", async ({
  page,
}) => {
  await page.goto("/");
  const composer = page.locator(".chat-compose input");
  await expect(composer).toBeEnabled();
  const results = page.locator(
    "article:not(:has(.chat-morning)) .assistant-work",
  );
  const commands = page
    .locator("article.chat-user .chat-text")
    .getByText("/работа", { exact: true });
  const before = await results.count();
  const beforeCommands = await commands.count();
  const saved = [];
  for (let n = 1; n <= 2; n++) {
    await composer.fill("/работа");
    await composer.press("Enter");
    await expect(commands).toHaveCount(beforeCommands + n);
    await expect(results).toHaveCount(before + n);
    const widget = results.last();
    await expect(widget.getByText("Сделаю сегодня")).toBeVisible();
    const row = widget.locator("xpath=ancestor::article");
    const id = await row.getAttribute("data-message");
    expect(id).toBeTruthy();
    await expect(
      row
        .locator("xpath=preceding-sibling::article[1]")
        .getByText("/работа", { exact: true }),
    ).toBeVisible();
    saved.push({ id, text: await widget.innerText() });
  }
  expect(saved[0]?.id).not.toBe(saved[1]?.id);
  await page.reload();
  await expect(commands).toHaveCount(beforeCommands + 2);
  await expect(results).toHaveCount(before + 2);
  for (const { id, text } of saved) {
    const widget = page.locator(`#chat-${id} .assistant-work`);
    await expect(widget).toHaveText(text, { useInnerText: true });
    await expect(widget.getByRole("button", { name: /отменить/i })).toHaveCount(
      0,
    );
  }
});
