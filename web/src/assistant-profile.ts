import { h, type VNode } from "snabbdom";
import { type Result, request } from "./api";
import { sectionTitle } from "./chat-cards";
import { alert, button, muted } from "./ui";
import "./assistant-profile.css";

export type ProfileSection = "instructions" | "rules";
export type ProfileVersion = {
  text: string;
  revision: string | null;
  history: string[];
};
export type AssistantProfile = Record<ProfileSection, ProfileVersion>;
export type ProfileAction =
  | { action: "save"; text: string }
  | { action: "restore"; commit: string };

const endpoint = "/api/assistant-profile";
export const profileApi = {
  get: () => request<AssistantProfile>(endpoint),
  update: (
    section: ProfileSection,
    expected: string | null,
    action: ProfileAction,
  ) => request<AssistantProfile>(endpoint, { section, expected, ...action }),
  notice: (message: string) =>
    request<ProfileSection | null>(
      `${endpoint}/notices/${encodeURIComponent(message)}`,
    ),
};

export const profileTitle = {
  instructions: "Ваши инструкции",
  rules: "Что я запомнил",
};
const limits = { instructions: 1500, rules: 1000 } as const;
export const ruleLines = (text: string) => (text ? text.split("\n") : []);
const scalarCount = (text: string) => [...text].length;

function count(section: ProfileSection, text: string) {
  const used = scalarCount(text);
  return h(
    "p.muted.profile-count",
    {
      attrs: { id: "profile-count" },
      class: { "profile-over-limit": used > limits[section] },
    },
    `${used} / ${limits[section]}`,
  );
}

export function profileUnavailable(
  result: Result<AssistantProfile> | undefined,
  retry: () => void,
): VNode[] {
  if (!result)
    return [h("p.muted", { attrs: { role: "status" } }, "Загрузка настроек…")];
  if (result.ok) return [];
  return result.status === 404
    ? [muted("Настройки ассистента не подключены.")]
    : [alert(result.message), button("Повторить загрузку", retry)];
}

export function learnedRules(text: string, editRule: (index: number) => void) {
  const lines = ruleLines(text);
  return lines.length
    ? h(
        "ul.profile-rules",
        lines.map((line, index) =>
          h("li", [h("p", line), button("Поправить", () => editRule(index))]),
        ),
      )
    : muted("Пока нет запомненных правил.");
}

export function profileSummary(
  result: Result<AssistantProfile> | undefined,
  retry: () => void,
  editInstructions: () => void,
  editRule: (index: number) => void,
  rulesHistory: () => void,
): VNode[] {
  if (!result?.ok) return profileUnavailable(result, retry);
  const { instructions, rules } = result.value;
  return [
    h(
      "section.profile-preference",
      { attrs: { "aria-label": profileTitle.instructions } },
      [
        sectionTitle(profileTitle.instructions),
        instructions.text
          ? h("p.profile-instructions", instructions.text)
          : muted("Пока нет инструкций."),
        button("Редактировать", editInstructions),
      ],
    ),
    h(
      "section.profile-preference",
      { attrs: { "aria-label": profileTitle.rules } },
      [
        sectionTitle(profileTitle.rules),
        learnedRules(rules.text, editRule),
        ...(rules.history.some((commit) => commit !== rules.revision)
          ? [button("История правил", rulesHistory)]
          : []),
      ],
    ),
  ];
}

export function editorText(
  base: ProfileVersion,
  rule: number | undefined,
  draft: string | null,
) {
  if (rule === undefined) return draft ?? "";
  const lines = ruleLines(base.text);
  if (draft === null) lines.splice(rule, 1);
  else lines[rule] = draft.trim();
  return lines.join("\n");
}

export function profileEditor(
  section: ProfileSection,
  base: ProfileVersion,
  rule: number | undefined,
  draft: string,
  locked: boolean,
  input: (value: string) => void,
  save: (action: ProfileAction) => void,
): VNode[] {
  const text = editorText(base, rule, draft);
  const invalid =
    scalarCount(text) > limits[section] ||
    (rule !== undefined && (!draft.trim() || /[\r\n]/.test(draft)));
  return [
    h(
      "label.chat-edit-label",
      { attrs: { for: "profile-text" } },
      rule === undefined ? "Текст инструкций" : "Текст правила",
    ),
    h("textarea#profile-text.chat-decision-text", {
      props: { value: draft },
      attrs: {
        rows: rule === undefined ? 6 : 3,
        readonly: locked,
        "aria-describedby": "profile-count",
        "aria-invalid": String(invalid),
      },
      on: {
        input: (e: Event) => input((e.target as HTMLTextAreaElement).value),
      },
    }),
    count(section, text),
    button(
      "Сохранить",
      () => save({ action: "save", text }),
      locked || invalid || text === base.text,
    ),
    ...(rule === undefined
      ? []
      : [
          button(
            "Убрать правило",
            () => save({ action: "save", text: editorText(base, rule, null) }),
            locked,
          ),
        ]),
  ];
}

export function profileHistory(
  base: ProfileVersion,
  locked: boolean,
  restore: (action: ProfileAction) => void,
): VNode[] {
  const commits = base.history.filter((commit) => commit !== base.revision);
  if (!commits.length) return [];
  return [
    h("details.profile-history", [
      h("summary", "История версий"),
      ...commits.map((commit) =>
        h("div", { key: commit }, [
          h("code", commit.slice(0, 12)),
          button(
            "Вернуть эту версию",
            () => restore({ action: "restore", commit }),
            locked,
          ),
        ]),
      ),
    ]),
  ];
}
