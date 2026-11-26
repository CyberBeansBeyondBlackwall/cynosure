import { expect, test } from "@playwright/test";

const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const question = "Новый тег: Ночная смена";

test("Inbox updates a second tab over SSE; stale choice refreshes; approval persists a source-backed memory event", async ({
  page,
  context,
}) => {
  await page.goto("/");
  await expect(
    page.getByRole("status").filter({ hasText: "Обновляется автоматически" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Одобрить", exact: true }),
  ).toBeEnabled();
  const observer = await context.newPage();
  await observer.goto("/");
  await expect(
    observer
      .getByRole("status")
      .filter({ hasText: "Обновляется автоматически" }),
  ).toBeVisible();
  const stale = await context.newPage();
  await stale.route("**/api/events", (route) => route.abort());
  await stale.goto("/");
  await expect(stale.getByRole("heading", { name: question })).toBeVisible();

  const memory = await context.newPage();
  const response = await memory.request.get(
    "/api/memory/entities?q=directory%40example.invalid",
  );
  expect(response.ok()).toBeTruthy();
  const {
    ids: [entity],
  } = await response.json();
  expect(entity).toMatch(uuid);
  await memory.goto(`/#memory?entity=${entity}`);
  await expect(
    memory
      .getByRole("article")
      .getByText("directory@example.invalid", { exact: true }),
  ).toBeVisible();

  await page
    .getByText("Объединить с утверждённым тегом", { exact: true })
    .click();
  await page.getByLabel("Целевой тег").selectOption({ label: "Дежурство" });
  await expect(
    page.getByRole("button", { name: "Подтвердить объединение" }),
  ).toBeEnabled();
  await expect(page.getByRole("link", { name: uuid })).toHaveCount(2);
  await page
    .getByRole("button", { name: "Утвердить тег", exact: true })
    .click();
  await expect(observer.getByRole("heading", { name: question })).toHaveCount(
    0,
  );
  await stale
    .getByRole("button", { name: "Утвердить тег", exact: true })
    .click();
  await expect(stale.getByRole("alert")).toContainText(
    "Запрос изменился или уже обработан.",
  );
  await expect(stale.getByRole("heading", { name: question })).toHaveCount(0);

  await page.getByRole("button", { name: "Одобрить", exact: true }).click();
  await expect(
    observer.getByRole("button", { name: "Одобрить", exact: true }),
  ).toHaveCount(0);
  await expect(
    observer.getByRole("heading", { name: "Последние уведомления" }),
  ).toBeVisible();
  const saved = memory
    .getByRole("listitem")
    .filter({ hasText: "Запуск: synthetic-contact-review" });
  await expect(async () => {
    await memory.getByRole("button", { name: "Обновить историю" }).click();
    await expect(saved).toBeVisible({ timeout: 750 });
  }).toPass({ timeout: 5000 });
  await expect(
    memory
      .getByRole("article")
      .getByText("night-shift@example.invalid", { exact: true }),
  ).toBeVisible();
  await saved.getByText("Данные изменения", { exact: true }).click();
  await expect(
    saved.getByText("night-shift@example.invalid", { exact: true }),
  ).toBeVisible();
  await saved
    .getByRole("button", { name: "Источник: demo/handoff#2", exact: true })
    .click();
  await expect(
    saved.getByText("Синтетическая запись передачи смены.", { exact: false }),
  ).toBeVisible();

  await memory
    .getByRole("link", { name: "Все сущности", exact: false })
    .click();
  await memory.getByLabel("Поиск по памяти").fill("передачи смены");
  await memory
    .getByRole("combobox", { name: "Тег", exact: true })
    .selectOption({ label: "Ночная смена" });
  await memory.getByRole("button", { name: "Найти", exact: true }).click();
  await expect(
    memory.getByRole("link", { name: entity, exact: true }),
  ).toBeVisible();
  await memory.getByLabel("Поиск по памяти").fill("несуществующее значение");
  await memory.getByRole("button", { name: "Найти", exact: true }).click();
  await expect(memory.getByText("Ничего не найдено.")).toBeVisible();
});
