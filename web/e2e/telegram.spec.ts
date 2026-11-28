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
      window.telegramTest = { call: (name, data) => events.get(name)?.(data), shown: false, count: () => events.size, swipeCalls: 0, expandCalls: 0 };
      if (!${legacy}) Object.assign(app, {
        disableVerticalSwipes() { window.telegramTest.swipeCalls++; },
        expand() { window.telegramTest.expandCalls++; },
        isActive: true,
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

async function launchFailures(
  page: Page,
  after?: (count: number) => Promise<void>,
) {
  const failures: unknown[] = [];
  await page.route("**/telegram/launch-failure", async (r) => {
    failures.push(r.request().postDataJSON());
    await after?.(failures.length);
    return r.fulfill({ status: 204 });
  });
  return failures;
}

function sessionRequest(initData: string) {
  return {
    init_data: initData,
    launch_key: expect.stringMatching(/^[a-f0-9]{64}$/),
  };
}

async function api(page: Page, prefix: string, current = message) {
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
        case "/api/todo":
          return r.fulfill({
            json: {
              active: 0,
              mail: [],
              actions: [],
              monday: [],
              waiting: [],
              overflow: 0,
            },
          });
        case "/api/assistant-name":
          return r.fulfill({ json: { name: "Сайя" } });
        case "/api/chat":
          return r.fulfill({
            json: { ...history, messages: [current] },
            headers: { "x-cynosure-outbox-scope": "synthetic" },
          });
        case `/api/chat/messages/${id}`:
          return r.fulfill({ json: current });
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

test("decision approval is immediate and a missed deadline keeps the footer fixed", async ({
  page,
  context,
}) => {
  await page.clock.install();
  const question = "Перенести 600 тыс. ₽ с маркетинга на партнёров?";
  const notice =
    "Ещё не перенёс 600 тыс. ₽: не удалось связаться с сервисом. Сделаю, как только он ответит.";
  const exact = makeCard(card, question);
  exact.kind = "exact_approval";
  exact.card.question = [{ kind: "text", text: question }];
  exact.card.draft = null;
  exact.card.yes_outcome = "Перенесу 600 тыс. ₽";
  exact.card.yes_not_done = "Ещё не перенёс 600 тыс. ₽";
  exact.repeats = {
    count: 1,
    latest_received_at: Number(message.at_ms),
    requester: "Павел Егоров",
    since: Date.parse("2026-12-08T09:00:00Z"),
  };
  exact.respond_by = Date.now() + 60_000;
  const current: ChatMessage = {
    ...message,
    body: { kind: "decisions", pages: [exact] },
  };
  await bridge(page);
  await api(page, "/telegram", current);
  await page.route("**/telegram/session", (route) =>
    route.fulfill({ json: { start_param: start }, headers: cookie }),
  );
  await page.goto("/telegram/");
  const panel = page.locator(`[data-page="${card}"]`);
  const heading = panel.getByRole("heading", { name: question });
  const footer = panel.locator(".chat-answer-slot");
  const yes = panel.getByRole("button", { name: "Да", exact: true });
  const waiting = panel.locator(".chat-waiting");
  const delay = page.locator(".chat-service").filter({ hasText: notice });
  await expect(yes).toBeVisible();
  await expect(waiting).toBeVisible();
  await expect(waiting).toHaveText("Павел Егоров ждёт ответа со вторника");
  const geometry = () =>
    panel.evaluate((element) => {
      const heading = element.querySelector("h3");
      const waiting = element.querySelector(".chat-waiting");
      const footer = element.querySelector(".chat-answer-slot");
      return {
        heading:
          (heading?.getBoundingClientRect().top ?? 0) -
          element.getBoundingClientRect().top,
        cardHeight: element.getBoundingClientRect().height,
        footerHeight: footer?.getBoundingClientRect().height,
        waitingHeight: waiting?.getBoundingClientRect().height,
      };
    });
  const initial = await geometry();

  // Keep the journal lock busy through the tap and through a real offline event.
  await page.evaluate(
    () =>
      new Promise<void>((ready) => {
        void navigator.locks.request(
          "cynosure.chat.outbox.v1:synthetic",
          () =>
            new Promise<void>((unlock) => {
              window.addEventListener("test-release-outbox", () => unlock(), {
                once: true,
              });
              ready();
            }),
        );
      }),
  );
  let requests = 0;
  let notices = 0;
  await page.route("**/telegram/api/chat/decisions", async (route) => {
    requests++;
    exact.revision += 1;
    exact.state = "approved";
    exact.receipt = {
      kind: "completed",
      action: question,
      at_ms: 1796883360000,
    };
    await route.fulfill({ status: 204 });
  });
  await page.route("**/telegram/api/chat/action-delays", async (route) => {
    notices++;
    expect(route.request().postDataJSON().actions).toEqual([
      {
        id: expect.any(String),
        target: { message: id, page: card, revision: 1 },
        reason: "reach",
      },
    ]);
    await route.fulfill({
      json: {
        ...message,
        id: uuid(100),
        position: "3",
        body: {
          kind: "service",
          text: [
            {
              kind: "text",
              text: notice,
            },
          ],
        },
      },
    });
  });
  await yes.click();
  await expect(heading).toBeVisible();
  await expect(panel).toHaveAttribute("data-state", "approved");
  await expect(waiting).toBeHidden();
  await expect(footer.getByRole("button", { name: "изменить" })).toBeEnabled();
  await expect(footer).toContainText(
    /Перенесу 600 тыс\. ₽ в \d{2}:\d{2} · изменить/,
  );
  await expect(footer.getByRole("status")).toHaveCount(0);
  await expect(yes).toHaveCount(0);
  expect(requests).toBe(0);
  expect(await geometry()).toEqual(initial);

  await context.setOffline(true);
  await page.evaluate(() =>
    window.dispatchEvent(new Event("test-release-outbox")),
  );
  await expect(footer).toContainText(
    /Перенесу 600 тыс\. ₽ в \d{2}:\d{2} · изменить/,
  );
  await expect(footer.getByRole("status")).toHaveCount(0);
  expect(await geometry()).toEqual(initial);

  await page.clock.fastForward(65_000);
  await expect(delay).toHaveCount(0);
  await expect(footer).not.toContainText("Выполню, как только смогу");

  await page.clock.fastForward(120_000);
  await expect(footer).toContainText("Выполню, как только смогу");
  await expect(delay).toHaveCount(1);
  expect(await geometry()).toEqual(initial);

  await context.setOffline(false);
  await expect.poll(() => requests).toBe(1);
  await expect(footer).toContainText("Выполнено в");
  await expect(delay).toHaveCount(1);
  expect(notices).toBe(1);
  expect(await geometry()).toEqual(initial);
});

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
    expect(req.postDataJSON()).toEqual(sessionRequest(init));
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

test("Telegram answers update the card and its carousel bar", async ({
  page,
}) => {
  const current = structuredClone(message);
  if (current.body.kind !== "decisions")
    throw new Error("Expected decision deck");
  const [first, second] = current.body.pages;
  if (!first || !second) throw new Error("Expected two decisions");
  first.kind = "exact_approval";
  first.card.yes_label = "Подтвердить действие";
  await bridge(page);
  await api(page, "/telegram", current);
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ json: { start_param: null }, headers: cookie }),
  );
  await page.route("**/telegram/api/chat/decisions", async (r) => {
    const req = r.request();
    expect(await req.headerValue("cookie")).toContain(
      "synthetic_session=opaque",
    );
    expect(await req.headerValue("x-cynosure-outbox-scope")).toBe("synthetic");
    expect(await req.headerValue("origin")).toBe(new URL(req.url()).origin);
    const { target, answer } = req.postDataJSON();
    const expected = answer === "yes" ? first : second;
    expect(target).toEqual({ message: id, page: expected.id, revision: 1 });
    expected.state = answer === "yes" ? "approved" : "rejected";
    return r.fulfill({ status: 204 });
  });
  await page.goto("/telegram/");
  const active = page.locator(".chat-card:not([inert])");
  const bar = page.locator('.chat-dots [aria-current="true"]');
  await expect(active.getByRole("heading")).toHaveText("Первая карточка");
  await expect(active.locator(".chat-draft")).toHaveCount(0);
  await active.getByRole("button", { name: "Да", exact: true }).click();
  await expect(active).toHaveAttribute("data-state", "approved");
  await expect(bar).toHaveAttribute("data-state", "approved");
  await page.getByRole("button", { name: "Следующее" }).click();
  await expect(active.locator(".chat-draft")).toHaveText("Тестовый черновик");
  await active.getByRole("button", { name: "Нет", exact: true }).click();
  await expect(active).toHaveAttribute("data-state", "rejected");
  await expect(bar).toHaveAttribute("data-state", "rejected");
});

test("waits for late Telegram launch data and recovers from a first exchange failure", async ({
  page,
}) => {
  await page.route("https://telegram.org/js/telegram-web-app.js", (r) =>
    r.fulfill({
      contentType: "application/javascript",
      body: `setTimeout(() => {
        const app = { initData: "", ready() {
          setTimeout(() => { app.initData = ${JSON.stringify(init)}; }, 150);
        } };
        window.Telegram = { WebApp: app };
      }, 150);`,
    }),
  );
  await api(page, "/telegram");
  let attempts = 0;
  await page.route("**/telegram/session", (r) => {
    expect(r.request().postDataJSON()).toEqual(sessionRequest(init));
    return ++attempts === 1
      ? r.fulfill({ status: 503 })
      : r.fulfill({ json: { start_param: start }, headers: cookie });
  });
  await page.goto("/telegram/");
  await expect(
    page.getByRole("button", { name: "Нужная карточка" }),
  ).toBeVisible();
});

test("reports a slow SDK and empty launch data, then retries a network failure", async ({
  page,
}) => {
  await page.route("https://telegram.org/js/telegram-web-app.js", (r) =>
    r.fulfill({
      contentType: "application/javascript",
      body: "",
    }),
  );
  const failures = await launchFailures(page, async (count) => {
    if (count > 2) return;
    await page.evaluate(
      (initData) => {
        Object.assign(window, {
          Telegram: {
            WebApp: { initData, platform: "android", version: "9.5" },
          },
        });
      },
      count === 1 ? "" : init,
    );
  });
  await api(page, "/telegram");
  let attempts = 0;
  await page.route("**/telegram/session", (r) =>
    ++attempts === 1
      ? r.abort()
      : r.fulfill({ json: { start_param: start }, headers: cookie }),
  );
  await page.goto("/telegram/");
  await expect(
    page.getByRole("button", { name: "Нужная карточка" }),
  ).toBeVisible({ timeout: 12_000 });
  expect(failures).toEqual([
    { stage: "no_telegram", attempt: 1 },
    {
      stage: "empty_init_data",
      platform: "android",
      version: "9.5",
      attempt: 2,
    },
    { stage: "network_error", platform: "android", version: "9.5", attempt: 3 },
  ]);
});

test("retries stale 401 and 403 using the current bridge and launch data", async ({
  page,
}) => {
  const first = "fixture-stale";
  const second = "fixture-rejected";
  await page.route("https://telegram.org/js/telegram-web-app.js", (r) =>
    r.fulfill({
      contentType: "application/javascript",
      body: `window.Telegram = { WebApp: { initData: "${first}", platform: "android", version: "9.5" } };`,
    }),
  );
  const failures = await launchFailures(page);
  await api(page, "/telegram");
  const sent: string[] = [];
  await page.route("**/telegram/session", async (r) => {
    sent.push(r.request().postDataJSON().init_data);
    const next = sent.length === 1 ? second : init;
    if (sent.length <= 2) {
      await page.evaluate((data) => {
        Object.assign(window, {
          Telegram: {
            WebApp: { initData: data, platform: "android", version: "9.5" },
          },
        });
      }, next);
      return r.fulfill({
        status: sent.length === 1 ? 401 : 403,
        json: { code: "stale_init_data" },
      });
    }
    return r.fulfill({ json: { start_param: start }, headers: cookie });
  });
  await page.goto("/telegram/");
  await expect(
    page.getByRole("button", { name: "Нужная карточка" }),
  ).toBeVisible();
  expect(sent).toEqual([first, second, init]);
  expect(failures).toEqual([
    {
      stage: "session_http",
      status: 401,
      platform: "android",
      version: "9.5",
      attempt: 1,
    },
    {
      stage: "session_http",
      status: 403,
      platform: "android",
      version: "9.5",
      attempt: 2,
    },
  ]);
});

test("backs off after transient failures and lets the user retry", async ({
  page,
}) => {
  await bridge(page);
  await api(page, "/telegram");
  const attempts: number[] = [];
  const refreshed = "fixture-refreshed";
  await page.route("**/telegram/session", (r) => {
    attempts.push(performance.now());
    expect(r.request().postDataJSON()).toEqual(
      sessionRequest(attempts.length <= 3 ? init : refreshed),
    );
    return attempts.length <= 3
      ? r.fulfill({ status: 503 })
      : r.fulfill({ json: { start_param: start }, headers: cookie });
  });
  await page.goto("/telegram/");
  const heading = page.getByRole("heading", {
    name: "Cynosure пока не открылся",
  });
  await expect(heading).toBeVisible();
  await expect(heading).toHaveCSS("font-family", /Oswald/);
  await expect(page.locator("html")).toHaveCSS(
    "background-color",
    "rgb(245, 245, 244)",
  );
  expect(attempts).toHaveLength(3);
  const [first = NaN, second = NaN, third = NaN] = attempts;
  expect(second - first).toBeGreaterThanOrEqual(200);
  expect(third - second).toBeGreaterThanOrEqual(700);
  await page.evaluate((initData) => {
    Object.assign(window, { Telegram: { WebApp: { initData } } });
  }, refreshed);
  await page.getByRole("button", { name: "Попробовать ещё раз" }).click();
  await expect(
    page.getByRole("button", { name: "Нужная карточка" }),
  ).toBeVisible();
  expect(attempts).toHaveLength(4);
});

test("session denial renders a retry action without opening unsigned navigation", async ({
  page,
}) => {
  await bridge(page);
  const data: string[] = [];
  page.on("request", (r) => {
    if (new URL(r.url()).pathname.includes("/api/")) data.push(r.url());
  });
  let exchanges = 0;
  await page.route("**/telegram/session", (r) => {
    exchanges++;
    return r.fulfill({
      status: 403,
      json: { code: "session_rejected", error: "do not display this" },
    });
  });
  await page.goto("/telegram/?chat=untrusted#memory");
  await expect(
    page.getByRole("heading", { name: "Cynosure пока не открылся" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Попробовать ещё раз" }),
  ).toBeVisible();
  await expect(page.getByText("do not display this")).toHaveCount(0);
  expect(exchanges).toBe(1);
  expect(data).toEqual([]);
});

test("exchanges the fragment proof before the SDK and keeps a launch key across a lost response", async ({
  page,
}) => {
  let releaseSdk = () => {};
  const sdkAllowed = new Promise<void>((resolve) => {
    releaseSdk = resolve;
  });
  await page.route("https://telegram.org/js/telegram-web-app.js", async (r) => {
    await sdkAllowed;
    return r.fulfill({
      contentType: "application/javascript",
      body: `window.Telegram = { WebApp: {
        initData: ${JSON.stringify(init)},
        colorScheme: "light",
        ready() { window.sdkReady = true; }
      } };`,
    });
  });
  await api(page, "/telegram");
  const failures = await launchFailures(page);
  const bodies: unknown[] = [];
  await page.route("**/telegram/session", (r) => {
    const body = r.request().postDataJSON();
    expect(body).toEqual(sessionRequest(init));
    bodies.push(body);
    return bodies.length === 1
      ? r.abort()
      : r.fulfill({ json: { start_param: start }, headers: cookie });
  });
  const fragment = new URLSearchParams({
    tgWebAppData: init,
    tgWebAppPlatform: "android",
    tgWebAppVersion: "9.5",
  });
  await page.goto(`/telegram/#${fragment}`, { waitUntil: "domcontentloaded" });
  try {
    await expect(
      page.getByRole("button", { name: "Нужная карточка" }),
    ).toBeVisible();
    expect(bodies).toHaveLength(2);
    expect(bodies[0]).toEqual(bodies[1]);
    expect(failures).toEqual([
      {
        stage: "network_error",
        attempt: 1,
        platform: "android",
        version: "9.5",
      },
    ]);
    await expect(page.locator("html")).not.toHaveAttribute(
      "data-theme",
      "light",
    );
  } finally {
    releaseSdk();
  }
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  expect(await page.evaluate(() => Reflect.get(window, "sdkReady"))).toBe(true);
});

test("a desktop account without an invitation returns to the bot after one exchange", async ({
  page,
}) => {
  let releaseSdk = () => {};
  const sdkAllowed = new Promise<void>((resolve) => {
    releaseSdk = resolve;
  });
  await page.route("https://telegram.org/js/telegram-web-app.js", async (r) => {
    await sdkAllowed;
    return r.fulfill({
      contentType: "application/javascript",
      body: `window.Telegram = { WebApp: {
        initData: ${JSON.stringify(init)},
        platform: "tdesktop",
        version: "9.5",
        close() { window.closedByTelegram = true; }
      } };`,
    });
  });
  const failures = await launchFailures(page);
  let exchanges = 0;
  await page.route("**/telegram/session", (r) => {
    exchanges++;
    return r.fulfill({
      status: 401,
      json: { code: "not_admitted", error: "Telegram authentication required" },
    });
  });
  const fragment = new URLSearchParams({
    tgWebAppData: init,
    tgWebAppPlatform: "tdesktop",
    tgWebAppVersion: "9.5",
  });
  await page.goto(`/telegram/#${fragment}`, { waitUntil: "domcontentloaded" });
  try {
    await expect(
      page.getByRole("heading", {
        name: "Чтобы открыть демо, отправьте боту код приглашения.",
      }),
    ).toBeVisible();
    await expect(
      page.getByText("Telegram authentication required"),
    ).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Попробовать ещё раз" }),
    ).toHaveCount(0);
    await page.getByRole("button", { name: "Вернуться в чат" }).click();
  } finally {
    releaseSdk();
  }
  await expect
    .poll(() => page.evaluate(() => Reflect.get(window, "closedByTelegram")))
    .toBe(true);
  expect(exchanges).toBe(1);
  await expect
    .poll(() => failures)
    .toEqual([
      {
        stage: "session_http",
        status: 401,
        platform: "tdesktop",
        version: "9.5",
        attempt: 1,
      },
    ]);
});

test("a 401 loading the chat uses the Mini App retry screen without rendering server text", async ({
  page,
}) => {
  await bridge(page);
  let exchanges = 0;
  await page.route("**/telegram/session", (r) =>
    ++exchanges === 1
      ? r.fulfill({ json: { start_param: null }, headers: cookie })
      : r.fulfill({ status: 401, json: { code: "not_admitted" } }),
  );
  await page.route(
    (url) => url.pathname === "/telegram/api/chat",
    (r) =>
      r.fulfill({
        status: 401,
        json: { error: "Telegram authentication required" },
      }),
  );
  await page.goto("/telegram/");
  await expect(
    page.getByRole("heading", { name: "Cynosure пока не открылся" }),
  ).toBeVisible();
  await expect(page.getByText("Telegram authentication required")).toHaveCount(
    0,
  );
  expect(exchanges).toBe(1);
  await page.getByRole("button", { name: "Попробовать ещё раз" }).click();
  await expect(
    page.getByRole("heading", {
      name: "Чтобы открыть демо, отправьте боту код приглашения.",
    }),
  ).toBeVisible();
  expect(exchanges).toBe(2);
});

test("opening the Mini App in an ordinary browser explains how to launch it", async ({
  page,
}) => {
  await page.clock.install();
  await page.route("https://telegram.org/js/telegram-web-app.js", (r) =>
    r.fulfill({
      contentType: "application/javascript",
      body: 'window.Telegram = { WebApp: { initData: "", platform: "unknown", version: "6.0" } };',
    }),
  );
  const failures = await launchFailures(page);
  let exchanges = 0;
  await page.route("**/telegram/session", (r) => {
    exchanges++;
    return r.abort();
  });
  await page.goto("/telegram/");
  await expect(page.locator("html[data-telegram]")).toHaveCount(1);
  await page.clock.runFor(11_000);
  await expect(
    page.getByRole("heading", {
      name: "Откройте Cynosure из чата с ботом в Telegram.",
    }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Попробовать ещё раз" }),
  ).toHaveCount(0);
  expect(exchanges).toBe(0);
  await expect
    .poll(() => failures)
    .toContainEqual({
      stage: "empty_init_data",
      platform: "unknown",
      version: "6.0",
      attempt: 1,
    });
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
  expect(first?.height).toBeCloseTo(380, 0);
  const grip = await dialog.locator(".chat-sheet-grip").boundingBox();
  if (!grip) throw new Error("Missing grip");
  await page.mouse.move(grip.x + grip.width / 2, grip.y + grip.height / 2);
  await page.mouse.down();
  await page.mouse.move(grip.x + grip.width / 2, 100, { steps: 8 });
  await page.mouse.up();
  expect((await dialog.boundingBox())?.y).toBeCloseTo(85, 0);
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
  expect(await bridgeCall(page, "back")).toEqual({ shown: true, count: 7 });
  await expect(
    dialog.getByRole("heading", { name: "Первый профиль" }),
  ).toBeVisible();
  const handle = await dialog.locator(".chat-sheet-grip").boundingBox();
  if (!handle) throw new Error("Missing grip");
  await page.mouse.move(
    handle.x + handle.width / 2,
    handle.y + handle.height / 2,
  );
  await page.mouse.down();
  await page.mouse.move(handle.x + handle.width / 2, handle.y + 300, {
    steps: 8,
  });
  await page.mouse.up();
  await expect(dialog).toHaveCount(0);
  await page.evaluate(() =>
    window.dispatchEvent(new PageTransitionEvent("pagehide")),
  );
  expect(await bridgeCall(page, "back")).toEqual({ shown: false, count: 0 });
});

test("Telegram restores both detents even when the stable height lags", async ({
  page,
}) => {
  await bridge(page);
  await api(page, "/telegram");
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ json: { start_param: null }, headers: cookie }),
  );
  await page.goto("/telegram/");
  const expands = () =>
    page.evaluate(() => Reflect.get(window, "telegramTest").expandCalls);
  const swipes = () =>
    page.evaluate(() => Reflect.get(window, "telegramTest").swipeCalls);
  expect(await expands()).toBe(1);
  const app = page.locator("#app");
  const composer = page.locator(".chat-compose");
  const sheet = page.getByRole("dialog", { name: "Первый профиль" });
  const bottom = async (element: typeof sheet) => {
    const box = await element.boundingBox();
    return box && box.y + box.height;
  };
  await page.getByRole("button", { name: "Первая карточка" }).tap();
  await expect(sheet.getByRole("heading")).toHaveText("Первый профиль");
  await expect(sheet).toHaveCSS("height", "380px");
  await expect.poll(() => bottom(composer)).toBe(730);
  const dialog = await sheet.elementHandle();

  await page.evaluate(() => {
    const app = Reflect.get(window, "Telegram").WebApp;
    app.isActive = false;
    app.isExpanded = false;
    app.viewportHeight = 220;
    document.documentElement.style.setProperty(
      "--tg-viewport-stable-height",
      "220px",
    );
    Reflect.get(window, "telegramTest").call("deactivated");
  });
  await bridgeCall(page, "viewportChanged");
  await expect(app).toHaveCSS("height", "220px");
  await expect(sheet).toHaveCSS("height", "105px");
  await expect.poll(() => bottom(sheet)).toBe(190);
  expect(await expands()).toBe(1);

  await page.evaluate(() => {
    const app = Reflect.get(window, "Telegram").WebApp;
    app.isActive = true;
    Reflect.get(window, "telegramTest").call("activated");
  });
  expect(await expands()).toBe(2);
  expect(await swipes()).toBe(2);
  await page.evaluate(() => {
    const app = Reflect.get(window, "Telegram").WebApp;
    app.viewportHeight = 840;
    app.isExpanded = true;
    app.contentSafeAreaInset.bottom = 17;
    Reflect.get(window, "telegramTest").call("viewportChanged", {
      isStateStable: true,
    });
  });
  await expect(app).toHaveCSS("height", "840px");
  await expect(sheet).toHaveCSS("height", "420px");
  await expect.poll(() => bottom(sheet)).toBe(804);
  await expect.poll(() => bottom(composer)).toBe(804);
  expect(await dialog?.evaluate((el) => el.isConnected)).toBe(true);

  await page.evaluate(() => {
    document.documentElement.style.setProperty("--tg-viewport-height", "800px");
  });
  await expect(app).toHaveCSS("height", "800px");
  await expect(sheet).toHaveCSS("height", "400px");
  await expect.poll(() => bottom(sheet)).toBe(764);
  await page.evaluate(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(await expands()).toBe(2);
  expect(await swipes()).toBe(3);

  const title = await sheet.getByRole("heading").boundingBox();
  if (!title) throw new Error("Missing sheet header");
  const x = title.x + title.width / 2;
  const y = title.y + title.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x, y - 20);
  await expect(sheet).toHaveCSS("height", "420px");
  await page.evaluate(() => {
    document.documentElement.style.setProperty("--tg-viewport-height", "820px");
  });
  await expect(sheet).toHaveCSS("height", "430px");
  await page.mouse.up();
  await expect(sheet).toHaveCSS("height", "410px");

  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x, y - 100);
  await page.mouse.up();
  await expect(sheet).toHaveAttribute("data-large", "");
  await expect(sheet).toHaveCSS("height", "699px");

  await page.setViewportSize({ width: 390, height: 300 });
  await expect(sheet).toHaveCSS("height", "179px");
  await expect(sheet).toHaveAttribute("data-large", "");
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(sheet).toHaveCSS("height", "699px");
  await expect(await dialog?.evaluate((el) => el.isConnected)).toBe(true);
});

test("Telegram touch sheets share gestures with their native scroller", async ({
  page,
  context,
}) => {
  await bridge(page);
  await api(page, "/telegram");
  await page.route("**/telegram/session", (r) =>
    r.fulfill({ json: { start_param: null }, headers: cookie }),
  );
  await page.route("**/telegram/api/entity-profile?*", (r) =>
    r.fulfill({
      json: {
        ...profile(false),
        facts: Array.from({ length: 50 }, (_, i) =>
          line(`Синтетическая заметка ${i + 1} для проверки прокрутки`),
        ),
      },
    }),
  );
  await page.goto("/telegram/");
  const trigger = page.getByRole("button", { name: "Первая карточка" });
  await trigger.tap();
  expect(
    await page.evaluate(() => Reflect.get(window, "telegramTest").swipeCalls),
  ).toBe(1);

  const sheet = page.getByRole("dialog");
  const scroll = sheet.locator(".chat-sheet-scroll");
  const title = sheet.getByRole("heading", { name: "Первый профиль" });
  const thread = page.locator(".chat-thread");
  await expect(title).toBeVisible();
  await expect(scroll).toHaveCSS("overscroll-behavior-y", "contain");
  await sheet.getByText("Подробнее", { exact: true }).tap();
  await sheet.getByText("ещё 47", { exact: true }).tap();
  await scroll.evaluate((el) => {
    el.scrollTop = 0;
  });
  await sheet.evaluate((el) =>
    Promise.all(el.getAnimations().map((a) => a.finished)),
  );
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeGreaterThan(160);
  const originalThreadScroll = await thread.evaluate((el) => el.scrollTop);
  const top = async () => (await sheet.boundingBox())?.y;
  const medium = await top();
  expect(medium).toBeCloseTo(350, 0);
  const cdp = await context.newCDPSession(page);
  const touchAt = async (where: "header" | "body") => {
    const box = await (where === "header" ? title : scroll).boundingBox();
    if (!box) throw new Error("Missing touch surface");
    const x = Math.round(box.x + box.width / 2);
    const y = Math.round(box.y + (where === "header" ? box.height / 2 : 110));
    await cdp.send("Input.dispatchTouchEvent", {
      type: "touchStart",
      touchPoints: [{ x, y }],
    });
    return {
      async move(dy: number) {
        await cdp.send("Input.dispatchTouchEvent", {
          type: "touchMove",
          touchPoints: [{ x, y: y + dy }],
        });
      },
      async end() {
        await cdp.send("Input.dispatchTouchEvent", {
          type: "touchEnd",
          touchPoints: [],
        });
      },
    };
  };

  // Upward drags in scrollable content scroll it. A downward drag that
  // starts below the top keeps scrolling even when it reaches the top.
  const up = await touchAt("body");
  for (const distance of [-20, -60, -100]) await up.move(distance);
  await up.end();
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollTop))
    .toBeGreaterThan(0);
  await scroll.evaluate((el) => {
    el.scrollTop = 40;
  });
  const down = await touchAt("body");
  for (const distance of [22, 60, 135]) await down.move(distance);
  await down.end();
  await expect.poll(() => scroll.evaluate((el) => el.scrollTop)).toBe(0);
  expect(await top()).toBe(medium);
  expect(await thread.evaluate((el) => el.scrollTop)).toBe(
    originalThreadScroll,
  );

  const short = await touchAt("body");
  for (const distance of [3, 6, 15, 22]) await short.move(distance);
  expect(await top()).toBeCloseTo(372, 0);
  await short.end();
  await expect.poll(top).toBe(medium);

  const expand = await touchAt("header");
  await expand.move(-55);
  expect(await top()).toBeCloseTo(295, 0);
  await expand.move(-140);
  await expand.end();
  await expect.poll(top).toBe(85);

  const flick = await touchAt("body");
  await flick.move(75);
  await flick.end();
  await expect(sheet).toHaveCount(0);

  await trigger.tap();
  await expect(title).toBeVisible();
  await sheet.evaluate((el) =>
    Promise.all(el.getAnimations().map((a) => a.finished)),
  );
  const threshold = await touchAt("body");
  await threshold.move(125);
  // Release after the flick window so distance alone decides dismissal.
  await page.waitForTimeout(125);
  await threshold.end();
  await expect(sheet).toHaveCount(0);
});

for (const touch of [true, false]) {
  test(`focus follows keyboard navigation only (${touch ? "touch" : "desktop"})`, async ({
    browser,
    baseURL,
  }) => {
    const context = await browser.newContext({
      baseURL,
      hasTouch: touch,
      isMobile: touch,
      viewport: touch
        ? { width: 390, height: 844 }
        : { width: 1280, height: 900 },
    });
    try {
      const page = await context.newPage();
      await bridge(page);
      await api(page, "/telegram");
      await page.route("**/telegram/session", (r) =>
        r.fulfill({ json: { start_param: null }, headers: cookie }),
      );
      await page.goto("/telegram/");
      const settings = page.getByRole("button", { name: "Настройки" });
      const discuss = page.getByRole("button", { name: "Обсудить" });
      const input = page.getByRole("textbox", { name: "Сообщение" });
      const frame = page.locator(".chat-input");
      if (touch) await settings.tap();
      else await settings.click();
      const title = page.getByRole("heading", { name: "Настройки" });
      await expect(title).toBeFocused();
      await expect(title).toHaveCSS("outline-style", "none");
      await page.keyboard.press("Tab");
      await expect(page.locator(":focus")).toHaveCSS("outline-style", "solid");
      await page.keyboard.press("Escape");
      if (touch) await discuss.tap();
      else await discuss.click();
      await expect(input).toBeFocused();
      await expect(input).toHaveCSS("outline-style", "none");
      await expect(frame).toHaveCSS("outline-style", "none");
      const border = await frame.evaluate(
        (el) => getComputedStyle(el).borderColor,
      );
      await expect(discuss).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
      await page.keyboard.press("Shift+Tab");
      await page.keyboard.press("Tab");
      await expect(input).toBeFocused();
      await expect(input).toHaveCSS("outline-style", "none");
      await expect(frame).not.toHaveCSS("border-color", border);
      await expect(frame).not.toHaveCSS("box-shadow", "none");
      if (touch) await input.tap();
      else await input.click();
      await expect(frame).toHaveCSS("outline-style", "none");
      await expect(frame).toHaveCSS("border-color", border);
      await expect(frame).toHaveCSS("box-shadow", "none");
    } finally {
      await context.close();
    }
  });
}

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
