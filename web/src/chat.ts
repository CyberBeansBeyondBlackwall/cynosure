import { h, type VNode } from "snabbdom";
import type {
  AssistantWork,
  AutomationMode,
  AutomationRule,
  ChatAnswer,
  ChatChange,
  ChatDecisionRevision,
  ChatLink,
  ChatMessage,
  DecisionPage,
  EntityProfile,
  TodoRow,
  TodoStatus,
  TodoView,
  WorkflowRule,
  WorkflowRuleUpdate,
} from "../generated/api";
import type { Result } from "./api";
import {
  type AssistantProfile,
  learnedRules,
  type ProfileAction,
  type ProfileSection,
  profileApi,
  profileEditor,
  profileHistory,
  profileSummary,
  profileTitle,
  profileUnavailable,
  ruleLines,
} from "./assistant-profile";
import { type WorkSheet, workApi, workSheet, workView } from "./assistant-work";
import {
  type Contact,
  contactView,
  decisionDeck,
  plain,
  profileDetails,
  rich,
  sectionTitle,
} from "./chat-cards";
import {
  chatApi,
  chatLog,
  deepLink,
  href,
  pages,
  pendingLabel,
  unread,
} from "./chat-data";
import { type DayDetails, dayView } from "./chat-day";
import {
  activeLabel,
  overflowNote,
  type TodoSheet,
  todoApi,
  todoDetails,
  todoLists,
  todoWidget,
} from "./chat-todo";
import { alert, button } from "./ui";

type PreferenceSheet = {
  kind: "assistant-preference";
  section: ProfileSection;
  rule?: number;
  draft?: string;
  error?: string;
  stale?: boolean;
};
type Sheet =
  | PreferenceSheet
  | {
      kind: "decision-edit";
      message: ChatMessage;
      page: DecisionPage;
      text: string;
    }
  | TodoSheet
  | { kind: "entity"; label: string; data?: Result<EntityProfile> }
  | WorkSheet
  | { kind: "calendar"; details: DayDetails }
  | { kind: "assistant" }
  | { kind: "offer"; target: ChatLink }
  | { kind: "edit-rule" };
const views = [
  ["/задачи", "почта и дела"],
  ["/списки", "по понедельникам и жду от других"],
  ["/ждут", "решения для вас"],
  ["/должны", "кто мне что должен"],
  ["/сегодня", "день по времени"],
  ["/работа", "работа ассистента"],
] as const;
const localDay = new Intl.DateTimeFormat("ru", { dateStyle: "long" });
const localTime = new Intl.DateTimeFormat("ru", { timeStyle: "short" });
const instant = (m: ChatMessage) => new Date(Number(m.at_ms));

export function mountChat(paint: (v: VNode, profile: VNode) => void) {
  const log = chatLog();
  const selected = new Map<string, string>();
  const workReports = new Map<string, Result<AssistantWork> | undefined>();
  async function loadWork(id: string, saved = false) {
    workReports.set(id, undefined);
    const report = await (saved ? workApi.savedReport(id) : workApi.report(id));
    if (!active) return;
    const follow = saved && atEnd();
    workReports.set(id, report);
    render();
    if (follow) end();
  }
  async function openWork(next: WorkSheet) {
    show(next);
    if (next.kind === "work-details" && next.row.mail) {
      const mail = await workApi.conversation(next.row.mail.source);
      if (sheet === next) {
        sheet = { ...next, mail };
        render();
      }
    }
  }
  const reading = new Set<string>();
  const deciding = new Set<string>();
  let openedFrom: HTMLElement | null = null;
  let sheet: Sheet | null = null;
  const sheetParents: Sheet[] = [];
  let preferences: Result<AssistantProfile> | undefined;
  let preferencesBusy = false;
  let preferencesRead = 0;
  const preferenceNotices = new Map<string, ProfileSection | null>();

  async function refreshPreferences() {
    const read = ++preferencesRead;
    preferences = undefined;
    render();
    const result = await profileApi.get();
    if (!active || read !== preferencesRead) return;
    preferences = result;
    render();
  }
  function openPreference(section: ProfileSection, rule?: number) {
    pushSheet({ kind: "assistant-preference", section, rule });
  }
  function openPreferenceNotice(section: ProfileSection) {
    openRule("assistant");
    openPreference(section);
  }
  async function loadPreferenceNotice(id: string) {
    if (preferenceNotices.has(id)) return;
    preferenceNotices.set(id, null);
    const notice = await profileApi.notice(id);
    if (!active || !notice.ok || !notice.value) return;
    const follow = atEnd();
    preferenceNotices.set(id, notice.value);
    render();
    if (follow) end();
  }
  async function updatePreferences(
    open: PreferenceSheet,
    action: ProfileAction,
  ) {
    if (preferencesBusy || open.stale || sheet !== open || !preferences?.ok)
      return;
    preferencesBusy = true;
    open.error = undefined;
    const expected = preferences.value[open.section].revision;
    render();
    const result = await profileApi.update(open.section, expected, action);
    if (!active) return;
    preferencesBusy = false;
    if (result.ok) {
      preferences = result;
      backSheet();
    } else {
      open.stale = result.status === 409;
      open.error = open.stale
        ? "Настройки уже изменились. Скопируйте черновик, если хотите его сохранить, затем загрузите текущую версию."
        : result.message;
      render();
    }
  }
  function reloadPreferences() {
    // A rule's line number may now refer to a different rule.
    while (sheetParents.at(-1)?.kind === "assistant-preference")
      sheetParents.pop();
    sheet = sheetParents.pop() ?? null;
    void refreshPreferences();
  }
  let todos: TodoView | undefined;
  let todoError: string | null = null;
  let todoBusy = false;
  let todoRead = 0;
  async function refreshTodos() {
    const revision = ++todoRead;
    const result = await todoApi.view();
    if (!active || revision !== todoRead) return;
    if (result.ok) todos = result.value;
    todoError = result.ok ? null : result.message;
    render();
  }
  async function updateTodo(row: TodoRow, status: TodoStatus) {
    if (todoBusy) return;
    todoBusy = true;
    render();
    const result = await todoApi.update(row.id, row.status, status);
    await refreshTodos();
    if (!active) return;
    todoBusy = false;
    if (!result.ok) todoError = result.message;
    render();
  }
  function pushSheet(next: Sheet) {
    if (sheet) sheetParents.push(sheet);
    show(next);
  }
  function todoSender(row: TodoRow) {
    if (row.content.kind !== "mail") return;
    const { person, sender } = row.content;
    if (person) void profile(person, sender, Boolean(sheet));
    else pushSheet({ kind: "todo-sender", row });
  }
  function todoActions(message: string) {
    return {
      show: (row: TodoRow) => void showTodoDetail(row, message),
      sender: todoSender,
      update: (row: TodoRow, status: TodoStatus) =>
        void updateTodo(row, status),
      busy: todoBusy,
    };
  }
  async function showTodoDetail(row: TodoRow, message: string) {
    const open: TodoSheet = { kind: "todo-detail", row, message };
    pushSheet(open);
    if (row.content.kind !== "mail") return;
    const letter = await todoApi.letter(row.id);
    open.letter = letter;
    if (active && sheet === open) render();
  }
  function taskWidget(id: string) {
    return todoWidget(
      todos,
      todoActions(id),
      () => pushSheet({ kind: "todo-lists", message: id }),
      id,
      todoError,
      () => void refreshTodos(),
    );
  }
  function jumpTodo() {
    const widgets = thread?.querySelectorAll<HTMLElement>("[data-todo=tasks]");
    const latest = widgets?.[widgets.length - 1];
    if (latest) latest.scrollIntoView({ block: "start" });
    else void submit("/задачи");
  }
  let rule: AutomationRule | null = null;
  let ruleError: string | null = null;
  let ruleBusy = false;
  let workflowRules: WorkflowRule[] = [];
  let workflowError: string | null = null;
  let workflowBusy = false;
  const ruleLinks = new Map<string, number[]>();
  const loadingLinks = new Set<string>();
  let stream: EventSource | undefined;
  let observer: IntersectionObserver | undefined;
  let thread: HTMLElement | undefined;
  let reply: ChatLink | null = null;
  let input = "";
  let sending = false;
  let active = true;
  let offline = false;
  let ready = false;
  let backlogError: string | null = null;
  let error: string | null = null;
  let before: string | null = null;
  const entryLink = deepLink(location.search);

  const end = () => {
    if (thread) thread.scrollTop = thread.scrollHeight;
  };
  const atEnd = () =>
    !!thread &&
    thread.scrollHeight - thread.scrollTop - thread.clientHeight < 40;
  const anchor = (id: string) => document.getElementById(`chat-${id}`);
  const composer = () =>
    document.querySelector<HTMLInputElement>(".chat-compose input");
  function jump(link: ChatLink) {
    if (link.page) selected.set(link.message, link.page);
    render();
    anchor(link.message)?.scrollIntoView({ block: "start" });
  }
  async function resolveLink(link: ChatLink): Promise<ChatLink | null> {
    const through = log.cursor;
    const found = await chatApi.message(link);
    if (!active) return null;
    if (found.ok) {
      log.put(found.value, through);
      return { ...link, message: found.value.id };
    }
    error =
      found.status === 404 || found.status === 400
        ? "Сообщение или карточка не найдены."
        : found.message;
    return null;
  }
  function firstPending() {
    for (const message of log.ordered()) {
      const page = pages(message.body).find((p) => p.state === "pending");
      if (page) return { message: message.id, page: page.id };
    }
    return null;
  }
  function jumpPending() {
    const link = firstPending();
    if (link) jump(link);
  }
  function watch() {
    observer?.disconnect();
    if (!ready || !thread) return;
    observer = new IntersectionObserver(
      (entries) => {
        if (document.visibilityState !== "visible" || sheet) return;
        for (const entry of entries) {
          if (!entry.isIntersecting || entry.intersectionRect.height < 1)
            continue;
          const id = (entry.target as HTMLElement).dataset.message;
          const message = id && log.get(id);
          if (message && unread(message)) void markRead(message.id);
        }
      },
      { root: thread, threshold: 0.01 },
    );
    for (const element of thread.querySelectorAll("[data-unread]"))
      observer.observe(element);
  }
  async function markRead(id: string) {
    if (reading.has(id)) return;
    reading.add(id);
    const through = log.cursor;
    const r = await chatApi.read(id);
    reading.delete(id);
    if (r.ok) {
      log.put(r.value, through);
      render();
    }
  }
  function connect(cursor: string) {
    log.start(cursor);
    stream = new EventSource(
      `/api/chat/events?after=${encodeURIComponent(cursor)}`,
    );
    stream.addEventListener("chat", (e: MessageEvent<string>) => {
      const change: ChatChange = JSON.parse(e.data);
      const follow = change.created && atEnd();
      if (log.change(change)) {
        render();
        if (follow) end();
      }
    });
    stream.addEventListener("open", () => {
      offline = false;
      render();
    });
    stream.addEventListener("error", () => {
      offline = true;
      render();
    });
  }
  async function load() {
    backlogError = null;
    void refreshTodos();
    render();
    // The API has no unread or pending locator. Walk all keyset pages before
    // choosing the initial anchor, including decisions far behind the tail.
    do {
      const result = await chatApi.history(before);
      if (!active) return;
      if (!result.ok) {
        backlogError = result.message;
        render();
        return;
      }
      log.history(result.value);
      if (!stream) connect(result.value.cursor);
      before = result.value.next_before;
    } while (before !== null);
    const target = entryLink && (await resolveLink(entryLink));
    if (!active) return;
    const first = log.ordered().find(unread);
    ready = true;
    if (target) jump(target);
    else if (first) jump({ message: first.id, page: null });
    else {
      render();
      end();
    }
    watch();
  }
  async function answer(
    message: ChatMessage,
    page: DecisionPage,
    answer: ChatAnswer | "undo" | "reopen" | { text: string },
  ) {
    if (deciding.has(page.id)) return;
    deciding.add(page.id);
    error = null;
    render();
    const target = {
      message: message.id,
      page: page.id,
      revision: page.revision,
    };
    const revision: ChatDecisionRevision | null =
      answer === "reopen"
        ? { action: "reopen", target }
        : typeof answer === "object"
          ? { action: "edit", target, text: answer.text }
          : null;
    const r = revision
      ? await chatApi.revise(revision)
      : answer === "undo"
        ? await chatApi.undo(target)
        : await chatApi.decide({ target, answer: answer as ChatAnswer });
    if (!active) return;
    const through = log.cursor;
    // Never infer a decision (or an external effect) from the POST. A stale
    // tab fetches the entire current message, including other pages.
    const fresh = await chatApi.message({ message: message.id, page: page.id });
    if (fresh.ok) log.put(fresh.value, through);
    if (!r.ok)
      error = r.status === 409 ? "Карточка уже изменилась." : r.message;
    if (!fresh.ok) error = fresh.message;
    deciding.delete(page.id);
    render();
    if (r.ok && typeof answer === "object" && sheet?.kind === "decision-edit")
      dismiss();
    if (r.ok && (answer === "yes" || answer === "no")) {
      const address = { message: target.message, page: target.page };
      const offer = await chatApi.offer(address);
      if (active && !sheet && offer.ok && offer.value)
        show({ kind: "offer", target: address });
    }
  }
  function discuss(link: ChatLink) {
    reply = link;
    render();
    composer()?.focus({ preventScroll: true });
  }
  async function submit(text: string) {
    if (!text || sending || !ready) return;
    if (text === "/ждут" && !reply) {
      input = "";
      const field = composer();
      if (field) field.value = "";
      render();
      jumpPending();
      return;
    }
    error = null;
    sending = true;
    const respondingTo = reply;
    if (!reply && (text === "/задачи" || text === "/списки"))
      void refreshTodos();
    const through = log.cursor;
    render();
    const r = await chatApi.send({ text, reply_to: respondingTo });
    if (!active) return;
    sending = false;
    if (!r.ok) {
      error = r.message;
      render();
      return;
    }
    log.put(r.value, through);
    if (reply === respondingTo) reply = null;
    input = "";
    const field = composer();
    if (field) field.value = "";
    render();
    end();
  }
  function show(next: Sheet) {
    if (!sheet) openedFrom = document.activeElement as HTMLElement;
    sheet = next;
    ruleError = null;
    render();
    const modal = document.querySelector<HTMLDialogElement>(".chat-sheet");
    if (modal && !modal.open) modal.showModal();
  }
  function requestDismiss() {
    if (sheet?.kind === "offer") void saveRule("ask");
    else if (!ruleBusy && !preferencesBusy) dismiss();
  }
  async function refreshRule() {
    const fresh = await chatApi.automation();
    if (!active) return;
    if (fresh.ok) rule = fresh.value;
    ruleError = fresh.ok ? null : fresh.message;
    render();
  }
  async function refreshWorkflows() {
    const result = await chatApi.workflowRules();
    if (!active) return;
    if (result.ok) workflowRules = result.value;
    workflowError = result.ok ? null : result.message;
    render();
  }
  async function updateWorkflow(update: WorkflowRuleUpdate) {
    if (workflowBusy) return;
    workflowBusy = true;
    render();
    const saved = await chatApi.updateWorkflowRule(update);
    await refreshWorkflows();
    if (!active) return;
    workflowBusy = false;
    if (!saved.ok) workflowError = saved.message;
    render();
  }
  function openRule(kind: "assistant" | "edit-rule") {
    ruleError = null;
    show({ kind });
    void refreshRule();
    if (kind === "assistant") {
      void refreshWorkflows();
      void refreshPreferences();
    }
  }
  async function saveRule(mode: AutomationMode) {
    if (ruleBusy) return;
    const update =
      sheet?.kind === "offer"
        ? { kind: "offer" as const, target: sheet.target, mode }
        : sheet?.kind === "edit-rule" && rule
          ? {
              kind: "edit" as const,
              case: rule.case,
              revision: rule.revision,
              mode,
            }
          : null;
    if (!update) return;
    ruleBusy = true;
    ruleError = null;
    render();
    const saved = await chatApi.updateRule(update);
    if (!active) return;
    ruleBusy = false;
    if (saved.ok) {
      rule = saved.value;
      dismiss();
    } else if (saved.status === 409) {
      if (update.kind === "offer") dismiss();
      else {
        await refreshRule();
        ruleError = "Правило уже изменилось. Проверьте текущий выбор.";
        render();
      }
    } else {
      ruleError = saved.message;
      render();
    }
  }
  async function loadRuleLinks(id: string) {
    if (ruleLinks.has(id) || loadingLinks.has(id)) return;
    loadingLinks.add(id);
    const links = await chatApi.ruleLinks(id);
    loadingLinks.delete(id);
    if (active && links.ok) {
      ruleLinks.set(id, links.value);
      if (links.value.length) render();
    }
  }
  function dismiss() {
    document.querySelector<HTMLDialogElement>(".chat-sheet")?.close();
    sheet = null;
    sheetParents.length = 0;
    render();
    openedFrom?.focus({ preventScroll: true });
    openedFrom = null;
  }
  async function profile(id: string, label: string, nested = false) {
    const opening: Sheet = { kind: "entity", label };
    if (nested) pushSheet(opening);
    else show(opening);
    const data = await chatApi.profile(id);
    if (sheet === opening) {
      sheet = { ...opening, data };
      render();
    }
  }
  function backSheet() {
    sheet = sheetParents.pop() ?? null;
    render();
    const modal = document.querySelector<HTMLDialogElement>(".chat-sheet");
    if (modal) modal.scrollTop = 0;
    modal
      ?.querySelector<HTMLElement>(".chat-sheet-head button")
      ?.focus({ preventScroll: true });
  }
  function sheetView(open: Sheet) {
    let title: string;
    let content: VNode[];
    switch (open.kind) {
      case "decision-edit":
        title = "Правка сообщения";
        content = [
          h(
            "label.chat-edit-label",
            { attrs: { for: "decision-text" } },
            "Текст сообщения",
          ),
          h("textarea#decision-text.chat-decision-text", {
            props: { value: open.text },
            attrs: { rows: 6, disabled: deciding.has(open.page.id) },
            on: {
              input: (ev) => {
                open.text = (ev.target as HTMLTextAreaElement).value;
              },
            },
          }),
          ...(error ? [alert(error)] : []),
          button(
            "Сохранить правку",
            () => {
              if (open.text.trim())
                void answer(open.message, open.page, { text: open.text });
            },
            deciding.has(open.page.id),
          ),
        ];
        break;
      case "todo-lists":
        title = "Списки";
        content = todoLists(todos, todoActions(open.message));
        break;
      case "todo-sender":
        title =
          open.row.content.kind === "mail"
            ? open.row.content.sender
            : "Отправитель";
        content = [
          h(
            "p",
            open.row.content.kind === "mail" ? open.row.content.email : "",
          ),
        ];
        break;
      case "todo-detail": {
        const item = open.row.content;
        title = item.kind === "mail" ? item.subject : item.title;
        content = todoDetails(open, {
          profile: (id, label) => void profile(id, label, true),
          sender: () => todoSender(open.row),
          discuss: () => {
            dismiss();
            input = `О письме «${item.kind === "mail" ? item.subject : title}» (${open.row.source}): `;
            discuss({ message: open.message, page: null });
            const field = composer();
            if (field) field.value = input;
          },
        });
        break;
      }
      case "entity":
        title = open.data?.ok ? open.data.value.name.text : open.label;
        content = open.data?.ok
          ? profileDetails(open.data.value)
          : open.data
            ? [
                alert(
                  open.data.status === 404
                    ? "Профиль недоступен."
                    : open.data.message,
                ),
              ]
            : [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")];
        break;
      case "calendar":
        title = open.details.title;
        content = [
          h("p", open.details.interval),
          h("p.muted", open.details.zone),
        ];
        break;
      case "work-details":
      case "work-other":
      case "work-scenario":
        ({ title, content } = workSheet(open, profile, openWork, () =>
          openRule("edit-rule"),
        ));
        break;
      case "offer":
      case "edit-rule":
        title =
          open.kind === "offer"
            ? "Записывать напоминания при расхождении сроков без вопроса?"
            : "Изменить правило";
        content = [
          h(
            "p.muted",
            "Напоминание появится только в локальной истории. Письмо не отправляется.",
          ),
          ...(open.kind === "edit-rule" && rule
            ? [
                h(
                  "p",
                  rule.mode === "auto"
                    ? "Сейчас: записывать без вопроса"
                    : "Сейчас: сначала спрашивать",
                ),
              ]
            : []),
          ...(open.kind === "offer" || rule
            ? [
                button(
                  "Записывать без вопроса",
                  () => void saveRule("auto"),
                  ruleBusy,
                ),
                button(
                  "Сначала спрашивать",
                  () => void saveRule("ask"),
                  ruleBusy,
                ),
              ]
            : [h("p.muted", "Загрузка правила…")]),
        ];
        break;
      case "assistant-preference": {
        title =
          open.rule === undefined
            ? profileTitle[open.section]
            : "Поправить правило";
        if (!preferences?.ok) {
          content = profileUnavailable(
            preferences,
            () => void refreshPreferences(),
          );
          break;
        }
        const base = preferences.value[open.section];
        const locked = preferencesBusy || Boolean(open.stale);
        const save = (action: ProfileAction) =>
          void updatePreferences(open, action);
        if (open.section === "rules" && open.rule === undefined) {
          content = [
            learnedRules(base.text, (index) => openPreference("rules", index)),
          ];
        } else {
          content = profileEditor(
            open.section,
            base,
            open.rule,
            open.draft ??
              (open.rule === undefined
                ? base.text
                : (ruleLines(base.text)[open.rule] ?? "")),
            locked,
            (value) => {
              open.draft = value;
              render();
            },
            save,
          );
        }
        if (open.rule === undefined)
          content.push(...profileHistory(base, locked, save));
        if (open.error) content.push(alert(open.error));
        if (open.stale)
          content.push(button("Загрузить текущую версию", reloadPreferences));
        break;
      }
      case "assistant":
        title = "Cynosure";
        content = [
          ...profileSummary(
            preferences,
            () => void refreshPreferences(),
            () => openPreference("instructions"),
            (index) => openPreference("rules", index),
            () => openPreference("rules"),
          ),
          sectionTitle("Сценарии"),
        ];
        if (rule) {
          const at = new Date(Number(rule.changed_at_ms));
          const changed =
            at.toDateString() === new Date().toDateString()
              ? "изменено сегодня"
              : `изменено ${localDay.format(at)}`;
          content.push(
            h("div", [
              h("p", rule.label),
              h(
                "p.muted",
                `${rule.mode === "auto" ? "Без вопроса" : "Сначала спрашивать"} · ${changed}`,
              ),
              button("Изменить правило", () => openRule("edit-rule")),
            ]),
          );
        } else if (!workflowRules.length) {
          content.push(h("p.muted", "Нет сохранённых правил."));
        }
        if (workflowError) content.push(alert(workflowError));
        for (const {
          name,
          revision,
          enabled,
          version,
          restore,
        } of workflowRules) {
          content.push(
            h("section.workflow-rule", { key: name }, [
              h("h3", name),
              h("p", enabled ? "Включён · ручной запуск" : "Выключен"),
              h("code", version.commit),
              ...(enabled
                ? [
                    button(
                      "Выключить поток",
                      () =>
                        void updateWorkflow({
                          action: "disable",
                          name,
                          revision,
                        }),
                      workflowBusy,
                    ),
                  ]
                : []),
              ...restore.map(({ commit }) =>
                h("div", { key: commit }, [
                  h("code", commit),
                  button(
                    "Вернуть эту версию",
                    () =>
                      void updateWorkflow({
                        action: "restore",
                        name,
                        revision,
                        commit,
                      }),
                    workflowBusy,
                  ),
                ]),
              ),
            ]),
          );
        }
        break;
    }
    if (
      ruleError &&
      (open.kind === "assistant" ||
        open.kind === "offer" ||
        open.kind === "edit-rule")
    )
      content.push(alert(ruleError));
    return h(
      "dialog.chat-sheet",
      {
        attrs: { "aria-labelledby": "chat-sheet-title" },
        on: {
          cancel: (e: Event) => {
            e.preventDefault();
            requestDismiss();
          },
          click: (e: MouseEvent) => {
            if (e.target === e.currentTarget) requestDismiss();
          },
        },
      },
      [
        h("div.chat-sheet-content", [
          h("div.chat-sheet-handle", { attrs: { "aria-hidden": "true" } }),
          h("div.chat-sheet-head", [
            h("h2#chat-sheet-title", title),
            sheetParents.length
              ? button(
                  `‹ ${sheetParents.at(-1)?.kind === "todo-lists" ? "Списки" : "Назад"}`,
                  backSheet,
                  preferencesBusy,
                )
              : button("Закрыть", requestDismiss, ruleBusy),
          ]),
          ...content,
        ]),
      ],
    );
  }
  function quote(link: ChatLink) {
    const m = log.get(link.message);
    const page =
      link.page && m && pages(m.body).find((p) => p.id === link.page);
    if (page) return plain(page.card.question);
    if (link.page || !m) return "сообщение";
    const body = m.body as typeof m.body | Contact;
    if (body.kind === "user") return body.text;
    if (body.kind === "assistant" || body.kind === "service")
      return plain(body.text);
    if (body.kind === "contact") return body.name;
    return body.kind === "morning" ? "Утренняя сводка" : "Решения";
  }
  function messageView(message: ChatMessage) {
    const { id } = message;
    const body: typeof message.body | Contact = message.body as
      | typeof message.body
      | Contact;
    const isUser = body.kind === "user";
    const isService = body.kind === "service";
    const preferenceNotice = isService ? preferenceNotices.get(id) : null;
    const parent = message.reply_to && log.get(message.reply_to.message)?.body;
    const command =
      body.kind === "service" &&
      parent &&
      parent.kind === "user" &&
      parent.read_by_assistant
        ? parent.text.trim()
        : null;
    const todoCommand =
      command === "/задачи" &&
      body.kind === "service" &&
      plain(body.text) === "Задачи";
    const listCommand =
      command === "/списки" &&
      body.kind === "service" &&
      plain(body.text) === "Списки";
    const workCommand =
      command === "/работа" &&
      body.kind === "service" &&
      plain(body.text) === "Работа ассистента";
    const deck = () =>
      decisionDeck(pages(message.body), selected.get(id), {
        profile,
        select: (page) => {
          selected.set(id, page);
          render();
        },
        discuss: (page) => discuss({ message: id, page: page.id }),
        decide: (page, selection) => void answer(message, page, selection),
        blocked: (page) => deciding.has(page.id),
        when: (ms) =>
          message.body.kind === "morning"
            ? new Intl.DateTimeFormat("ru", {
                timeStyle: "short",
                timeZone: message.body.time_zone,
              }).format(ms)
            : localTime.format(ms),
        edit: (page) => {
          if (!page.card.draft) return;
          error = null;
          show({
            kind: "decision-edit",
            message,
            page,
            text: page.card.draft.text,
          });
        },
      });
    const decisionSection = () =>
      h("div.chat-section", [
        sectionTitle(
          "Решения",
          "decision",
          pages(message.body).some((p) => p.state === "pending"),
        ),
        pages(message.body).length
          ? deck()
          : h("p.chat-section-empty.muted", "Нет решений."),
      ]);
    let content: VNode;
    switch (body.kind) {
      case "decisions":
        content = body.pages.length
          ? decisionSection()
          : h(
              "p.chat-section-empty.muted",
              "Решения перенесены в утреннюю сводку.",
            );
        break;
      case "morning":
        content = h("div.chat-morning", [
          decisionSection(),
          taskWidget(id),
          ...(todos?.overflow ? [overflowNote(todos.overflow)] : []),
          workView(
            workReports.get(id),
            profile,
            openWork,
            () => void loadWork(id),
          ),
          h("div.chat-section", [
            sectionTitle("День", "day"),
            dayView(body, (details) => show({ kind: "calendar", details })),
          ]),
        ]);
        break;
      case "assistant":
      case "service":
        content = h("div.chat-text", [
          ...rich(body.text, profile),
          ...(preferenceNotice
            ? [
                " · ",
                button("Изменить", () =>
                  openPreferenceNotice(preferenceNotice),
                ),
              ]
            : []),
          ...(!preferenceNotice && isService && ruleLinks.get(id)?.includes(-1)
            ? [button("Изменить", () => openRule("edit-rule"))]
            : []),
        ]);
        break;
      case "user":
        content = h("div.chat-text", [
          body.text,
          ...(body.reaction ? [h("span.chat-reaction", body.reaction)] : []),
        ]);
        break;
      case "contact":
        content = contactView(body);
        break;
    }
    if (todoCommand)
      content = h("div", [
        taskWidget(id),
        ...(todos?.overflow ? [overflowNote(todos.overflow)] : []),
      ]);
    if (listCommand)
      content = h("section.chat-section", [
        sectionTitle("Списки", "task"),
        ...todoLists(todos, todoActions(id)),
      ]);
    if (workCommand)
      content = workView(
        workReports.get(id),
        profile,
        openWork,
        () => void loadWork(id, true),
      );
    const linked =
      todoCommand || listCommand || workCommand ? null : message.reply_to;
    const widget =
      body.kind === "morning" ||
      body.kind === "decisions" ||
      todoCommand ||
      listCommand ||
      workCommand;
    return h(
      "article.chat-message",
      {
        key: id,
        attrs: {
          id: `chat-${id}`,
          "data-message": id,
          "data-unread": unread(message),
        },
        class: { "chat-user": isUser, "chat-service": isService && !widget },
        hook: {
          insert: () => {
            if (isService && !workCommand) {
              void loadRuleLinks(id);
              if (!todoCommand && !listCommand) void loadPreferenceNotice(id);
            }
            if (body.kind === "morning" || workCommand)
              void loadWork(id, workCommand);
          },
          postpatch: () => {
            if (workCommand && !workReports.has(id)) void loadWork(id, true);
          },
        },
      },
      [
        h("div.chat-bubble", { class: { "chat-widget": widget } }, [
          ...(linked
            ? [
                h(
                  "a.chat-quote",
                  {
                    attrs: { href: href(linked) },
                    on: {
                      click: async (e: MouseEvent) => {
                        if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey)
                          return;
                        e.preventDefault();
                        const target =
                          !linked.page && log.get(linked.message)
                            ? linked
                            : await resolveLink(linked);
                        if (!active) return;
                        if (target) jump(target);
                        else render();
                      },
                    },
                  },
                  `↩ ${quote(linked)}`,
                ),
              ]
            : []),
          content,
        ]),
        h("div.chat-meta", [
          h(
            "time",
            { attrs: { datetime: instant(message).toISOString() } },
            localTime.format(instant(message)),
          ),
          ...(unread(message)
            ? [
                h("span.chat-unread", {
                  attrs: { "aria-label": "Непрочитано", role: "img" },
                }),
              ]
            : []),
          ...(isUser
            ? [h("span", body.read_by_assistant ? "прочитано" : "доставлено")]
            : []),
          ...(!isUser && !isService && !widget
            ? [button("Ответить", () => discuss({ message: id, page: null }))]
            : []),
        ]),
      ],
    );
  }
  function render() {
    if (!active) return;
    const rows: VNode[] = [];
    let lastDay = "";
    for (const m of ready ? log.ordered() : []) {
      const day = localDay.format(instant(m));
      if (day !== lastDay) {
        lastDay = day;
        rows.push(h("div.chat-date", { key: `date-${m.id}` }, day));
      }
      rows.push(messageView(m));
    }
    const count = log.pendingCount;
    paint(
      h("main.chat", [
        h(
          "div.chat-thread",
          {
            attrs: { "aria-label": "Лента чата", tabindex: 0 },
            hook: {
              insert: ({ elm }) => {
                thread = elm as HTMLElement;
              },
            },
          },
          [
            ...(!ready
              ? [
                  backlogError
                    ? alert(backlogError)
                    : h("p.muted", { attrs: { role: "status" } }, "Загрузка…"),
                  ...(backlogError
                    ? [button("Повторить загрузку", () => void load())]
                    : []),
                ]
              : []),
            ...(ready && !rows.length
              ? [h("p.muted", "В чате пока нет сообщений.")]
              : []),
            ...rows,
          ],
        ),
        h(
          "form.chat-compose",
          {
            on: {
              submit: (e: SubmitEvent) => {
                e.preventDefault();
                void submit(input.trim());
              },
            },
          },
          [
            ...(error ? [alert(error)] : []),
            ...(ready && count
              ? [
                  h(
                    "div.chat-pending",
                    { attrs: { "data-section": "decision" } },
                    [button(pendingLabel(count), jumpPending, !firstPending())],
                  ),
                ]
              : []),
            ...(ready && todos?.active
              ? [
                  h(
                    "div.chat-pending.chat-todo-chip",
                    { attrs: { "data-section": "task" } },
                    [button(activeLabel(todos.active), jumpTodo)],
                  ),
                ]
              : []),
            ...(reply
              ? [
                  h("div.chat-reply", [
                    h("span", `↩ ${quote(reply)}`),
                    button("Убрать ответ", () => {
                      reply = null;
                      render();
                    }),
                  ]),
                ]
              : []),
            ...(!reply && input.startsWith("/")
              ? [
                  h(
                    "div.chat-views",
                    views
                      .filter(([command]) => command.startsWith(input))
                      .map(([command, desc]) =>
                        button(
                          `${command} · ${desc}`,
                          () => void submit(command),
                          sending || !ready,
                        ),
                      ),
                  ),
                ]
              : []),
            h("div.chat-input", [
              h("input", {
                attrs: {
                  placeholder: "Сообщение или /",
                  "aria-label": "Сообщение",
                  readonly: sending,
                },
                on: {
                  input: (e: Event) => {
                    input = (e.target as HTMLInputElement).value;
                    render();
                  },
                },
              }),
              h(
                "button.primary",
                {
                  attrs: {
                    type: "submit",
                    "aria-label": "Отправить",
                    disabled: sending || !ready || !input.trim(),
                  },
                },
                "↑",
              ),
            ]),
          ],
        ),
        ...(sheet ? [sheetView(sheet)] : []),
      ]),
      h("div.chat-bar", [
        h(
          "span",
          { attrs: { role: "status" } },
          offline ? "Переподключение…" : ready ? "в сети" : "Подключение…",
        ),
        " · ",
        button("правила", () => openRule("assistant")),
      ]),
    );
    watch();
  }
  document.addEventListener("visibilitychange", watch);
  void load();
  return () => {
    active = false;
    stream?.close();
    observer?.disconnect();
    document.removeEventListener("visibilitychange", watch);
  };
}
