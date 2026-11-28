import { expect, spyOn, test } from "bun:test";
import { openTelegram } from "../src/telegram";

test("Telegram refreshes viewport dimensions across lifecycle events", async () => {
  const events = new Map<string, () => void>();
  const style = new Map<string, string>();
  const calls: string[] = [];
  const bridge = {
    initData: "synthetic",
    isActive: true,
    isExpanded: true,
    viewportHeight: 844,
    viewportStableHeight: 300,
    expand: () => calls.push("expand"),
    disableVerticalSwipes: () => calls.push("disableSwipes"),
    onEvent: (name: string, run: () => void) => events.set(name, run),
    offEvent: (name: string) => events.delete(name),
  };
  const browser = Object.assign(new EventTarget(), {
    Telegram: {
      WebApp: bridge,
      WebView: { postEvent: (event: string) => calls.push(event) },
    },
  });
  const document = Object.assign(new EventTarget(), {
    getElementById: () => null,
    visibilityState: "visible",
    documentElement: {
      dataset: {},
      style: {
        setProperty: style.set.bind(style),
        removeProperty: style.delete.bind(style),
      },
    },
  });
  const originalWindow = Reflect.get(globalThis, "window");
  const originalDocument = Reflect.get(globalThis, "document");
  Object.assign(globalThis, { window: browser, document });
  const session = spyOn(globalThis, "fetch").mockResolvedValue(
    Response.json({ start_param: null }),
  );
  const requestViewport = "web_app_request_viewport";
  const height = () => style.get("--tg-height-fallback");
  try {
    const app = await openTelegram();
    expect(app.kind).toBe("session");
    expect(height()).toBe("844px");
    expect(calls.splice(0)).toEqual([
      "expand",
      "disableSwipes",
      requestViewport,
    ]);

    bridge.isActive = false;
    bridge.isExpanded = false;
    bridge.viewportHeight = 300;
    events.get("deactivated")?.();
    expect(height()).toBe("300px");
    expect(calls).toEqual([]);

    bridge.isActive = true;
    events.get("activated")?.();
    expect(calls.splice(0)).toEqual([
      "expand",
      "disableSwipes",
      requestViewport,
    ]);
    bridge.isExpanded = true;
    bridge.viewportHeight = 720;
    events.get("viewportChanged")?.();
    expect(height()).toBe("720px");
    bridge.viewportHeight = 844;
    events.get("viewportChanged")?.();
    expect(height()).toBe("844px");

    bridge.viewportHeight = 800;
    browser.dispatchEvent(new Event("resize"));
    expect(height()).toBe("800px");
    expect(calls.splice(0)).toEqual([requestViewport]);
    bridge.viewportHeight = 820;
    document.dispatchEvent(new Event("visibilitychange"));
    expect(height()).toBe("820px");
    expect(calls.splice(0)).toEqual(["disableSwipes", requestViewport]);
    bridge.viewportHeight = 844;
    browser.dispatchEvent(new Event("focus"));
    expect(height()).toBe("844px");
    expect(calls.splice(0)).toEqual(["disableSwipes", requestViewport]);

    if (app.kind === "session") app.close();
    browser.dispatchEvent(new Event("resize"));
    browser.dispatchEvent(new Event("focus"));
    document.dispatchEvent(new Event("visibilitychange"));
    expect(events.size).toBe(0);
    expect(calls).toEqual([]);
  } finally {
    session.mockRestore();
    Object.assign(globalThis, {
      window: originalWindow,
      document: originalDocument,
    });
  }
});

test("opening Telegram discards only the retired outbox", async () => {
  const retired = "a".repeat(64);
  const current = "b".repeat(64);
  const other = "c".repeat(64);
  const key = (scope: string) => `cynosure.chat.outbox.v1:${scope}`;
  const storage = new Map(
    [retired, current, other].map((scope) => [key(scope), "pending actions"]),
  );
  const previous = {
    window: Reflect.get(globalThis, "window"),
    document: Reflect.get(globalThis, "document"),
    localStorage: Reflect.get(globalThis, "localStorage"),
  };
  Object.assign(globalThis, {
    window: Object.assign(new EventTarget(), {
      Telegram: { WebApp: { initData: "synthetic" } },
    }),
    document: Object.assign(new EventTarget(), {
      getElementById: () => null,
      documentElement: {
        dataset: {},
        style: { setProperty() {}, removeProperty() {} },
      },
    }),
    localStorage: { removeItem: storage.delete.bind(storage) },
  });
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(
    Response.json(
      { start_param: null },
      { headers: { "x-cynosure-retired-outbox-scope": retired } },
    ),
  );
  try {
    const app = await openTelegram();
    expect(app.kind).toBe("session");
    expect([...storage.keys()]).toEqual([key(current), key(other)]);
    if (app.kind === "session") app.close();
  } finally {
    fetch.mockRestore();
    Object.assign(globalThis, previous);
  }
});
