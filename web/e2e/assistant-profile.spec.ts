import { expect, type Page, test } from "@playwright/test";

// Run against a fresh synthetic_web fixture, never against a real chat.
test.use({ viewport: { width: 390, height: 844 } });

async function screenshot(page: Page, name: string) {
  const directory = process.env.CYNOSURE_PROFILE_EVIDENCE;
  if (directory)
    await page.screenshot({ path: `${directory}/profile-${name}.png` });
}

test("assistant profile edits preferences and repeated feedback learns only once", async ({
  page,
}) => {
  await page.goto("/");
  const service = (text: string | RegExp) =>
    page.locator("article.chat-service").filter({ hasText: text });
  const theme = page.getByRole("button", { name: "Светлая тема" });
  const openProfile = () =>
    page.getByRole("button", { name: "правила", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const profile = page.getByRole("dialog", { name: "Cynosure" });
  const instructions = profile.getByRole("region", { name: "Ваши инструкции" });
  const rules = profile.getByRole("region", { name: "Что я запомнил" });
  const editor = page.getByRole("dialog", { name: "Ваши инструкции" });
  const text = editor.getByRole("textbox", { name: "Текст инструкций" });
  const save = dialog.getByRole("button", { name: "Сохранить", exact: true });
  const draft = "Коротко и по делу. 🌱";

  await expect(page.locator("html")).toHaveCSS("color-scheme", "dark");
  await openProfile();
  await expect(
    profile
      .getByRole("heading")
      .filter({ hasText: /Ваши инструкции|Что я запомнил|Сценарии/ }),
  ).toHaveText(["Ваши инструкции", "Что я запомнил", "Сценарии"]);
  await instructions.getByRole("button", { name: "Редактировать" }).click();
  await text.fill("🌱".repeat(1501));
  await expect(editor.getByText("1501 / 1500")).toBeVisible();
  await expect(save).toBeDisabled();
  await text.fill("🌱".repeat(1500));
  await expect(editor.getByText("1500 / 1500")).toBeVisible();
  await expect(save).toBeEnabled();
  await text.fill(draft);
  await screenshot(page, "instructions-dark");
  await save.click();
  await expect(instructions.getByText(draft, { exact: true })).toBeVisible();
  await instructions.getByRole("button", { name: "Редактировать" }).click();
  await text.fill("Пиши подробно.");
  await save.click();
  await expect(instructions.getByText("Пиши подробно.")).toBeVisible();
  await instructions.getByRole("button", { name: "Редактировать" }).click();
  await editor.getByText("История версий", { exact: true }).click();
  await editor.getByRole("button", { name: "Вернуть эту версию" }).click();
  await expect(instructions.getByText(draft, { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  const instructionNotice = service("Восстановлена версия ваших инструкций");
  await instructionNotice
    .getByRole("button", { name: "Изменить", exact: true })
    .click();
  await expect(text).toHaveValue(draft);
  await page.keyboard.press("Escape");
  await theme.click();
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
  await page.reload();
  await openProfile();
  await expect(instructions.getByText(draft, { exact: true })).toBeVisible();
  await screenshot(page, "light");
  await page.keyboard.press("Escape");

  const sendFeedback = async () => {
    const input = page.getByRole("textbox", { name: "Сообщение" });
    await input.fill("отвечай списками");
    await page.getByRole("button", { name: "Отправить" }).click();
    await expect(input).toHaveValue("");
  };
  const notice = page
    .locator("article.chat-service")
    .filter({ hasText: /Запомнил:.*спискам/i });
  const learned = /отвеча(й|ть) списками/i;
  await sendFeedback();
  await expect(notice).toHaveCount(1);
  await sendFeedback();
  await expect(
    page
      .locator("article.chat-user .chat-text")
      .filter({ hasText: /^отвечай списками$/i }),
  ).toHaveCount(2);
  await expect(page.getByText("Уже запомнил.", { exact: true })).toBeVisible();
  await page.reload();
  await notice.getByRole("button", { name: "Изменить", exact: true }).click();
  const ruleSheet = page.getByRole("dialog", { name: "Что я запомнил" });
  const learnedRow = ruleSheet
    .getByRole("listitem")
    .filter({ hasText: learned });
  await expect(learnedRow).toHaveCount(1);
  await expect(notice).toHaveCount(1);
  await learnedRow.getByRole("button", { name: "Поправить" }).click();
  const ruleEditor = page.getByRole("dialog", { name: "Поправить правило" });
  const ruleText = ruleEditor.getByRole("textbox", { name: "Текст правила" });
  await ruleText.fill("🌱".repeat(1001));
  await expect(ruleEditor.getByText(/\d+ \/ 1000/)).toBeVisible();
  await expect(save).toBeDisabled();
  const edited = "Перечисляй варианты списком.";
  await ruleText.fill(edited);
  await screenshot(page, "rule-light");
  await save.click();
  const editedRow = ruleSheet.getByRole("listitem").filter({ hasText: edited });
  await expect(editedRow).toHaveCount(1);
  await ruleSheet.getByRole("button", { name: /Назад|Cynosure/ }).click();
  const profileRow = rules.getByRole("listitem").filter({ hasText: edited });
  await profileRow.getByRole("button", { name: "Поправить" }).click();
  await ruleEditor.getByRole("button", { name: "Убрать правило" }).click();
  await expect(profileRow).toHaveCount(0);
  await expect(rules).toBeVisible();
  await rules.getByRole("button", { name: "История правил" }).click();
  await ruleSheet.getByText("История версий", { exact: true }).click();
  await ruleSheet
    .getByRole("button", { name: "Вернуть эту версию" })
    .first()
    .click();
  await expect(profileRow).toBeVisible();
  await page.keyboard.press("Escape");
  const rulesNotice = service("Восстановлена версия запомненных правил");
  await rulesNotice
    .getByRole("button", { name: "Изменить", exact: true })
    .click();
  await expect(editedRow).toBeVisible();
  await screenshot(page, "restored-rules-light");
});
