/* global assets, version */
const prefix = "cynosure-app-shell:";
const name = prefix + version;

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(name);
      await Promise.all(
        Object.entries(assets).map(async ([path, type]) => {
          const response = await fetch(path, {
            credentials: "omit",
            cache: "reload",
            redirect: "error",
          });
          if (
            !response.ok ||
            (response.headers.get("content-type")?.split(";")[0] !== type &&
              !path.endsWith(".js"))
          ) {
            throw new Error(`Cannot install public shell asset ${path}`);
          }
          await cache.put(path, response);
        }),
      );
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const key of await caches.keys()) {
        if (key.startsWith(prefix) && key !== name) await caches.delete(key);
      }
      await self.clients.claim();
    })(),
  );
});

const telegramPath = (path) =>
  path === "/telegram" || path.startsWith("/telegram/");

self.addEventListener("fetch", (event) => {
  const { request } = event;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== self.location.origin) return;
  if (telegramPath(url.pathname)) return;
  const asset = (path) => caches.open(name).then((c) => c.match(path));
  if (
    request.mode === "navigate" &&
    (url.pathname === "/" || url.pathname === "/index.html")
  ) {
    // Never cache navigation responses (which could depend on credentials).
    event.respondWith(
      fetch(request).catch(
        async () => (await asset("/index.html")) ?? Response.error(),
      ),
    );
  } else if (
    !url.search &&
    Object.hasOwn(assets, url.pathname) &&
    url.pathname !== "/index.html"
  ) {
    event.respondWith(
      (async () => {
        // A root-scoped registration can control Telegram documents, but it
        // must never serve the browser cache to them.
        const client =
          event.clientId && (await self.clients.get(event.clientId));
        if (!client || telegramPath(new URL(client.url).pathname))
          return fetch(request);
        return (await asset(url.pathname)) ?? fetch(request);
      })(),
    );
  }
});
