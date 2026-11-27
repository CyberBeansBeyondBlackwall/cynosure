import { expect, test } from "@playwright/test";
import type { ChatHistory } from "../generated/api";
import { href, pages } from "../src/chat-data";

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});

test("chat decisions use the real owners, preserve replies, refresh a stale tab, and keep Memory separate", async ({
  page,
  context,
}) => {
  const initial = async () => {
    const history: ChatHistory = await (
      await page.request.get("/api/chat")
    ).json();
    return history.messages.flatMap((m) =>
      pages(m.body).map((p) => ({ message: m.id, page: p.id, kind: p.kind })),
    );
  };
  await expect
    .poll(async () => (await initial()).length)
    .toBeGreaterThanOrEqual(2);
  const links = await initial();
  const tag = links.find((p) => p.kind === "structure");
  const approval = links.find((p) => p.kind === "exact_approval");
  if (!tag || !approval) throw new Error("Missing seeded decisions");
  const block = (id: string) => page.locator(`[data-message="${id}"]`);
  const stale = await context.newPage();
  await stale.route("**/api/chat/events?*", (r) => r.abort());
  await stale.goto(href(tag));
  await expect(
    stale.getByRole("heading", { name: "Добавить метку «Ночная смена»?" }),
  ).toBeVisible();
  await page.goto("/");
  await expect(page.getByRole("link", { name: "Чат" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await page.getByRole("button", { name: "2 решения ↑" }).click();
  await block(tag.message).getByRole("button", { name: "Обсудить" }).click();
  await expect(page.locator(".chat-reply")).toContainText("Добавить метку");
  await page.getByRole("textbox", { name: "Сообщение" }).fill("Да");
  await page.getByRole("button", { name: "Отправить" }).click();
  const quote = page.getByRole("link", { name: /↩ Добавить метку/ });
  await expect(quote).toHaveAttribute("href", href(tag));
  await expect(page.getByText("доставлено", { exact: true })).toBeVisible();
  await quote.click();
  await block(tag.message)
    .getByRole("button", { name: "Да", exact: true })
    .click();
  await expect(block(tag.message).getByText("✓ Одобрено")).toBeVisible();
  await stale
    .locator(`[data-page="${tag.page}"]`)
    .getByRole("button", { name: "Нет", exact: true })
    .click();
  await expect(stale.getByRole("alert")).toHaveText("Карточка уже изменилась.");
  await expect(stale.getByText("✓ Одобрено")).toBeVisible();
  await expect(
    stale.getByRole("button", { name: "отменить", exact: true }),
  ).toHaveCount(0);
  await stale.close();

  const live = await context.newPage();
  await live.goto(href(approval));
  await expect(live.locator(`[data-page="${approval.page}"]`)).toHaveAttribute(
    "data-state",
    "pending",
  );
  await block(approval.message)
    .getByRole("button", { name: "Да", exact: true })
    .click();
  await expect(live.locator(`[data-page="${approval.page}"]`)).toHaveAttribute(
    "data-state",
    "approved",
  );
  await expect(page.getByRole("button", { name: /решени.* ↑/ })).toHaveCount(0);
  await expect(
    live.getByRole("button", { name: "изменить", exact: true }),
  ).toBeVisible();
  const advanced = await page.request.post("/_fixture/advance-grace");
  expect(advanced.status()).toBe(204);
  await expect(
    live.getByRole("button", { name: "изменить", exact: true }),
  ).toHaveCount(0);
  const result = await page.request.get(
    "/api/memory/entities?q=night-shift%40example.invalid",
  );
  const {
    ids: [entity],
  } = await result.json();
  await page.goto(`/#memory?entity=${entity}`);
  const saved = page
    .getByRole("listitem")
    .filter({ hasText: "Запуск: synthetic-contact-review" });
  await expect(async () => {
    await page.getByRole("button", { name: "Обновить историю" }).click();
    await expect(saved).toBeVisible({ timeout: 500 });
  }).toPass({ timeout: 5000 });
  await expect(
    saved.getByText("night-shift@example.invalid", { exact: true }),
  ).toBeVisible();
  await saved
    .getByRole("button", { name: "Источник: demo/handoff#2", exact: true })
    .click();
  await expect(
    saved.getByText(/Синтетическая запись передачи смены/),
  ).toBeVisible();
});
