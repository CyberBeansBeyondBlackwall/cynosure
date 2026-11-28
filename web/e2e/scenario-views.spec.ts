import { expect, test } from "@playwright/test";
import type { ChatHistory, ScenarioChange } from "../generated/api";

test("approved JSON, offscreen attention receipt and new revert survive reload", async ({
  page,
  request,
}) => {
  test.skip(
    !process.env.CYNOSURE_SCENARIO_FIXTURE,
    "requires the scenario browser fixture",
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");
  const link = () =>
    page.getByRole("button", { name: "«Срок для клиента»", exact: true });
  const changes = async () =>
    (await (
      await request.get("/api/workflows/changes")
    ).json()) as ScenarioChange[];
  const history = (await (
    await request.get("/api/chat")
  ).json()) as ChatHistory;
  const proposal = history.messages.find((m) => m.body.kind === "decisions");
  if (!proposal || proposal.body.kind !== "decisions")
    throw new Error("Missing proposal");
  const proposalCard = page.locator(".chat-card").filter({
    has: page.getByRole("heading", {
      name: "Включить сценарий «Срок для клиента»?",
    }),
  });
  await expect(proposalCard.locator(".chat-question > p")).toHaveCount(0);
  const proposalGraph = proposalCard.locator(".scenario-graph");
  await expect(proposalGraph.getByText("По запросу")).toBeVisible();
  await expect(
    proposalGraph.getByText("Подтверждаю клиенту срок"),
  ).toBeVisible();
  expect(
    await proposalGraph.evaluate(
      (node) => node.scrollWidth <= node.clientWidth,
    ),
  ).toBe(true);
  await proposalCard.getByRole("button", { name: "Да", exact: true }).click();
  await expect(proposalCard.getByText("Сценарий включён")).toBeVisible();
  await expect.poll(async () => (await changes()).length).toBe(1);
  await expect(
    page.getByText("Добавлен сценарий «Срок для клиента»"),
  ).toBeVisible();
  const first = (await changes())[0];
  if (!first) throw new Error("Missing activation");
  // Leave the journal/API real; put the accepted change above later chat traffic.
  await page.route(/\/api\/chat\?/, async (route) => {
    const response = await route.fetch();
    const value: ChatHistory = await response.json();
    value.messages.push(
      ...Array.from({ length: 24 }, (_, i) => ({
        id: `extra-${i}`,
        position: String(200 + i),
        at_ms: String(Number(first.at_ms) + 1000 + i),
        reply_to: null,
        read_by_user: true,
        body: {
          kind: "user" as const,
          text: `Синтетическое сообщение ${i}`,
          read_by_assistant: true,
          reaction: null,
        },
      })),
    );
    await route.fulfill({ response, json: value });
  });
  // Disable from the API to create an unseen actual event while the browser is closed.
  await page.goto("about:blank");
  expect(
    (
      await request.post("/api/workflows/rules", {
        data: { action: "disable", name: first.name, revision: first.revision },
      })
    ).status(),
  ).toBe(204);
  await page.goto("/");
  const chip = page.getByRole("button", { name: "Сценарий изменён" });
  await expect(chip).toBeVisible();
  await expect(link()).not.toBeInViewport();
  await chip.click();
  await expect(link()).toBeInViewport();
  await expect.poll(async () => (await changes())[1]?.viewed).toBe(true);
  await link().click();
  const sheet = page.getByRole("dialog");
  await expect(sheet.getByText("Выключен", { exact: true })).toBeVisible();
  await sheet.getByText("До этого", { exact: true }).click();
  await expect(sheet.getByText("Включён", { exact: true })).toBeVisible();
  await sheet.getByRole("button", { name: "Вернуть как было" }).click();
  await expect.poll(async () => (await changes()).length).toBe(3);
  await expect(
    sheet
      .locator("section.scenario-version")
      .getByText("Включён", { exact: true }),
  ).toBeVisible();
  const graph = sheet.locator("section.scenario-version .scenario-graph");
  for (const label of ["Да", "Нет", "confirm", "wait"])
    await expect(
      graph
        .locator(".scenario-when")
        .filter({ hasText: new RegExp(`^если ${label}`) }),
    ).toBeVisible();
  for (const kind of ["Когда", "Ассистент", "Если", "Ваше решение", "Пауза"])
    await expect(
      graph.locator(`.scenario-step[data-step="${kind}"]`).first(),
    ).toBeVisible();
  await expect(
    graph.getByText(
      "только с вашего одобрения — обязательства перед клиентом",
      { exact: true },
    ),
  ).toHaveCount(1);
  await expect(
    graph.getByText(/^↺ снова → «Смотрю, ответил ли клиент»$/),
  ).toBeVisible();
  // Titled steps read in the user's words; untitled ones keep generic text.
  await expect(
    graph.getByText("Подтверждаю клиенту срок", { exact: true }),
  ).toBeVisible();
  await expect(
    graph.getByText("Какой вариант?", { exact: true }),
  ).toBeVisible();
  await expect(graph.getByText("fixture · confirm")).toHaveCount(0);
  await expect(graph.getByText(/^↪ дальше → «/)).toBeVisible();
  await expect(graph.getByText(/Synthetic .* prompt/)).toHaveCount(0);
  expect(
    await sheet.evaluate((node) => node.scrollWidth <= node.clientWidth),
  ).toBe(true);
  await page.keyboard.press("Escape");
  await expect(sheet).toBeHidden();
  await page.reload();
  for (const action of ["Добавлен", "Выключен", "Включён"]) {
    await expect(
      page.getByText(`${action} сценарий «Срок для клиента»`, { exact: true }),
    ).toHaveCount(1);
  }
  await expect(link()).toHaveCount(1);
  const input = page.getByRole("textbox", { name: "Сообщение" });
  await input.fill("/");
  await expect(page.locator(".slash-menu button b")).toHaveText([
    "/решения",
    "/задачи",
    "/списки",
    "/день",
    "/работа",
    "/сценарии",
  ]);
  await page.getByRole("menuitem", { name: /^\/сценарии/ }).click();
  await expect(
    page.getByRole("button", { name: "Срок для клиента", exact: true }),
  ).toBeVisible();
  await input.fill("/решения");
  await input.press("Enter");
  await expect(page.getByText("Нет решений.", { exact: true })).toBeVisible();
  const day = page.waitForResponse((r) => r.url().includes("/api/chat/day"));
  await input.fill("/де");
  await page.getByRole("menuitem", { name: /^\/день/ }).click();
  await day;
  // The fixture has no morning: the «День» reply says so from /api/chat/day.
  await expect(
    page.getByRole("heading", { name: "День", exact: true }).last(),
  ).toBeVisible();
  await expect(page.getByText("Утренней сводки ещё не было.")).toBeVisible();
});
