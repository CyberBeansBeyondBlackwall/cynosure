import { expect, test } from "@playwright/test";

test("phone starts with local Oswald in both scripts and remembers the selected theme", async ({
  page,
  context,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const requests = new Set<string>();
  const fonts = new Map<string, string>();
  page.on("request", (request) => requests.add(request.url()));
  page.on("response", (response) => {
    if (response.request().resourceType() === "font" && response.ok()) {
      fonts.set(response.url(), response.headers()["content-type"] ?? "");
    }
  });
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const cyrillic = "**/fonts/oswald-cyrillic.woff2";
  await page.route(cyrillic, async (route) => {
    await held;
    await route.continue();
  });
  const requested = page.waitForRequest(cyrillic);
  await page.goto("/", { waitUntil: "commit" });
  try {
    await requested;
    await expect(page.locator("#app > *")).toHaveCount(0);
  } finally {
    release();
  }

  const switcher = page.getByRole("button", { name: "Светлая тема" });
  await expect(switcher).toHaveAttribute("aria-pressed", "false");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
  const localFonts = ["cyrillic", "cyrillic-ext", "latin", "latin-ext"].map(
    (script) => [
      `${new URL(page.url()).origin}/fonts/oswald-${script}.woff2`,
      "font/woff2",
    ],
  );
  expect([...fonts.entries()].sort()).toEqual(localFonts.sort());
  expect(
    [...requests].every(
      (url) => new URL(url).origin === new URL(page.url()).origin,
    ),
  ).toBe(true);
  // Assert the browser painted Latin and Cyrillic glyphs using the downloaded
  // family, not just that the computed font-family mentions it.
  const cdp = await context.newCDPSession(page);
  await cdp.send("DOM.enable");
  await cdp.send("CSS.enable");
  const { root } = await cdp.send("DOM.getDocument");
  for (const selector of [".brand", ".theme-toggle"]) {
    const { nodeId } = await cdp.send("DOM.querySelector", {
      nodeId: root.nodeId,
      selector,
    });
    const { fonts: used } = await cdp.send("CSS.getPlatformFontsForNode", {
      nodeId,
    });
    expect(used.length).toBeGreaterThan(0);
    for (const font of used) {
      expect(font.familyName).toBe("Oswald");
      expect(font.isCustomFont).toBe(true);
      expect(font.glyphCount).toBeGreaterThan(0);
    }
  }
  await switcher.focus();
  await expect(switcher).toHaveCSS("outline-color", "rgb(255, 137, 148)");
  await page.keyboard.press("Space");
  await expect(switcher).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
  await page.reload();
  await expect(switcher).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
  await switcher.click();
  await expect(switcher).toHaveAttribute("aria-pressed", "false");
  await page.reload();
  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
});
