import { expect, test } from "@playwright/test";
import type { AssistantWork, ChatHistory } from "../generated/api";

for (const theme of ["dark", "light"] as const) {
  test(`work report links, shutter and plan at 390×844 in ${theme}`, async ({
    page,
  }) => {
    const text = (value: string) => [{ kind: "text" as const, text: value }];
    const scenario = {
      title: "Контроль поручений",
      local_reminder: true,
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
      plan: [
        {
          id: "schedule",
          at: "2026-12-10T11:50:00Z",
          label: "Проверить поручения и сроки",
          state: "due",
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
    await page.route(/\/api\/chat\?/, (r) => r.fulfill({ json: history }));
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
    if (theme === "light")
      await page.getByRole("button", { name: "Светлая тема" }).click();
    const section = page.locator(".assistant-work");
    await expect(section.getByText("14:50")).toBeVisible();
    await expect(section.getByText("Время наступило ·")).toBeVisible();
    await expect(section.locator(".work-plan .work-mark")).toHaveText("14:50");
    await expect(section.getByRole("button", { name: person.name })).toHaveCSS(
      "text-decoration-style",
      "dotted",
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
    await dialog.locator("summary").click();
    await expect(
      dialog.getByRole("button", { name: "Изменить", exact: true }),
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
    await section.getByRole("button", { name: scenario.title }).click();
    await expect(
      dialog.getByRole("heading", { name: scenario.title }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    const composer = page.locator(".chat-compose input");
    await composer.fill("/работа");
    await composer.press("Enter");
    await expect(section).toHaveCount(2);
    await expect(section.last().getByText("14:50")).toBeVisible();
    expect(
      await page.locator(".chat-thread").evaluate((el) => el.scrollWidth),
    ).toBe(390);
  });
}
