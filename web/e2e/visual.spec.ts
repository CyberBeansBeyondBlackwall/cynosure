import { expect, test } from "@playwright/test";
import type { ChatHistory } from "../generated/api";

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

  // The tab icon the page links to is served.
  const icon = await page
    .locator('link[rel="icon"]')
    .evaluate((link: HTMLLinkElement) => link.href);
  expect((await page.request.get(icon)).status()).toBe(200);

  const settings = page.getByRole("button", { name: "Настройки" });
  await settings.click();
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
  await expect(switcher).toHaveCSS("outline-color", "rgb(255, 172, 180)");
  await page.keyboard.press("Space");
  await expect(switcher).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
  await page.reload();
  await settings.click();
  await expect(switcher).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
  await switcher.click();
  await expect(switcher).toHaveAttribute("aria-pressed", "false");
  await page.reload();
  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
});

for (const theme of ["dark", "light"] as const) {
  test(`square containers, attached slash menu and sheet gestures in ${theme}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.route(/\/api\/chat\?/, async (route) => {
      const response = await route.fetch();
      const history: ChatHistory = await response.json();
      // This fixture is independent of decision mutations in the real-backend tests.
      for (const { body } of history.messages) {
        if (body.kind !== "morning" && body.kind !== "decisions") continue;
        for (const page of body.pages) {
          if (page.card.draft) {
            page.state = "pending";
            page.editable = true;
          }
        }
      }
      await route.fulfill({ response, json: history });
    });
    await page.goto("/");
    if (theme === "light") {
      await page.getByRole("button", { name: "Настройки" }).click();
      await page.getByRole("button", { name: "Светлая тема" }).click();
      await page.keyboard.press("Escape");
    }
    const composer = page.getByRole("textbox", { name: "Сообщение" });
    const send = page.getByRole("button", { name: "Отправить" });
    await composer.fill("/раб");
    await expect(send).toBeEnabled();
    await expect(send).toHaveCSS("clip-path", /^polygon/);
    await expect(send.locator("svg path")).toHaveAttribute(
      "stroke-linecap",
      "square",
    );
    const menu = page.locator(".slash-menu");
    const field = page.locator(".chat-input");
    const command = menu.getByRole("menuitem", { name: /^\/работа/ });
    await expect(command.locator("b")).toHaveText("/работа");
    expect(await command.locator("span").textContent()).toBeTruthy();
    const [menuBox, fieldBox] = await Promise.all([
      menu.boundingBox(),
      field.boundingBox(),
    ]);
    if (!menuBox || !fieldBox)
      throw new Error("Menu or input has no layout box");
    // The menu overlaps the field by its 1px border: one shared frame line.
    expect(menuBox.y + menuBox.height - 1).toBe(fieldBox.y);
    expect(menuBox.width).toBe(fieldBox.width);
    await expect(menu).toHaveCSS("border-radius", "0px");
    await expect(field).toHaveCSS("border-radius", "0px");
    await page.keyboard.press("Tab");
    await expect(send).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await page.keyboard.press("Shift+Tab");
    await expect(command).toBeFocused();
    await expect(command).toHaveCSS("outline-style", "solid");
    await composer.fill("");
    const edit = page.getByRole("button", { name: "редактировать" }).first();
    const dialog = page.getByRole("dialog");
    const open = async () => {
      await edit.click();
      await expect(dialog).toBeVisible();
      await expect(dialog).toHaveCSS("border-radius", "0px");
      await expect(dialog.getByRole("button", { name: "Закрыть" })).toHaveCount(
        0,
      );
    };
    await open();
    await page.mouse.click(5, 40);
    await expect(dialog).toHaveCount(0);
    await open();
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(edit).toBeFocused();
    await open();
    const handle = await dialog.locator(".chat-sheet-handle").boundingBox();
    if (!handle) throw new Error("Sheet handle has no layout box");
    const x = handle.x + handle.width / 2;
    const y = handle.y + handle.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x, y + 12);
    await page.mouse.up();
    await expect(dialog).toBeVisible();
    await expect(dialog).toHaveCSS("transform", "none");
    await page.mouse.move(x, y);
    await page.mouse.down();
    // Past a quarter of the sheet's height it closes, however slow the drag.
    const height = (await dialog.boundingBox())?.height ?? 0;
    await page.mouse.move(x, y + Math.max(140, height / 4 + 30), { steps: 8 });
    await page.mouse.up();
    await expect(dialog).toHaveCount(0);
  });
}
