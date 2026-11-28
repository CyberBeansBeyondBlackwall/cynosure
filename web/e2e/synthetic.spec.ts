import { expect, type Locator, type Page, test } from "@playwright/test";
import type { ChatDecision, ChatHistory } from "../generated/api";
import { href, pages } from "../src/chat-data";
import { toggleTheme } from "./theme";

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
  timezoneId: "Europe/Moscow",
});

// These scenarios share a server. The offline cases must run before the
// walkthrough approves the seeded card.
const queued = "Отправится при подключении";
const conflict = "Карточка уже изменилась. Проверьте её и выберите снова.";

async function history(page: Page): Promise<ChatHistory> {
  const response = await page.request.get("/api/chat");
  expect(response.ok()).toBeTruthy();
  return response.json();
}

async function captureOffline(page: Page, theme: string, phase: string) {
  const directory = process.env.CYNOSURE_OFFLINE_EVIDENCE;
  if (directory)
    await page.screenshot({ path: `${directory}/${theme}-${phase}.png` });
}

for (const theme of ["dark", "light"]) {
  test(`offline reload and exact approval conflict (${theme})`, async ({
    page,
    context,
  }) => {
    const approval = async () =>
      (await history(page)).messages
        .flatMap((m) =>
          pages(m.body)
            .filter((p) => p.kind === "exact_approval")
            .map((p) => ({ message: m.id, page: p.id, decision: p })),
        )
        .find((item) => item.decision.state === "pending");
    await expect.poll(approval).toBeTruthy();
    const original = await approval();
    if (!original) throw new Error("Missing mandatory exact approval fixture");
    const { message, page: id } = original;
    const target = { message, page: id, revision: original.decision.revision };
    const card = page.locator(`[data-page="${id}"]`);
    await page.goto(href(target));
    await expect(card).toHaveAttribute("data-state", "pending");
    if (theme === "light") await toggleTheme(page);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await expect
      .poll(() => page.evaluate(() => !!navigator.serviceWorker.controller))
      .toBe(true);

    await context.setOffline(true);
    const reply = `Обсуждение без сети (${theme})`;
    const messageText = `Обычное сообщение без сети (${theme})`;
    const send = async (text: string) => {
      await page.getByRole("textbox", { name: "Сообщение" }).fill(text);
      await page.getByRole("button", { name: "Отправить" }).click();
    };
    await card.getByRole("button", { name: "Обсудить" }).click();
    await expect(page.locator(".chat-reply")).toBeVisible();
    await send(reply);
    await card.getByRole("button", { name: "Да", exact: true }).click();
    await expect(card.getByText(queued)).toHaveCount(0);
    await expect(card).toHaveAttribute("data-state", "approved");
    await expect(card.locator(".chat-outcome")).toContainText(/в \d{2}:\d{2}/);
    await card.scrollIntoViewIfNeeded();
    await captureOffline(page, theme, "queued");

    const edited = `Текущая версия черновика (${theme})`;
    // APIRequestContext is a second, online client; browser traffic is offline.
    const revision = await page.request.post("/api/chat/decisions/revise", {
      data: { target, action: "edit", text: edited },
    });
    expect(revision.ok(), await revision.text()).toBeTruthy();
    expect((await approval())?.decision.revision).not.toBe(target.revision);
    const nav = await page.reload();
    expect(nav?.fromServiceWorker()).toBe(true);
    await expect(page.getByText(reply, { exact: true })).toBeVisible();
    await expect(page.locator(".chat-queued")).toHaveCount(2);
    await send(messageText);
    await expect(page.locator(".chat-queued")).toHaveCount(3);
    await expect(page.getByRole("img", { name: "доставлено" })).toHaveCount(0);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await captureOffline(page, theme, "reloaded");

    const writes: string[] = [];
    let replayed: ChatDecision | undefined;
    page.on("request", (request) => {
      if (request.method() !== "POST") return;
      const path = new URL(request.url()).pathname;
      if (path === "/api/chat") writes.push(request.postDataJSON().text);
      else if (path === "/api/chat/decisions") {
        replayed = request.postDataJSON();
        writes.push("decision");
      }
    });
    const stale = page.waitForResponse(
      (r) => r.url().endsWith("/api/chat/decisions") && r.status() === 409,
    );
    await context.setOffline(false);
    await stale;
    await expect(page.getByText(queued)).toHaveCount(0);
    await expect
      .poll(() => writes.slice())
      .toEqual([reply, "decision", messageText]);
    expect(replayed).toEqual({ target, answer: "yes" });
    await expect(card.getByText(conflict)).toBeVisible();
    await expect(card.locator(".chat-draft-text").first()).toHaveText(edited);
    await expect(card).toHaveAttribute("data-state", "pending");
    await expect(card.locator(".chat-outcome")).toHaveCount(0);
    await card.scrollIntoViewIfNeeded();
    await captureOffline(page, theme, "conflict");
    const messages = (await history(page)).messages;
    const users = messages.flatMap((m) =>
      m.body.kind === "user" ? [{ text: m.body.text, reply: m.reply_to }] : [],
    );
    expect(users.filter((m) => m.text === reply)).toEqual([
      { text: reply, reply: { message, page: id } },
    ]);
    expect(users.filter((m) => m.text === messageText)).toEqual([
      { text: messageText, reply: null },
    ]);
    expect((await approval())?.decision.receipt).toBeUndefined();
  });
}

async function capture(page: Page, card: Locator, phase: string) {
  const directory = process.env.CYNOSURE_RECEIPT_EVIDENCE;
  if (!directory) return;
  const root = page.locator("html");
  for (const theme of ["dark", "light"]) {
    if ((await root.getAttribute("data-theme")) !== theme)
      await toggleTheme(page);
    await expect(root).toHaveAttribute("data-theme", theme);
    await card.scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${directory}/app-${phase}-${theme}.png` });
  }
}

test("chat decisions use the real owners, preserve replies, refresh a stale tab, and keep Memory separate", async ({
  page,
  browser,
  baseURL,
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
  // A second device has its own outbox and can still submit a stale version.
  const staleContext = await browser.newContext({
    baseURL,
    viewport: { width: 390, height: 844 },
  });
  const stale = await staleContext.newPage();
  await stale.route("**/api/chat/events?*", (r) => r.abort());
  await stale.goto(href(tag));
  await expect(
    stale.getByRole("heading", { name: "Добавить метку «Ночная смена»?" }),
  ).toBeVisible();
  await page.goto("/");
  await expect(
    page.getByRole("banner").getByRole("button"),
  ).toHaveAccessibleName("Настройки");
  await page.getByRole("button", { name: "2 решения" }).click();
  await block(tag.message).getByRole("button", { name: "Обсудить" }).click();
  await expect(page.locator(".chat-reply")).toContainText("Добавить метку");
  await page.getByRole("textbox", { name: "Сообщение" }).fill("Да");
  await page.getByRole("button", { name: "Отправить" }).click();
  const quote = page.getByRole("link", { name: /Добавить метку/ });
  await expect(quote).toHaveAttribute("href", href(tag));
  await expect(
    page
      .getByRole("article")
      .filter({ has: quote })
      .getByRole("img", { name: /^(доставлено|прочитано)$/ }),
  ).toBeVisible();
  await quote.click();
  const approved = page.waitForResponse(
    (response) =>
      response.url().endsWith("/api/chat/decisions") &&
      response.status() === 204,
  );
  await block(tag.message)
    .getByRole("button", { name: "Да", exact: true })
    .click();
  await expect(block(tag.message).getByText("Одобрено")).toBeVisible();
  await approved;
  await stale
    .locator(`[data-page="${tag.page}"]`)
    .getByRole("button", { name: "Нет", exact: true })
    .click();
  await expect(stale.locator(".chat-queue-status")).toHaveText(conflict);
  await expect(stale.getByText("Одобрено")).toBeVisible();
  await expect(
    stale.getByRole("button", { name: "отменить", exact: true }),
  ).toHaveCount(0);
  await staleContext.close();

  const live = await browser.newPage({
    baseURL,
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
    timezoneId: "Europe/Moscow",
    serviceWorkers: "block",
  });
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
  const outcome = card.locator(".chat-outcome");
  const change = card.getByRole("button", { name: "изменить", exact: true });
  const yes = card.getByRole("button", { name: "Да", exact: true });
  const no = card.getByRole("button", { name: "Нет", exact: true });
  const ids: string[] = [];
  live.on("request", (request) => {
    if (
      request.method() === "POST" &&
      request.url().endsWith("/api/chat/decisions")
    )
      ids.push(request.headers()["x-cynosure-action-id"] ?? "");
  });
  await expect
    .poll(async () => (await state()).decision?.card.draft?.text)
    .toBe(edited);
  await live.reload();
  await expect(card.locator(".chat-draft-text").first()).toHaveText(edited);
  const editedRevision = (await state()).decision?.revision;
  const unansweredHeight = (await card.boundingBox())?.height;
  const approvedAgain = live.waitForResponse(
    (response) =>
      response.request().method() === "POST" &&
      response.url().endsWith("/api/chat/decisions"),
  );
  await yes.click();
  await expect(card).toHaveAttribute("data-state", "approved");
  expect((await card.boundingBox())?.height).toBe(unansweredHeight);
  const firstAnswer = await approvedAgain;
  expect(firstAnswer.request().postDataJSON().target.revision).toBe(
    editedRevision,
  );
  expect(firstAnswer.status()).toBe(204);
  await expect
    .poll(async () => (await state()).decision?.state)
    .toBe("approved");

  // Keep each reopen in flight while the user chooses the next action.
  async function changeTo(button: Locator, next: "approved" | "rejected") {
    let release!: () => void;
    const hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    const path = "**/api/chat/decisions/revise";
    const reopenIds: string[] = [];
    await live.route(path, async (route) => {
      reopenIds.push(route.request().headers()["x-cynosure-action-id"] ?? "");
      await hold;
      if (next === "rejected" && reopenIds.length === 1)
        return route.fulfill({ status: 503, json: {} });
      await route.continue();
    });
    try {
      await change.click();
      await expect.poll(() => reopenIds.length).toBe(1);
      await expect(card).toHaveAttribute("data-state", "pending");
      await expect(yes).toBeEnabled();
      await expect(no).toBeEnabled();
      if (next === "approved") {
        await card.getByRole("button", { name: "Обсудить" }).click();
        await expect(live.locator(".chat-reply")).toBeVisible();
        await live
          .getByRole("textbox", { name: "Сообщение" })
          .fill("Уточнение после изменения решения");
        await live.getByRole("button", { name: "Отправить" }).click();
      }
      await button.click();
      await expect(card).toHaveAttribute("data-state", next);
    } finally {
      release();
    }
    await expect.poll(async () => (await state()).decision?.state).toBe(next);
    expect(reopenIds).toHaveLength(next === "rejected" ? 2 : 1);
    expect(reopenIds[0]).toMatch(/^[a-f\d-]{36}$/);
    expect(new Set(reopenIds).size).toBe(1);
    await live.unroute(path);
  }

  await changeTo(no, "rejected");
  await live.reload();
  await expect(outcome).toHaveText("Отклонено · изменить");

  await changeTo(yes, "approved");
  for (const id of ids) expect(id).toMatch(/^[a-f\d-]{36}$/);
  expect(new Set(ids).size).toBe(3);
  await live.reload();
  await expect(card).toHaveAttribute("data-state", "approved");
  const messages = (await history(page)).messages;
  expect(
    messages.find(
      (m) =>
        m.body.kind === "user" &&
        m.body.text === "Уточнение после изменения решения",
    )?.reply_to,
  ).toEqual({
    message: approval.message,
    page: approval.page,
  });
  await expect(
    page.getByRole("button", { name: /^[0-9]+ решени/ }),
  ).toHaveCount(0);
  await expect(change).toBeVisible();
  await expect(change).toHaveCSS("clip-path", "none");
  await expect(change).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await expect(outcome).toHaveText("Выполню в 12:01 · изменить");
  const height = (await card.boundingBox())?.height;
  await expect
    .poll(async () => (await state()).decision?.change_until)
    .toBe(Date.parse("2026-12-08T12:01:00+03:00"));
  const held = (await state()).decision;
  expect(
    (await page.request.post("/_fixture/before-grace-deadline")).status(),
  ).toBe(204);
  expect((await state()).publications).toHaveLength(0);
  expect((await state()).decision?.receipt).toBeUndefined();
  await capture(live, card, "waiting");
  const advanced = await page.request.post("/_fixture/advance-grace");
  expect(advanced.status()).toBe(204);
  await expect(change).toHaveCount(0);
  await expect(outcome).toHaveText("Выполнено в 12:02");
  expect((await card.boundingBox())?.height).toBe(height);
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
  await live.close();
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
