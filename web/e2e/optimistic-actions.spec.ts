import { expect, test } from "@playwright/test";

test.use({ viewport: { width: 390, height: 844 } });

test("shows saved intent immediately and retries the same action after reload", async ({
  page,
}) => {
  const path = "/api/assistant-name";
  const original = (await (await page.request.get(path)).json()).name;
  const names = original === "Лада" ? "Мира" : "Лада";
  const ids: string[] = [];
  let finishFirst!: () => void;
  const first = new Promise<void>((resolve) => {
    finishFirst = resolve;
  });
  let finishRetry!: () => void;
  const retry = new Promise<void>((resolve) => {
    finishRetry = resolve;
  });

  await page.route(`**${path}`, async (route) => {
    const request = route.request();
    if (request.method() !== "POST") return route.continue();
    ids.push(request.headers()["x-cynosure-action-id"] ?? "");
    if (ids.length === 1) {
      await first;
      await route.fulfill({ status: 500, json: {} });
      return;
    }
    await retry;
    await route.continue().catch(() => {});
  });

  try {
    await page.goto("/");
    await page.getByRole("button", { name: "Настройки" }).click();
    const input = page.getByLabel("Имя ассистента");
    await expect(input).toHaveValue(original);
    await input.fill(names);
    await page.getByRole("button", { name: "Сохранить имя" }).click();
    await expect(page.locator(".brand")).toHaveText(names);
    await expect(page.getByText("Сохраняю…", { exact: true })).toHaveCount(0);
    await expect.poll(() => ids.length).toBe(1);

    const failed = page.waitForResponse(
      (r) => r.url().endsWith(path) && r.status() === 500,
    );
    finishFirst();
    await failed;
    await expect(page.locator(".brand")).toHaveText(names);
    await expect(page.getByText("Сохраняю…", { exact: true })).toHaveCount(0);

    await page.reload();
    await expect(page.locator(".brand")).toHaveText(names);
    await expect.poll(() => ids.length).toBeGreaterThanOrEqual(2);
    expect(ids[0]).toMatch(/^[a-f\d-]{36}$/);
    expect(new Set(ids).size).toBe(1);
    finishRetry();
    await expect
      .poll(async () => (await (await page.request.get(path)).json()).name)
      .toBe(names);
    await expect(page.locator(".brand")).toHaveText(names);
  } finally {
    finishFirst();
    finishRetry();
    await page.request.post(path, { data: { name: original } });
  }
});
