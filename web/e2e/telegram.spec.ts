import { expect, type Page, test } from "@playwright/test";
import type {
  ChatHistory,
  ChatMessage,
  DecisionPage,
  EntityProfile,
} from "../generated/api";

test.use({
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
});

const init = "auth_date=1&user=%7B%22id%22%3A123%7D&hash=synthetic-signed-data";
const uuid = (n: number) =>
  `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const id = uuid(1);
const card = uuid(3);
const parent = uuid(4);
const child = uuid(5);
const compact = (s: string) => s.replaceAll("-", "");
const start = `m_${compact(id)}_p_${compact(card)}`;
const line = (text: string) => ({ text, source: "synthetic" });
const makeCard = (id: string, label: string): DecisionPage => ({
  id,
  revision: 1,
  state: "pending",
  kind: "draft_review",
  previous_drafts: [],
  undoable: false,
  card: {
    question: [{ kind: "entity", id: parent, label }],
    extra: null,
    draft: { caption: [], text: "Тестовый черновик" },
    yes_label: "Да",
    no_label: "Нет",
  },
});
const message: ChatMessage = {
  id,
  position: "1",
  at_ms: "1796882400000",
  read_by_user: true,
  reply_to: null,
  body: {
    kind: "decisions",
    pages: [
      makeCard(uuid(2), "Первая карточка"),
      makeCard(card, "Нужная карточка"),
    ],
  },
};
const history: ChatHistory = {
  messages: [message],
  next_before: null,
  cursor: "2",
  pending_count: 2,
};
const profile = (nested: boolean): EntityProfile => ({
  id: nested ? child : parent,
  kind: "person",
  name: line(nested ? "Вложенный профиль" : "Первый профиль"),
  role: null,
  relationship: null,
  email: null,
  start: null,
  end: null,
  details: [],
  focus: [],
  agent_note: null,
  facts: [],
  related: nested
    ? []
    : [
        {
          kind: "person",
          id: child,
          title: line("Вложенный профиль"),
          due: null,
          status: null,
          waiting: null,
          relation_sources: [],
        },
      ],
  related_truncated: false,
});

async function bridge(page: Page, legacy = false) {
  await page.route("https://telegram.org/js/telegram-web-app.js", (r) =>
    r.fulfill({
      contentType: "application/javascript",
      body: `{
      const events = new Map();
      const app = { initData: ${JSON.stringify(init)}, initDataUnsafe: { start_param: 'm_${compact(uuid(99))}', user: { id: 99 } }, colorScheme: 'light', ready() {} };
      window.Telegram = { WebApp: app };
      window.telegramTest = { call: (name) => events.get(name)?.(), shown: false, count: () => events.size };
      if (!${legacy}) Object.assign(app, {
        viewportStableHeight: 760,
        safeAreaInset: { top: 21, bottom: 19, left: 5, right: 7 },
        contentSafeAreaInset: { top: 40, bottom: 11, left: 3, right: 5 },
        onEvent(name, cb) { events.set(name, cb); },
        offEvent(name, cb) { if (events.get(name) === cb) events.delete(name); },
        BackButton: {
          onClick(cb) { events.set('back', cb); }, offClick(cb) { app.offEvent('back', cb); },
          show() { window.telegramTest.shown = true; }, hide() { window.telegramTest.shown = false; },
        },
      });
    }`,
    }),
  );
}

async function api(page: Page, prefix: string) {
  await page.route(
    (url) => url.pathname.startsWith(`${prefix}/api/`),
    async (r) => {
      const url = new URL(r.request().url());
      if (prefix)
        expect(await r.request().headerValue("cookie")).toContain(
          "synthetic_session=opaque",
        );
      switch (url.pathname.slice(prefix.length)) {
        case "/api/chat/automation":
          return r.fulfill({ contentType: "application/json", body: "null" });
        case "/api/assistant-profile":
          return r.fulfill({ status: 404, json: { error: "not provisioned" } });
        case "/api/assistant-name":
          return r.fulfill({ json: { name: "Сайя" } });
        case "/api/chat":
          return r.fulfill({
            json: history,
            headers: { "x-cynosure-outbox-scope": "synthetic" },
          });
        case `/api/chat/messages/${id}`:
          return r.fulfill({ json: message });
        case "/api/chat/events":
          return r.fulfill({
            contentType: "text/event-stream",
            body: ": idle\n\n",
          });
        case "/api/entity-profile":
          return r.fulfill({
            json: profile(url.searchParams.get("id") === child),
          });
        default:
          return r.fulfill({ json: [] });
      }
    },
  );
}
const cookie = {
  "set-cookie":
    "synthetic_session=opaque; Path=/telegram/; HttpOnly; SameSite=Strict",
};
const bridgeCall = (page: Page, name: string) =>
  page.evaluate((name) => {
    const w = window as unknown as {
      telegramTest: {
        call(name: string): void;
        shown: boolean;
        count(): number;
      };
    };
    w.telegramTest.call(name);
    return { shown: w.telegramTest.shown, count: w.telegramTest.count() };
  }, name);

test("Telegram waits for same-origin session, then scopes assets, SSE and linked card", async ({
  page,
  context,
}) => {
  await bridge(page);
  await api(page, "/telegram");
  const paths: string[] = [];
  page.on("request", (r) => paths.push(new URL(r.url()).pathname));
  let release = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/telegram/session", async (r) => {
    const req = r.request();
    expect(req.method()).toBe("POST");
    expect(req.postDataJSON()).toEqual({ init_data: init });
    expect(await req.headerValue("origin")).toBe(new URL(req.url()).origin);
    await gate;
    await r.fulfill({ json: { start_param: start }, headers: cookie });
  });
  const bootstrap = page.waitForRequest("**/telegram/session");
  await page.goto("/telegram/?chat=untrusted&page=untrusted");
  await bootstrap;
  expect(paths.filter((p) => p.includes("/api/"))).toEqual([]);
  await expect(page.locator("#app")).toBeEmpty();
  const target = page.waitForRequest(`**/telegram/api/chat/messages/${id}?*`);
  release();
  const link = new URL((await target).url());
  expect(Object.fromEntries(link.searchParams)).toEqual({ page: card });
  await expect(
    page.getByRole("button", { name: "Нужная карточка" }),
  ).toBeVisible();
  expect(paths).toContain("/telegram/api/chat/events");
  expect(paths.some((p) => p.startsWith("/telegram/fonts/"))).toBe(true);
  expect(
    paths
      .filter((p) => p !== "/js/telegram-web-app.js")
      .every((p) => p.startsWith("/telegram/")),
  ).toBe(true);
  expect(await context.cookies()).toEqual([
    expect.objectContaining({
      name: "synthetic_session",
      httpOnly: true,
      path: "/telegram/",
    }),
  ]);
  expect(
    await page.evaluate(async () => ({
      storage: [localStorage.length, sessionStorage.length],
      workers: (await navigator.serviceWorker.getRegistrations()).length,
    })),
  ).toEqual({ storage: [0, 0], workers: 0 });
});

test("session denial renders only the safe message, even with unsigned navigation", async ({
  page,
}) => {
  await bridge(page);
  const data: string[] = [];
  page.on("request", (r) => {
    if (new URL(r.url()).pathname.includes("/api/")) data.push(r.url());
  });
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ status: 403, json: { error: "do not display this" } }),
  );
  await page.goto("/telegram/?chat=untrusted#memory");
  await expect(page.locator("#app")).toHaveText(
    "Не удалось открыть Cynosure. Откройте приложение из бота в Telegram.",
  );
  expect(data).toEqual([]);
});

test("Telegram theme, safe viewport and native back reuse the nested sheet", async ({
  page,
}) => {
  await bridge(page);
  await api(page, "/telegram");
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ json: { start_param: null }, headers: cookie }),
  );
  await page.goto("/telegram/");
  await expect(
    page.getByRole("button", { name: "Первая карточка" }),
  ).toBeVisible();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.locator("#app")).toHaveCSS("padding", "61px 12px 30px 8px");
  const footer = page.locator(".chat-compose");
  expect((await footer.boundingBox())?.x).toBe(8);
  await expect(footer).toHaveCSS("padding-bottom", "12px");
  await expect(page.locator("#app")).toHaveCSS("height", "760px");
  expect((await bridgeCall(page, "unused")).shown).toBe(false);
  await page.getByRole("button", { name: "Настройки" }).click();
  const settings = page.getByRole("dialog", { name: "Настройки" });
  await expect(settings.getByText("Telegram Mini App")).toBeVisible();
  await expect(
    settings.getByRole("button", { name: "Светлая тема" }),
  ).toHaveCount(0);
  await bridgeCall(page, "back");
  await expect(settings).toHaveCount(0);
  await page.getByRole("button", { name: "Первая карточка" }).click();
  const dialog = page.getByRole("dialog");
  await expect(
    dialog.getByRole("heading", { name: "Первый профиль" }),
  ).toBeVisible();
  await dialog.getByText("Подробнее", { exact: true }).click();
  await dialog.getByRole("button", { name: "Вложенный профиль" }).click();
  await expect(
    dialog.getByRole("heading", { name: "Вложенный профиль" }),
  ).toBeVisible();
  const first = await dialog.boundingBox();
  expect(first?.x).toBe(8);
  expect(first && first.y + first.height).toBeCloseTo(730, 0);
  await page.evaluate(() => {
    const w = window as unknown as {
      Telegram: {
        WebApp: {
          colorScheme: string;
          viewportStableHeight: number;
          contentSafeAreaInset: { bottom: number };
        };
      };
    };
    w.Telegram.WebApp.colorScheme = "dark";
    w.Telegram.WebApp.viewportStableHeight = 620;
    w.Telegram.WebApp.contentSafeAreaInset.bottom = 21;
  });
  await bridgeCall(page, "themeChanged");
  await bridgeCall(page, "viewportChanged");
  await bridgeCall(page, "contentSafeAreaChanged");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
  await expect(page.locator("#app")).toHaveCSS("height", "620px");
  const nested = await dialog.boundingBox();
  expect(nested && nested.y + nested.height).toBeCloseTo(580, 0);
  expect(await bridgeCall(page, "back")).toEqual({ shown: true, count: 5 });
  await expect(
    dialog.getByRole("heading", { name: "Первый профиль" }),
  ).toBeVisible();
  expect((await bridgeCall(page, "back")).shown).toBe(false);
  await expect(dialog).toHaveCount(0);
  await page.evaluate(() =>
    window.dispatchEvent(new PageTransitionEvent("pagehide")),
  );
  expect(await bridgeCall(page, "back")).toEqual({ shown: false, count: 0 });
});

test("legacy Telegram ignores invalid server target and browser query", async ({
  page,
}) => {
  await bridge(page, true);
  await api(page, "/telegram");
  const targets: string[] = [];
  page.on("request", (r) => {
    if (new URL(r.url()).pathname.startsWith("/telegram/api/chat/messages/"))
      targets.push(r.url());
  });
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ json: { start_param: `${start}/invalid` }, headers: cookie }),
  );
  await page.goto("/telegram/?chat=untrusted");
  await expect(
    page.getByRole("button", { name: "Первая карточка" }),
  ).toBeVisible();
  expect(targets).toEqual([]);
});

test("ordinary phone browser keeps root API, theme toggle and shell; Telegram stays offline-disabled", async ({
  page,
  context,
}) => {
  await api(page, "");
  const paths: string[] = [];
  page.on("request", (r) => paths.push(new URL(r.url()).pathname));
  await page.goto("/");
  await expect(
    page.getByRole("button", { name: "Первая карточка" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Настройки" }).click();
  const theme = page.getByRole("button", { name: "Светлая тема" });
  await expect(theme).toHaveAttribute("aria-pressed", "false");
  await theme.click();
  await expect(theme).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("Escape");
  expect(paths).toContain("/api/chat");
  expect(
    paths.some(
      (p) => p.startsWith("/telegram/") || p.endsWith("telegram-web-app.js"),
    ),
  ).toBe(false);
  await page.evaluate(() =>
    navigator.serviceWorker.ready.then(() => undefined),
  );
  await expect
    .poll(() =>
      page.evaluate(() => Boolean(navigator.serviceWorker.controller)),
    )
    .toBe(true);
  expect(
    await page.evaluate(async () =>
      (
        await Promise.all(
          (
            await caches.keys()
          ).map(async (key) =>
            (
              await (await caches.open(key)).keys()
            ).map((r) => new URL(r.url).pathname),
          ),
        )
      )
        .flat()
        .some((p) => p.startsWith("/telegram/") || p.startsWith("/api/")),
    ),
  ).toBe(false);
  await context.setOffline(true);
  await expect(page.goto("/telegram/")).rejects.toThrow();
});
