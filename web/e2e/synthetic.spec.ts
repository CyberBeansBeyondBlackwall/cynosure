import { expect, type Locator, type Page, test } from "@playwright/test";
import type { ChatHistory } from "../generated/api";
import { href, pages } from "../src/chat-data";

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
  timezoneId: "Europe/Moscow",
});

async function capture(page: Page, card: Locator, phase: string) {
  const directory = process.env.CYNOSURE_RECEIPT_EVIDENCE;
  if (!directory) return;
  const root = page.locator("html");
  for (const theme of ["dark", "light"]) {
    if ((await root.getAttribute("data-theme")) !== theme)
      await page.locator("button.theme-toggle").click();
    await expect(root).toHaveAttribute("data-theme", theme);
    await card.scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${directory}/app-${phase}-${theme}.png` });
  }
}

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
  await page.getByRole("button", { name: "2 решения" }).click();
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
  await expect(block(tag.message).getByText("Одобрено")).toBeVisible();
  await stale
    .locator(`[data-page="${tag.page}"]`)
    .getByRole("button", { name: "Нет", exact: true })
    .click();
  await expect(stale.getByRole("alert")).toHaveText("Карточка уже изменилась.");
  await expect(stale.getByText("Одобрено")).toBeVisible();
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
  const card = live.locator(`[data-page="${approval.page}"]`);
  const edited =
    "Уточнение для обсерватории «Астра»: проверить ночной контакт.";
  await card
    .getByRole("button", { name: "редактировать", exact: true })
    .click();
  await live.getByRole("textbox", { name: "Текст сообщения" }).fill(edited);
  await live.getByRole("button", { name: "Сохранить правку" }).click();
  await expect(card.locator(".chat-draft-text").first()).toHaveText(edited);
  const state = async () => {
    const history: ChatHistory = await (
      await page.request.get("/api/chat")
    ).json();
    const decision = history.messages
      .flatMap((m) => pages(m.body))
      .find((p) => p.id === approval.page);
    const publications = history.messages.filter(
      (m) =>
        m.body.kind === "assistant" &&
        m.body.text.some(
          (part) => part.kind === "text" && part.text === edited,
        ),
    );
    return { decision, publications };
  };
  await card.getByRole("button", { name: "Да", exact: true }).click();
  await expect(live.locator(`[data-page="${approval.page}"]`)).toHaveAttribute(
    "data-state",
    "approved",
  );
  await expect(
    page.getByRole("button", { name: /^[0-9]+ решени/ }),
  ).toHaveCount(0);
  await expect(
    live.getByRole("button", { name: "изменить", exact: true }),
  ).toBeVisible();
  await expect(
    live.getByRole("button", { name: "изменить", exact: true }),
  ).toHaveCSS("clip-path", /^polygon/);
  await expect(card.locator(".chat-outcome")).toContainText("Выполню в 12:01");
  const held = (await state()).decision;
  expect(held?.change_until).toBe(Date.parse("2026-12-08T12:01:00+03:00"));
  expect(
    (await page.request.post("/_fixture/before-grace-deadline")).status(),
  ).toBe(204);
  expect((await state()).publications).toHaveLength(0);
  expect((await state()).decision?.receipt).toBeUndefined();
  await capture(live, card, "waiting");
  const advanced = await page.request.post("/_fixture/advance-grace");
  expect(advanced.status()).toBe(204);
  await expect(
    live.getByRole("button", { name: "изменить", exact: true }),
  ).toHaveCount(0);
  await expect(card.locator(".chat-outcome")).toHaveText(
    `Опубликовано в чате: ${edited} · без внешней отправки · 12:02`,
  );
  const completed = await state();
  expect(completed.publications).toHaveLength(1);
  expect(completed.decision?.receipt).toEqual({
    kind: "completed",
    action: `Опубликовано в чате: ${edited} · без внешней отправки`,
    at_ms: Date.parse("2026-12-08T12:02:00+03:00"),
  });
  expect(Number(completed.publications[0]?.at_ms)).toBe(
    Date.parse("2026-12-08T12:02:00+03:00"),
  );
  const staleReopen = await page.request.post("/api/chat/decisions/revise", {
    data: {
      action: "reopen",
      target: {
        message: approval.message,
        page: approval.page,
        revision: held?.revision,
      },
    },
  });
  expect(staleReopen.status()).toBe(409);
  await capture(live, card, "completed");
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
