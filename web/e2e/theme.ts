import type { Page } from "@playwright/test";

export async function toggleTheme(page: Page) {
  await page.getByRole("button", { name: "Настройки" }).click();
  await page.getByRole("button", { name: "Светлая тема" }).click();
  await page.keyboard.press("Escape");
}
