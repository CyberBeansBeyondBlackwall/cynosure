import { h, type VNode } from "snabbdom";
import type {
  AssistantWork,
  AutomationMode,
  AutomationRule,
  ChatAnswer,
  ChatChange,
  ChatDay,
  ChatLink,
  ChatMessage,
  ChatWidget,
  DecisionPage,
  EntityProfile,
  MailNoticeLetter,
  MorningSummary,
  ScenarioChange,
  ScenarioDetail,
  TextPart,
  TodoRow,
  TodoStatus,
  TodoView,
  WorkflowRuleUpdate,
} from "../generated/api";
import { failure, type Result, request, retryable } from "./api";
import {
  activityLabels,
  assistantAvatar,
  assistantIdentity,
} from "./assistant-identity";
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
  decisionQuestion,
  plain,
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
import {
  type DayDetails,
  dayApi,
  dayCommandView,
  dayView,
  meetingFallback,
} from "./chat-day";
import { openDecisionGroups } from "./chat-decisions";
import { chatIcon, chatTicks } from "./chat-icon";
import {
  accountHeaders,
  actionHeader,
  chatOutbox,
  delayText,
  type Entry,
  entryStatus,
  forgetRetiredScope,
  type Outbox,
  overdue,
  rememberedScope,
  rememberScope,
  retiredScopeHeader,
  scopeHeader,
} from "./chat-outbox";
import { chatTime } from "./chat-time";
import {
  activeLabel,
  hiddenNote,
  morningTodos,
  overflowNote,
  type TodoSheet,
  todoApi,
  todoDetails,
  todoLists,
  todoWidget,
} from "./chat-todo";
import { waitLine } from "./decision-words";
import {
  type EntityOpen,
  entityApi,
  entityBody,
  entityLink,
} from "./entity-sheet";
import {
  type ScenarioSheet,
  scenarioApi,
  scenarioChip,
  scenarioDetails,
  scenarioLine,
  scenarioList,
  scenarioServiceText,
  scenarioTitle,
} from "./scenario-views";
import { sheetGestures, sheetStack } from "./sheet-stack";
import { slashComposer } from "./slash-menu";
import { alert, button, type LoadState, loadFeedback } from "./ui";
import { apiPath, inTelegram } from "./web-context";

type PreferenceSheet = {
  kind: "assistant-preference";
  section: ProfileSection;
  rule?: number;
  draft?: string;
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
  | ScenarioSheet
  | {
      kind: "entity";
      request: EntityOpen;
      data?: Result<EntityProfile>;
      fallback?: DayDetails;
    }
  | WorkSheet
  | { kind: "calendar"; details: DayDetails; pending?: boolean; error?: number }
  | { kind: "mail-notice"; data?: Result<MailNoticeLetter> }
  | { kind: "assistant" }
  | { kind: "offer"; target: ChatLink }
  | { kind: "edit-rule" }
  | { kind: "moves"; outcomes: TextPart[][] };

export function mountChat(
  paint: (v: VNode, settings: VNode, name: string, busy: string) => void,
  themeControl: ((repaint: () => void) => VNode) | undefined,
  telegram?: {
    link: ChatLink | null;
    setBack: (handler: (() => void) | null) => void;
    onResume: (handler: () => void) => () => void;
    onLoadAuthFailure: () => void;
  },
  demo?: { bind: (outbox?: Outbox) => void; settled: () => void },
) {
  const log = chatLog();
  let zone: string | undefined;
  let calendar = chatTime();
  let clock: { server: number; received: number } | undefined;
  let noticeGraceMs: number | undefined;
  const now = () =>
    clock ? clock.server + performance.now() - clock.received : Date.now();
  const serverNow = () => (clock ? now() : undefined);
  function sampleClock(value: string | null | undefined) {
    if (!value) return;
    const server = Number(value);
    if (!Number.isSafeInteger(server)) return;
    clock = { server, received: performance.now() };
    outbox?.scheduleDeadlines();
  }
  const selected = new Map<string, string>();
  const workReports = new Map<string, Result<AssistantWork> | undefined>();
  const days = new Map<string, Result<ChatDay> | undefined>();
  async function loadDay(id: string) {
    if (days.has(id)) return;
    days.set(id, undefined);
    const day = await dayApi.latest();
    if (!active) return;
    const follow = atEnd();
    days.set(id, day);
    render();
    if (follow) end();
  }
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
    if (next.kind === "work-scenario") {
      // Saved reports from before scenario IDs used the visible title only.
      const name =
        next.scenario.name ??
        (
          {
            "Утренняя сводка": "morning-digest",
            "Контроль поручений": "deadline-control",
            "Контроль сроков": "deadline-control",
            "Разбор почты": "mail-triage",
            "Перенос внутренних встреч": "internal-meeting-moves",
          } as Record<string, string>
        )[next.scenario.title];
      if (name) {
        const from = sheet;
        if (!latestScenario(name)) await refreshScenarios();
        if (!active || sheet !== from) return;
        if (latestScenario(name)) {
          openScenario(name);
          return;
        }
      }
    }
    show(next);
    if (next.kind === "work-details" && next.row.mail) {
      const mail = await workApi.conversation(next.row.mail.source);
      if (sheet === next) {
        sheet = { ...next, mail };
        render();
      }
    }
  }
  let openedFrom: HTMLElement | null = null;
  let sheet: Sheet | null = null;
  const stack = sheetStack<Sheet>();
  const pageKeys = new WeakMap<Sheet, number>();
  let pageKey = 0;
  let entering = false;
  const titleElement = () =>
    document.querySelector<HTMLElement>("#chat-sheet-title");
  let preferences: Result<AssistantProfile> | undefined;
  let preferencesRead = 0;
  const preferenceNotices = new Map<string, ProfileSection | null>();

  async function refreshPreferences() {
    const read = ++preferencesRead;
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
    const key = `preference:${open.section}`;
    if (pending(key) || sheet !== open || !preferences?.ok) return;
    const base = preferences.value[open.section];
    const preview =
      action.action === "save"
        ? action.text
        : base.history_text?.[action.commit];
    if (
      await outbox?.enqueue({
        kind: "preference",
        body: { section: open.section, expected: base.revision, ...action },
        preview,
      })
    ) {
      open.draft = undefined;
      if (sheet === open) backSheet();
    }
  }
  function shownPreferences() {
    if (!preferences?.ok) return preferences;
    const value = { ...preferences.value };
    for (const section of ["instructions", "rules"] as const) {
      const entry = pending(`preference:${section}`);
      if (entry?.kind === "preference" && entry.preview !== undefined)
        value[section] = {
          ...value[section],
          text: entry.preview,
          revision: null,
        };
    }
    return { ok: true as const, value };
  }
  function shownPreferencesValue(section: ProfileSection) {
    const visible = shownPreferences();
    return visible?.ok ? visible.value[section] : undefined;
  }
  let todos: TodoView | undefined;
  let todoError: number | null = null;
  let todoRead = 0;
  async function refreshTodos(quiet = false) {
    const revision = ++todoRead;
    const result = await todoApi.view();
    if (!active || revision !== todoRead) return result;
    if (result.ok) todos = result.value;
    if (result.ok || !quiet) todoError = result.ok ? null : result.status;
    render();
    return result;
  }
  function shownTodos(): TodoView | undefined {
    if (!todos) return undefined;
    const show = (row: TodoRow) => {
      const entry = pending(`todo:${row.id}`);
      return entry?.kind === "todo" ? { ...row, status: entry.body.to } : row;
    };
    const mail = todos.mail.map(show);
    const actions = todos.actions.map(show);
    return {
      ...todos,
      mail,
      actions,
      monday: todos.monday.map(show),
      active: [...mail, ...actions].filter((row) => row.status === "open")
        .length,
    };
  }
  function updateTodo(row: TodoRow, status: TodoStatus) {
    const previous = pending(`todo:${row.id}`);
    void outbox?.enqueue({
      kind: "todo",
      after: previous?.id,
      body: { id: row.id, from: row.status, to: status },
      label:
        row.content.kind === "mail" ? row.content.subject : row.content.title,
    });
  }
  function pushSheet(next: Sheet) {
    if (sheet) stack.push(sheet, titleElement()?.textContent ?? "Назад");
    show(next);
  }
  function todoSender(row: TodoRow) {
    if (row.content.kind !== "mail") return;
    const { person, sender } = row.content;
    if (person) profile(person, sender);
  }
  function todoActions(message: string) {
    return {
      show: (row: TodoRow) => void showTodoDetail(row, message),
      sender: todoSender,
      update: updateTodo,
      busy: !outbox,
      status: (id: string) => actionStatus(`todo:${id}`),
    };
  }
  async function showTodoDetail(row: TodoRow, message: string) {
    const body = log.get(message)?.body;
    const note =
      body?.kind === "morning"
        ? body.summary?.notes.find(
            ({ target }) => target.kind === "task" && target.id === row.id,
          )?.text
        : undefined;
    const open: TodoSheet = {
      kind: "todo-detail",
      row,
      message,
      ...(note ? { note } : {}),
    };
    pushSheet(open);
    if (row.content.kind !== "mail") return;
    const letter = await todoApi.letter(row.id);
    open.letter = letter;
    if (active && sheet === open) render();
  }
  function taskWidget(id: string, summary?: MorningSummary) {
    const visible = shownTodos();
    const selected = visible && morningTodos(visible, summary);
    const widget = todoWidget(
      selected?.view,
      todoActions(id),
      () => pushSheet({ kind: "todo-lists", message: id }),
      id,
      todoError,
      () => void refreshTodos(),
    );
    return selected?.hidden
      ? h("div", [widget, hiddenNote(selected.hidden)])
      : widget;
  }
  const currentTasks = (id: string) =>
    h("div", [
      taskWidget(id),
      ...(todos?.overflow ? [overflowNote(todos.overflow)] : []),
    ]);
  const currentLists = (id: string) =>
    h("section.chat-section", [
      sectionTitle("Списки", "task"),
      ...todoLists(shownTodos(), todoActions(id)),
    ]);
  function jumpTodo() {
    const widgets = thread?.querySelectorAll<HTMLElement>("[data-todo=tasks]");
    const latest = widgets?.[widgets.length - 1];
    seenTasks = todos;
    render();
    if (latest) latest.scrollIntoView({ block: "start" });
    else void submit("/задачи");
  }
  let rule: AutomationRule | null = null;
  let ruleError: number | null = null;
  let scenarios: ScenarioChange[] | undefined;
  let scenarioError: number | null = null;
  const scenarioDetailsByRevision = new Map<string, Result<ScenarioDetail>>();
  const scenarioLoading = new Map<string, Promise<Result<ScenarioDetail>>>();
  let refreshingScenarios: ReturnType<typeof scenarioApi.changes> | undefined;
  const latestScenario = (name: string) =>
    scenarios?.find((c) => c.latest && c.name === name);
  const unseenScenario = () =>
    scenarios
      ?.filter((c) => !c.viewed && !pending(`viewed:${c.revision}`))
      .at(-1);
  const ruleLinks = new Map<string, number[]>();
  const loadingLinks = new Set<string>();
  let stream: EventSource | undefined;
  let activity: string = "";
  let observer: IntersectionObserver | undefined;
  let thread: HTMLElement | undefined;
  let reply: ChatLink | null = null;
  let scenarioEdit: ScenarioChange | null = null;
  let input = "";
  let sending = false;
  let active = true;
  let offline = false;
  let ready = false;
  let loading = false;
  let scope: string | null = null;
  let outbox: Outbox | undefined;
  const pending = (key: string) => {
    const entry = outbox?.latest(key);
    return entry?.failed ? undefined : entry;
  };
  const actionStatus = (key: string) => {
    const entry = outbox?.latest(key);
    return entry && entryStatus(entry);
  };
  const statusLine = (key: string) => {
    const status = actionStatus(key);
    return status
      ? h("p.muted.action-status", { attrs: { role: "status" } }, status)
      : null;
  };
  const identity = assistantIdentity(
    render,
    () => (scope ? accountHeaders(scope) : {}),
    () => outbox,
  );
  const isUnread = (message: ChatMessage) =>
    unread(message) && !pending(`read:${message.id}`);
  const interactiveOffers = new Set<string>();
  let backlogError: number | null = null;
  let error: string | null = null;
  let before: string | null = null;
  const entryLink = telegram ? telegram.link : deepLink(location.search);
  let entryLinkError: number | null = null;
  const linkStates = new Map<string, LoadState>();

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
  async function resolveLink(
    link: ChatLink,
    onRetry?: () => void,
  ): Promise<Result<ChatLink>> {
    const through = log.cursor;
    const found = await chatApi.message(link, { onRetry });
    if (!found.ok) return found;
    if (active) log.put(found.value, through);
    return { ok: true, value: { ...link, message: found.value.id } };
  }
  const linkFeedback = (state: LoadState) =>
    loadFeedback(state === 400 ? 404 : state, {
      open: true,
      missing: "Сообщение или карточка не найдены.",
    });
  async function openLinkedMessage(link: ChatLink, source: string) {
    const state = linkStates.get(source);
    if (state === "opening" || state === "retrying") return;
    linkStates.set(source, "opening");
    render();
    const found = await resolveLink(link, () => {
      if (!active || linkStates.get(source) === "retrying") return;
      linkStates.set(source, "retrying");
      render();
    });
    if (!active) return;
    if (found.ok) {
      linkStates.delete(source);
      jump(found.value);
    } else {
      linkStates.set(source, found.status);
      render();
    }
  }
  function firstPending() {
    for (const message of log.ordered()) {
      const page = pages(message.body)
        .map(shownDecision)
        .find((p) => p.state === "pending");
      if (page) return { message: message.id, page: page.id };
    }
    return null;
  }
  let seenDecision: string | null = null;
  let seenTasks: TodoView | undefined;
  function jumpPending() {
    const link = firstPending();
    if (link) {
      seenDecision = link.page;
      jump(link);
      anchor(link.message)
        ?.querySelector("[data-section=decision]")
        ?.scrollIntoView({ block: "start" });
    }
  }
  function watch() {
    observer?.disconnect();
    if (!ready || !thread || offline) return;
    const decision = firstPending();
    const decisionTitle =
      decision &&
      anchor(decision.message)?.querySelector(
        ".chat-section-title[data-section=decision], .chat-card:not([inert]) h3",
      );
    const taskTitles = thread.querySelectorAll(
      ".chat-section-title[data-section=task]",
    );
    const taskTitle = taskTitles[taskTitles.length - 1];
    observer = new IntersectionObserver(
      (entries) => {
        if (document.visibilityState !== "visible" || sheet) return;
        let chipsChanged = false;
        for (const entry of entries) {
          if (!entry.isIntersecting || entry.intersectionRect.height < 1)
            continue;
          if (
            decision &&
            entry.target === decisionTitle &&
            seenDecision !== decision.page
          ) {
            seenDecision = decision.page;
            chipsChanged = true;
          }
          if (entry.target === taskTitle && seenTasks !== todos) {
            seenTasks = todos;
            chipsChanged = true;
          }
          const { message: id, scenarioUnseen } = (entry.target as HTMLElement)
            .dataset;
          if (scenarioUnseen) void viewScenario(scenarioUnseen);
          const message = id && log.get(id);
          if (message && isUnread(message)) void markRead(message.id);
        }
        if (chipsChanged) render();
      },
      { root: thread, threshold: 0.01 },
    );
    for (const element of thread.querySelectorAll(
      "[data-unread], [data-scenario-unseen]",
    ))
      observer.observe(element);
    if (decisionTitle && seenDecision !== decision?.page)
      observer.observe(decisionTitle);
    if (taskTitle && seenTasks !== todos) observer.observe(taskTitle);
  }
  function markRead(id: string) {
    if (!outbox?.latest(`read:${id}`))
      void outbox?.enqueue({ kind: "read", message: id });
  }
  function connect(cursor: string) {
    log.start(cursor);
    stream = new EventSource(
      apiPath(`/api/chat/events?after=${encodeURIComponent(cursor)}`),
    );
    stream.addEventListener("clock", (event: MessageEvent<string>) => {
      sampleClock(event.data);
      if (ready) render();
    });
    stream.addEventListener("chat", (e: MessageEvent<string>) => {
      const change: ChatChange = JSON.parse(e.data);
      const follow = change.created && atEnd();
      if (log.change(change)) {
        void refreshScenarios();
        render();
        if (follow) end();
      }
    });
    stream.addEventListener(
      "assistant-activity",
      (event: MessageEvent<string>) => {
        const value = event.data;
        if (!Object.hasOwn(activityLabels, value)) return;
        activity = activityLabels[value as keyof typeof activityLabels];
        render();
      },
    );
    stream.addEventListener("open", () => {
      offline = false;
      void outbox?.flush();
      render();
    });
    stream.addEventListener("error", () => {
      activity = "";
      offline = true;
      render();
      void checkAccount();
    });
  }
  let checkingAccount = false;
  async function checkAccount() {
    if (!active || !scope || checkingAccount) return;
    checkingAccount = true;
    try {
      const result = await request("/api/chat?limit=1", undefined, {
        headers: accountHeaders(scope),
        signal: AbortSignal.timeout(10_000),
      });
      if (
        active &&
        !result.ok &&
        (result.status === 401 || result.status === 412)
      )
        accountChanged(result.headers?.get(retiredScopeHeader) ?? null);
    } finally {
      checkingAccount = false;
    }
  }
  function useScope(next: string) {
    if (scope === next && outbox) return;
    outbox?.close();
    scope = next;
    outbox = chatOutbox(
      next,
      render,
      () => ready,
      deliver,
      accountChanged,
      (message) => {
        error = message ?? "Не удалось сохранить очередь на этом устройстве.";
        render();
      },
      serverNow,
    );
    demo?.bind(outbox);
  }
  function accountChanged(retired: string | null = null) {
    active = false;
    stream?.close();
    outbox?.close();
    forgetRetiredScope(retired);
    if (!telegram) rememberScope(null);
    // Drop all in-memory views before opening the current account.
    location.reload();
  }
  function syncFailure(read: { status: number; headers?: Headers }) {
    return read.status === 401 || read.status === 412
      ? failure(read.status, read.headers)
      : failure(read.status === 0 ? 0 : 503);
  }
  async function deliver(entry: Entry): Promise<Result<unknown>> {
    const through = log.cursor;
    const headers = accountHeaders(scope ?? "");
    const post = <T>(
      path: `/api/${string}`,
      body: object,
      extra?: Record<string, string>,
    ) =>
      request<T>(path, body, {
        headers: { ...headers, [actionHeader]: entry.id, ...extra },
        signal: AbortSignal.timeout(12_000),
      });
    switch (entry.kind) {
      case "delay": {
        const result = await post<ChatMessage | null>(
          "/api/chat/action-delays",
          {
            actions: entry.body.map(({ id, target, reason }) => ({
              id,
              target,
              reason,
            })),
          },
        );
        if (active && result.ok && result.value) log.put(result.value, through);
        return result;
      }
      case "message": {
        const follow = atEnd();
        const result = await post<ChatMessage>("/api/chat", entry.body, {
          "x-cynosure-send-id": entry.id,
        });
        if (active && result.ok) {
          log.put(result.value, through);
          if (follow) requestAnimationFrame(end);
        }
        return result;
      }
      case "decision":
      case "revise":
      case "undo": {
        const target = entry.kind === "undo" ? entry.body : entry.body.target;
        const path =
          entry.kind === "undo"
            ? "/api/chat/decisions/undo"
            : entry.kind === "revise"
              ? "/api/chat/decisions/revise"
              : "/api/chat/decisions";
        const link = { message: target.message, page: target.page };
        const result = await post(path, entry.body);
        if (!active) return result;
        if (result.ok || result.status === 409 || result.status === 404) {
          const cursor = log.cursor;
          const fresh = await chatApi.message(link, {
            headers,
            signal: AbortSignal.timeout(5000),
          });
          if (active && fresh.ok) log.put(fresh.value, cursor);
          if (!fresh.ok && fresh.status !== 404) return syncFailure(fresh);
        }
        if (
          entry.kind === "decision" &&
          interactiveOffers.delete(target.page) &&
          result.ok
        )
          void showOffer(link);
        return result;
      }
      case "read": {
        const result = await post<ChatMessage>(
          `/api/chat/messages/${encodeURIComponent(entry.message)}/read`,
          {},
        );
        if (active && result.ok) log.put(result.value, through);
        return result;
      }
      case "todo": {
        const result = await post("/api/todo", entry.body);
        if (result.ok || result.status === 409) {
          const fresh = await refreshTodos(true);
          if (!fresh.ok) return syncFailure(fresh);
        }
        return result;
      }
      case "viewed": {
        const result = await post(
          `/api/workflows/changes/${encodeURIComponent(entry.revision)}`,
          {},
        );
        if (active && result.ok)
          scenarios = scenarios?.map((change) =>
            change.revision === entry.revision
              ? { ...change, viewed: true }
              : change,
          );
        return result;
      }
      case "workflow": {
        const result = await post("/api/workflows/rules", entry.body);
        if (result.ok || result.status === 409) {
          await refreshingScenarios;
          const fresh = await refreshScenarios();
          if (!fresh.ok) return syncFailure(fresh);
          const revision = latestScenario(entry.body.name)?.revision;
          if (
            revision &&
            sheet?.kind === "scenario" &&
            sheet.name === entry.body.name
          ) {
            const detail = await loadScenarioDetail(revision);
            if (!detail.ok && detail.status !== 404) return syncFailure(detail);
          }
        }
        return result;
      }
      case "automation": {
        const result = await post<AutomationRule>(
          "/api/chat/automation",
          entry.body,
        );
        if (active && result.ok) rule = result.value;
        if (!result.ok && result.status === 409) await refreshRule();
        return result;
      }
      case "name": {
        const result = await post<{ name: string }>(
          "/api/assistant-name",
          entry.body,
        );
        if (active && result.ok) identity.saved(result.value.name);
        return result;
      }
      case "preference": {
        const result = await post<AssistantProfile>(
          "/api/assistant-profile",
          entry.body,
        );
        if (active && result.ok) {
          preferencesRead++;
          preferences = result;
        }
        if (!result.ok && result.status === 409) await refreshPreferences();
        return result;
      }
      case "demo": {
        const result = await post(
          entry.path,
          {},
          { "x-cynosure-live-morning": "start" },
        );
        if (result.ok) demo?.settled();
        return result;
      }
    }
  }
  async function showOffer(link: ChatLink) {
    const offer = await chatApi.offer(link);
    if (active && !sheet && offer.ok && offer.value)
      show({ kind: "offer", target: link });
  }
  async function load() {
    if (loading || ready) return;
    loading = true;
    backlogError = null;
    render();
    try {
      // Walk keyset pages before choosing the initial unread anchor.
      do {
        const result = await chatApi.history(before, {
          headers: before && scope ? accountHeaders(scope) : {},
          signal: AbortSignal.timeout(10_000),
        });
        if (!active) return;
        if (!result.ok) {
          if (result.status === 412)
            accountChanged(result.headers?.get(retiredScopeHeader) ?? null);
          else if (
            telegram &&
            (result.status === 401 || result.status === 403)
          ) {
            telegram.onLoadAuthFailure();
            return;
          } else {
            if (result.status === 0) {
              const previous = telegram ? null : rememberedScope();
              if (!scope && previous && !navigator.onLine) useScope(previous);
              offline = true;
            }
            if (!telegram && !retryable(result.status)) rememberScope(null);
            backlogError = result.status;
          }
          render();
          if (navigator.onLine && result.status === 0) retryLoad();
          return;
        }
        const verified = result.headers?.get(scopeHeader);
        if (!verified) {
          backlogError = 401;
          render();
          return;
        }
        if (scope && scope !== verified) {
          accountChanged();
          return;
        }
        const grace = Number(
          result.headers?.get("x-cynosure-missed-action-grace-ms") ?? NaN,
        );
        if (Number.isSafeInteger(grace) && grace >= 0) noticeGraceMs = grace;
        useScope(verified);
        if (!telegram) rememberScope(verified);
        log.history(result.value);
        if (!stream) {
          zone = result.headers?.get("x-cynosure-time-zone") ?? undefined;
          calendar = chatTime(zone);
          sampleClock(result.headers?.get("x-cynosure-now-ms"));
          connect(result.value.cursor);
          void identity.refresh();
        }
        before = result.value.next_before;
      } while (before !== null);
      offline = false;
      void refreshTodos();
      await refreshScenarios();
      const target = entryLink && (await resolveLink(entryLink));
      if (!active) return;
      const first = log.ordered().find(isUnread);
      ready = true;
      entryLinkError = target && !target.ok ? target.status : null;
      if (target?.ok) jump(target.value);
      else if (entryLinkError !== null) render();
      else if (first) jump({ message: first.id, page: null });
      else {
        render();
        end();
      }
      void outbox?.flush();
    } finally {
      loading = false;
    }
  }
  let retry: ReturnType<typeof setTimeout> | undefined;
  function retryLoad() {
    clearTimeout(retry);
    retry = setTimeout(() => {
      if (active && navigator.onLine) void load();
    }, 3000);
  }
  function networkChanged() {
    offline = !navigator.onLine;
    render();
    if (!offline) void load();
  }
  function shownDecision(page: DecisionPage): DecisionPage {
    const entry = pending(`decision:${page.id}`);
    if (!entry) return page;
    if (
      entry.kind === "decision" &&
      entry.body.target.revision === page.revision
    ) {
      return {
        ...page,
        state: entry.body.answer === "yes" ? "approved" : "rejected",
        change_until: entry.due,
        receipt: overdue(entry, serverNow())
          ? { kind: "delayed" }
          : page.receipt,
      };
    }
    if (
      entry.kind === "revise" &&
      (entry.body.target.revision === page.revision ||
        (entry.after && entry.body.target.revision === page.revision + 1))
    ) {
      const { body } = entry;
      const draft = page.card.draft;
      return {
        ...page,
        state: "pending",
        change_until: undefined,
        receipt: undefined,
        ...(body.action === "edit" && draft
          ? {
              card: { ...page.card, draft: { ...draft, text: body.text } },
              previous_drafts: [...page.previous_drafts, draft],
            }
          : {}),
      };
    }
    return entry.kind === "undo" && entry.body.revision === page.revision
      ? { ...page, state: "pending", undoable: false }
      : page;
  }
  async function answer(
    message: ChatMessage,
    page: DecisionPage,
    answer: ChatAnswer | "undo" | "reopen" | { text: string },
  ) {
    if (!outbox) return;
    const current = pending(`decision:${page.id}`);
    const after =
      answer === "reopen" &&
      current?.kind === "decision" &&
      current.due !== undefined
        ? current
        : undefined;
    if (current && !after) return;
    const open = sheet;
    const target = {
      message: message.id,
      page: page.id,
      revision: after ? after.body.target.revision + 1 : page.revision,
    };
    if (answer === "yes" || answer === "no") {
      if (!offline && navigator.onLine) interactiveOffers.add(page.id);
      const due =
        page.kind === "exact_approval"
          ? Math.min(now() + 5 * 60_000, page.respond_by ?? Infinity)
          : undefined;
      if (
        !(await outbox.enqueue({
          kind: "decision",
          body: { target, answer },
          due,
          noticeGraceMs,
          dueAt:
            due === undefined
              ? undefined
              : Date.now() + Math.max(0, due - now()),
          title: plain(page.card.question).trim().replace(/\?+$/, ""),
          notDone:
            answer === "yes" ? page.card.yes_not_done : page.card.no_not_done,
        }))
      )
        interactiveOffers.delete(page.id);
      return;
    }
    const saved = await (answer === "undo"
      ? outbox.enqueue({ kind: "undo", body: target })
      : outbox.enqueue({
          kind: "revise",
          after: after?.id,
          body:
            answer === "reopen"
              ? { action: "reopen", target }
              : { action: "edit", target, text: answer.text },
        }));
    if (saved && typeof answer === "object" && sheet === open) dismiss();
  }
  function discuss(link: ChatLink) {
    scenarioEdit = null;
    reply = link;
    render();
    composer()?.focus({ preventScroll: true });
  }
  function editScenario(change: ScenarioChange) {
    reply = null;
    scenarioEdit = change;
    dismiss();
    composer()?.focus({ preventScroll: true });
  }
  async function submit(text: string) {
    if (!text || sending || !outbox) return;
    if (text === "/ждут" && !reply && !scenarioEdit) {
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
    const editing = scenarioEdit;
    if (!reply && !editing && (text === "/задачи" || text === "/списки"))
      void refreshTodos();
    render();
    const saved = await outbox.enqueue({
      kind: "message",
      body: {
        text,
        reply_to: respondingTo,
        ...(editing ? { scenario_revision: editing.revision } : {}),
      },
    });
    if (!active) return;
    sending = false;
    if (!saved) {
      render();
      return;
    }
    if (reply === respondingTo) reply = null;
    if (scenarioEdit === editing) scenarioEdit = null;
    input = "";
    const field = composer();
    if (field) field.value = "";
    render();
    end();
  }
  function show(next: Sheet) {
    entering = !sheet;
    if (entering) openedFrom = document.activeElement as HTMLElement;
    if (!pageKeys.has(next)) pageKeys.set(next, ++pageKey);
    sheet = next;
    ruleError = null;
    render();
    const modal = document.querySelector<HTMLDialogElement>(".chat-sheet");
    if (modal && !modal.open) modal.showModal();
    if (modal?.hasAttribute("data-fixed"))
      titleElement()?.focus({ preventScroll: true });
  }
  const gestures = sheetGestures(requestDismiss);
  function requestDismiss() {
    if (sheet?.kind === "offer") void saveRule("ask");
    else dismiss();
  }
  async function refreshRule() {
    const fresh = await chatApi.automation();
    if (!active) return;
    if (fresh.ok) rule = fresh.value;
    ruleError = fresh.ok ? null : fresh.status;
    render();
  }
  function loadScenarioDetail(revision: string) {
    const loading = scenarioLoading.get(revision);
    if (loading) return loading;
    const request = scenarioApi.detail(revision).then((result) => {
      scenarioLoading.delete(revision);
      if (active) {
        scenarioDetailsByRevision.set(revision, result);
        render();
      }
      return result;
    });
    scenarioLoading.set(revision, request);
    return request;
  }
  function openScenario(name: string, mode: ScenarioSheet["mode"] = "flow") {
    const revision = latestScenario(name)?.revision;
    if (revision) void loadScenarioDetail(revision);
    pushSheet({ kind: "scenario", name, mode });
  }
  function refreshScenarios() {
    refreshingScenarios ??= (async () => {
      const result = await scenarioApi.changes();
      if (!active) return result;
      const nextError = result.ok ? null : result.status;
      const changed =
        scenarioError !== nextError ||
        (result.ok &&
          JSON.stringify(result.value) !== JSON.stringify(scenarios));
      scenarioError = nextError;
      if (!changed) return result;
      const wasAtEnd = atEnd();
      if (result.ok) scenarios = result.value;
      if (sheet?.kind === "scenario") {
        const revision = latestScenario(sheet.name)?.revision;
        if (revision && !scenarioDetailsByRevision.has(revision))
          void loadScenarioDetail(revision);
      }
      render();
      if (wasAtEnd && !sheet) end();
      return result;
    })().finally(() => {
      refreshingScenarios = undefined;
    });
    return refreshingScenarios;
  }
  function viewScenario(revision: string) {
    if (
      outbox?.latest(`viewed:${revision}`) ||
      scenarios?.find((change) => change.revision === revision)?.viewed
    )
      return;
    void outbox?.enqueue({ kind: "viewed", revision });
  }
  function jumpScenario(change: ScenarioChange) {
    document
      .getElementById(`scenario-${change.revision}`)
      ?.scrollIntoView({ block: "center" });
    viewScenario(change.revision);
  }
  function updateWorkflow(body: WorkflowRuleUpdate) {
    if (pending(`workflow:${body.name}`)) return;
    const details = scenarioDetailsByRevision.get(body.revision);
    if (!details?.ok) return;
    const { current, prior } = details.value;
    const preview = {
      ...details.value,
      current:
        body.action === "revert"
          ? (prior ?? { enabled: false, graph: null, restore_commit: null })
          : { ...current, enabled: body.action === "restore" },
      prior: current,
    };
    void outbox?.enqueue({ kind: "workflow", body, preview });
  }
  function openRule(kind: "assistant" | "edit-rule") {
    ruleError = null;
    show({ kind });
    void refreshRule();
    if (kind === "assistant") {
      if (scope) void identity.refresh();
      void refreshScenarios();
      void refreshPreferences();
    }
  }
  async function saveRule(mode: AutomationMode) {
    if (pending("automation")) return;
    const open = sheet;
    const body =
      open?.kind === "offer"
        ? { kind: "offer" as const, target: open.target, mode }
        : open?.kind === "edit-rule" && rule
          ? {
              kind: "edit" as const,
              case: rule.case,
              revision: rule.revision,
              mode,
            }
          : null;
    if (
      body &&
      (await outbox?.enqueue({ kind: "automation", body })) &&
      sheet === open
    )
      dismiss();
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
    stack.clear();
    render();
    openedFrom?.focus({ preventScroll: true });
    openedFrom = null;
  }
  async function openEntity(request: EntityOpen, fallback?: DayDetails) {
    const opening: Sheet = { kind: "entity", request, fallback };
    pushSheet(opening);
    opening.data = await entityApi.load(request);
    if (active && sheet === opening) render();
  }
  async function openMail(sequence: string) {
    const opening: Sheet = { kind: "mail-notice" };
    pushSheet(opening);
    opening.data = await chatApi.letter(sequence);
    if (active && sheet === opening) render();
  }
  function profile(id: string, label: string) {
    void openEntity({ id, label });
  }
  async function openMeeting(details: DayDetails) {
    const opening: Sheet = {
      kind: "calendar",
      details,
      pending: Boolean(details.meeting),
    };
    pushSheet(opening);
    if (!details.meeting) return;
    const identity = await entityApi.meeting(details.meeting);
    if (!active || sheet !== opening) return;
    if (!identity.ok) {
      opening.pending = false;
      if (identity.status !== 404) opening.error = identity.status;
      render();
      return;
    }
    const request: EntityOpen = {
      id: identity.value.id,
      label: details.title,
      context: "calendar",
      focus: ["agenda"],
      heading: {
        timeZone: details.zone,
        ...(details.group ? { group: { label: details.group } } : {}),
        ...(details.note ? { note: details.note } : {}),
      },
    };
    const data = await entityApi.load(request);
    if (!active || sheet !== opening) return;
    const resolved: Sheet = {
      kind: "entity",
      request,
      data,
      fallback: details,
    };
    pageKeys.set(resolved, pageKeys.get(opening) ?? ++pageKey);
    sheet = resolved;
    render();
  }
  function backSheet() {
    if (!stack.parent()) return dismiss();
    stack.back((page) => {
      sheet = page;
      render();
    });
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
            attrs: {
              rows: 6,
              disabled: Boolean(pending(`decision:${open.page.id}`)),
            },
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
            Boolean(pending(`decision:${open.page.id}`)),
          ),
        ];
        break;
      case "todo-lists":
        title = "Списки";
        content = todoLists(shownTodos(), todoActions(open.message));
        break;
      case "todo-detail": {
        const item = open.row.content;
        title = item.kind === "mail" ? item.subject : item.title;
        content = todoDetails(open, {
          profile: (id, label) =>
            void openEntity({
              id,
              label,
              context: "tasks",
              focus: ["status", "due"],
            }),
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
      case "entity": {
        const data = open.data;
        // A mailbox-only profile uses its email as the name.
        title =
          data?.ok && data.value.name.text !== data.value.email?.text
            ? data.value.name.text
            : open.request.label;
        content = data?.ok
          ? entityBody(
              data.value,
              open.request,
              (request) => void openEntity(request),
              zone,
            )
          : open.fallback && data?.status === 404
            ? meetingFallback(open.fallback)
            : data
              ? [
                  loadFeedback(data.status, {
                    open: true,
                    missing: "Карточка недоступна.",
                  }),
                ]
              : [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")];
        break;
      }
      case "mail-notice": {
        const data = open.data;
        title = data?.ok ? data.value.subject : "Письмо";
        if (data?.ok) {
          const received = Date.parse(data.value.received);
          const time = Number.isFinite(received)
            ? `${calendar.shortDate(received)}, ${calendar.time(received)}`
            : data.value.received;
          content = [
            h("p.muted", `${data.value.sender} · ${time}`),
            h("div.todo-letter", data.value.body),
          ];
        } else {
          content = data
            ? [
                loadFeedback(data.status, {
                  open: true,
                  missing: "Письмо недоступно.",
                }),
              ]
            : [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")];
        }
        break;
      }
      case "moves":
        title = "Сдвинется после ответа";
        content = [
          h(
            "ul.entity-list.chat-moves-list",
            open.outcomes.map((parts, i) =>
              h(
                "li",
                { key: i },
                parts.map((part) =>
                  part.kind === "entity"
                    ? entityLink(part.label, false, () =>
                        profile(part.id, part.label),
                      )
                    : part.kind === "text"
                      ? part.text
                      : part.label,
                ),
              ),
            ),
          ),
        ];
        break;
      case "calendar":
        title = open.details.title;
        content = [
          ...meetingFallback(open.details),
          ...(open.pending
            ? [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")]
            : []),
          ...(open.error === undefined
            ? []
            : [loadFeedback(open.error, { open: true })]),
        ];
        break;
      case "work-details":
      case "work-other":
      case "work-scenario":
        ({ title, content } = workSheet(open, profile, openWork));
        break;
      case "offer":
      case "edit-rule": {
        const automation = pending("automation");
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
                  (automation?.kind === "automation"
                    ? automation.body.mode
                    : rule.mode) === "auto"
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
                  Boolean(automation),
                ),
                button(
                  "Сначала спрашивать",
                  () => void saveRule("ask"),
                  Boolean(automation),
                ),
              ]
            : [h("p.muted", "Загрузка правила…")]),
        ];
        break;
      }
      case "assistant-preference": {
        title =
          open.rule === undefined
            ? profileTitle[open.section]
            : "Поправить правило";
        if (!preferences?.ok) {
          content = profileUnavailable(
            shownPreferences(),
            () => void refreshPreferences(),
          );
          break;
        }
        const base =
          shownPreferencesValue(open.section) ??
          preferences.value[open.section];
        const locked = Boolean(pending(`preference:${open.section}`));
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
        const status = statusLine(`preference:${open.section}`);
        if (status) content.push(status);
        break;
      }
      case "assistant": {
        title = "Настройки";
        content = [
          ...identity.editor(),
          ...profileSummary(
            shownPreferences(),
            () => void refreshPreferences(),
            () => openPreference("instructions"),
            (index) => openPreference("rules", index),
            () => openPreference("rules"),
          ),
        ];
        for (const section of ["instructions", "rules"] as const) {
          const status = statusLine(`preference:${section}`);
          if (status) content.push(status);
        }
        const scenarioItems = [sectionTitle("Сценарии")];
        const automation = pending("automation");
        const shownRule =
          rule ??
          (automation?.kind === "automation"
            ? {
                label: "Локальные напоминания при расхождении сроков",
                mode: automation.body.mode,
                changed_at_ms: String(now()),
              }
            : null);
        if (shownRule) {
          const at = new Date(Number(shownRule.changed_at_ms));
          const changed =
            calendar.day(at.getTime()) === calendar.day(now())
              ? "изменено сегодня"
              : `изменено ${calendar.date(at)}`;
          scenarioItems.push(
            h("div", [
              h("p", shownRule.label),
              h(
                "p.muted",
                `${(automation?.kind === "automation" ? automation.body.mode : shownRule.mode) === "auto" ? "Без вопроса" : "Сначала спрашивать"} · ${changed}`,
              ),
              button(
                "Изменить правило",
                () => openRule("edit-rule"),
                Boolean(automation),
              ),
            ]),
          );
        }
        const automationStatus = statusLine("automation");
        if (automationStatus) scenarioItems.push(automationStatus);
        scenarioItems.push(
          ...scenarioList(
            scenarios?.map((change) => {
              const action = pending(`workflow:${change.name}`);
              return change.latest && action?.kind === "workflow"
                ? { ...change, enabled: action.preview.current.enabled }
                : change;
            }),
            scenarioError,
            openScenario,
            now(),
            calendar,
          ),
        );
        content.push(
          h("section.profile-preference", scenarioItems),
          ...(themeControl
            ? [
                h("section.profile-preference", [
                  sectionTitle("Тема"),
                  themeControl(render),
                ]),
              ]
            : []),
          h("section.profile-preference", [
            sectionTitle("Каналы"),
            h("p", inTelegram ? "Telegram Mini App" : "Веб-чат"),
          ]),
          h("a.chat-inline", { attrs: { href: "#memory" } }, "Память"),
        );
        break;
      }
      case "scenario": {
        const change = latestScenario(open.name);
        title = scenarioTitle(open.name, change?.title);
        const entry = pending(`workflow:${open.name}`);
        content = change
          ? scenarioDetails(
              open,
              change,
              entry?.kind === "workflow"
                ? { ok: true, value: entry.preview }
                : scenarioDetailsByRevision.get(change.revision),
              now(),
              calendar,
              Boolean(entry),
              () =>
                void updateWorkflow({
                  action: "revert",
                  name: change.name,
                  revision: change.revision,
                }),
              () =>
                void updateWorkflow({
                  action: "disable",
                  name: change.name,
                  revision: change.revision,
                }),
              (commit) =>
                void updateWorkflow({
                  action: "restore",
                  name: change.name,
                  revision: change.revision,
                  commit,
                }),
              () => editScenario(change),
            )
          : [h("p.muted", "Сценарий недоступен.")];
        const status = statusLine(`workflow:${open.name}`);
        if (status) content.push(status);
        break;
      }
    }
    if (
      ruleError !== null &&
      (open.kind === "assistant" ||
        open.kind === "offer" ||
        open.kind === "edit-rule")
    )
      content.push(loadFeedback(ruleError));
    const playEnter = entering;
    entering = false;
    const fixed = !["decision-edit", "offer", "edit-rule"].includes(open.kind);
    const parent = stack.parent();
    const back = backSheet;
    const previous =
      parent && button([chatIcon("left"), h("span", parent.title)], back);
    return h(
      "dialog.chat-sheet",
      {
        attrs: {
          "aria-labelledby": "chat-sheet-title",
          "data-fixed": fixed,
          "data-enter": playEnter && fixed,
        },
        on: {
          ...gestures.on,
          cancel: (event: Event) => {
            event.preventDefault();
            if (parent) back();
            else requestDismiss();
          },
          click: (event: MouseEvent) => {
            if (gestures.consumeClick(event)) return;
            if (event.target !== event.currentTarget) return;
            const rect = (
              event.currentTarget as HTMLElement
            ).getBoundingClientRect();
            if (
              event.clientY < rect.top ||
              event.clientY >= rect.bottom ||
              event.clientX < rect.left ||
              event.clientX >= rect.right
            )
              requestDismiss();
          },
        },
      },
      [
        h("div.chat-sheet-content", [
          h("div.chat-sheet-grip", { attrs: { "aria-hidden": "true" } }, [
            h("div.chat-sheet-handle"),
          ]),
          h("div.chat-sheet-nav", previous ? [previous] : []),
          h("div.chat-sheet-scroll", { key: pageKeys.get(open) }, [
            h("h2#chat-sheet-title", { attrs: { tabindex: -1 } }, title),
            ...content,
          ]),
        ]),
      ],
    );
  }
  function quote(link: ChatLink) {
    const m = log.get(link.message);
    const page =
      link.page && m && pages(m.body).find((p) => p.id === link.page);
    if (page) return plain(decisionQuestion(page.card));
    if (link.page || !m) return "сообщение";
    const body = m.body as typeof m.body | Contact;
    if (body.kind === "user") return body.text;
    if (body.kind === "service") return plain(scenarioServiceText(body.text));
    if (body.kind === "assistant") return plain(body.text);
    if (body.kind === "contact") return body.name;
    if (body.kind === "widget") {
      switch (body.widget.kind) {
        case "day":
          return dayTitle(body.widget.day);
        case "tasks":
          return "Задачи";
        case "lists":
          return "Списки";
        case "entity":
          return body.widget.label;
        case "scenarios":
          return "Сценарии";
      }
    }
    return body.kind === "morning" ? "Утренняя сводка" : "Решения";
  }
  function dayTitle(day: ChatDay) {
    const label = new Intl.DateTimeFormat("ru", {
      dateStyle: "long",
      timeZone: "UTC",
    }).format(new Date(`${day.date}T00:00:00Z`));
    return `День · ${label}`;
  }
  function currentScenarios(name?: string | null) {
    return h("section.chat-section", [
      sectionTitle(name ? "Сценарий" : "Сценарии", "assistant"),
      ...scenarioList(
        name ? scenarios?.filter((change) => change.name === name) : scenarios,
        scenarioError,
        openScenario,
        now(),
        calendar,
      ),
    ]);
  }
  function widgetReply(widget: ChatWidget, id: string): VNode {
    switch (widget.kind) {
      case "day":
        return dayCommandView(
          { ok: true, value: widget.day },
          (details) => void openMeeting(details),
          dayTitle(widget.day),
        );
      case "tasks":
        return currentTasks(id);
      case "lists":
        return currentLists(id);
      case "scenarios":
        return currentScenarios(widget.name);
      case "entity": {
        const { label, profile } = widget;
        return h("section.chat-section", [
          sectionTitle("Профиль"),
          h("p", [
            entityLink(
              label,
              false,
              () =>
                void openEntity({
                  id: profile.entity,
                  label,
                  context: profile.context,
                  focus: profile.focus,
                  heading: {
                    timeZone: zone,
                    note: profile.note ?? undefined,
                  },
                }),
            ),
          ]),
        ]);
      }
    }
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
    const scenarioCommand =
      command === "/сценарии" &&
      body.kind === "service" &&
      plain(body.text) === "Сценарии";
    const decisionsCommand =
      command === "/решения" &&
      body.kind === "service" &&
      plain(body.text) === "Решения";
    const dayCommand =
      command === "/день" &&
      body.kind === "service" &&
      plain(body.text) === "День";
    const deck = (source = message, shown = pages(source.body)) =>
      decisionDeck(shown.map(shownDecision), selected.get(source.id), {
        profile,
        select: (page) => {
          selected.set(source.id, page);
          render();
        },
        discuss: (page) => discuss({ message: source.id, page: page.id }),
        decide: (page, selection) => void answer(source, page, selection),
        blocked: (page, action) => {
          if (!outbox) return true;
          const entry = pending(`decision:${page.id}`);
          return Boolean(
            entry && !(action === "reopen" && entry.kind === "decision"),
          );
        },
        status: (page) => actionStatus(`decision:${page.id}`),
        waiting: (page) =>
          page.repeats
            ? waitLine(
                page.repeats,
                Number(source.at_ms),
                source.body.kind === "morning" ? source.body.time_zone : zone,
                page.requester_plural,
              )
            : undefined,
        moves: (page) =>
          source.body.kind === "morning"
            ? (source.body.summary?.moves?.find((m) => m.decision === page.id)
                ?.outcomes ?? [])
            : [],
        openMoves: (_, outcomes) => pushSheet({ kind: "moves", outcomes }),
        when: (ms) =>
          source.body.kind === "morning"
            ? new Intl.DateTimeFormat("ru", {
                timeStyle: "short",
                timeZone: source.body.time_zone,
              }).format(ms)
            : calendar.time(ms),
        edit: (page) => {
          if (!page.card.draft) return;
          error = null;
          show({
            kind: "decision-edit",
            message: source,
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
          taskWidget(id, body.summary),
          ...(todos?.overflow ? [overflowNote(todos.overflow)] : []),
          workView(
            workReports.get(id),
            profile,
            openWork,
            () => void loadWork(id),
          ),
          h("div.chat-section", [
            sectionTitle("День", "day"),
            dayView(body, (details) => void openMeeting(details)),
          ]),
        ]);
        break;
      case "assistant":
      case "service":
        content = h("div.chat-text", [
          ...rich(
            isService ? scenarioServiceText(body.text) : body.text,
            profile,
            openMail,
          ),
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
      case "widget":
        content = widgetReply(body.widget, id);
        break;
    }
    if (todoCommand) content = currentTasks(id);
    if (listCommand) content = currentLists(id);
    if (workCommand)
      content = workView(
        workReports.get(id),
        profile,
        openWork,
        () => void loadWork(id, true),
      );
    if (scenarioCommand) content = currentScenarios();
    if (decisionsCommand) {
      const pending = openDecisionGroups(log.ordered(), (m) =>
        pages(m.body).map(shownDecision),
      );
      content = h("section.chat-section", [
        sectionTitle("Решения", "decision", pending.length > 0),
        ...pending.map(({ source, pages: shown }) =>
          h("div", { key: shown[0].id }, [deck(source, shown)]),
        ),
        ...(pending.length
          ? []
          : [h("p.chat-section-empty.muted", "Нет решений.")]),
      ]);
    }
    if (dayCommand)
      content = dayCommandView(
        days.get(id),
        (details) => void openMeeting(details),
      );
    const commandWidget =
      dayCommand ||
      todoCommand ||
      listCommand ||
      workCommand ||
      scenarioCommand ||
      decisionsCommand;
    const linked = commandWidget ? null : message.reply_to;
    const linkedState = linkStates.get(id);
    const widget =
      body.kind === "morning" ||
      body.kind === "decisions" ||
      body.kind === "widget" ||
      commandWidget;
    return h(
      "article.chat-message",
      {
        key: id,
        attrs: {
          id: `chat-${id}`,
          "data-message": id,
          "data-unread": isUnread(message),
        },
        class: { "chat-user": isUser, "chat-service": isService && !widget },
        hook: {
          insert: () => {
            if (dayCommand) void loadDay(id);
            else if (isService && !commandWidget) {
              void loadRuleLinks(id);
              void loadPreferenceNotice(id);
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
                      click: (e: MouseEvent) => {
                        if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey)
                          return;
                        e.preventDefault();
                        if (!linked.page && log.get(linked.message)) {
                          linkStates.delete(id);
                          jump(linked);
                        } else {
                          void openLinkedMessage(linked, id);
                        }
                      },
                    },
                  },
                  [chatIcon("reply"), h("span", quote(linked))],
                ),
                ...(linkedState === undefined
                  ? []
                  : [linkFeedback(linkedState)]),
              ]
            : []),
          content,
        ]),
        h("div.chat-meta", [
          ...(!isUser && !isService && !widget
            ? [assistantAvatar(16, identity.name())]
            : []),
          h(
            "time",
            {
              attrs: {
                datetime: new Date(Number(message.at_ms)).toISOString(),
              },
            },
            calendar.time(Number(message.at_ms)),
          ),
          ...(isUnread(message)
            ? [
                h("span.chat-unread", {
                  attrs: { "aria-label": "Непрочитано", role: "img" },
                }),
              ]
            : []),
          ...(isUser
            ? [
                h(
                  "span.chat-read",
                  {
                    attrs: {
                      role: "img",
                      "aria-label": body.read_by_assistant
                        ? "прочитано"
                        : "доставлено",
                    },
                  },
                  [chatTicks(body.read_by_assistant)],
                ),
              ]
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
    telegram?.setBack(
      sheet
        ? () => {
            if (stack.parent()) backSheet();
            else requestDismiss();
          }
        : null,
    );
    const rows: VNode[] = [];
    let lastDay = "";
    const messages = ready
      ? log
          .ordered()
          // A decisions message whose pages moved into a morning carousel
          // has nothing left to show; the decisions live in the morning.
          .filter((m) => !(m.body.kind === "decisions" && !m.body.pages.length))
          .map((m) => ({
            id: m.id,
            at: Number(m.at_ms),
            view: () => messageView(m),
          }))
      : [];
    const events = ready
      ? (scenarios ?? []).map((change) => ({
          id: `scenario-${change.revision}`,
          at: Number(change.at_ms),
          view: () =>
            h(
              "article.chat-message.chat-service.scenario-change",
              {
                key: `scenario-${change.revision}`,
                attrs: {
                  id: `scenario-${change.revision}`,
                  ...(change.viewed ||
                  outbox?.latest(`viewed:${change.revision}`)
                    ? {}
                    : { "data-scenario-unseen": change.revision }),
                },
              },
              [
                h(
                  "div.chat-bubble",
                  scenarioLine(change, () => {
                    void viewScenario(change.revision);
                    openScenario(change.name, "change");
                  }),
                ),
                statusLine(`viewed:${change.revision}`),
              ],
            ),
        }))
      : [];
    const currentTime = now();
    for (const item of [...messages, ...events].sort((a, b) => a.at - b.at)) {
      const day = calendar.label(item.at, currentTime);
      if (day !== lastDay) {
        lastDay = day;
        rows.push(h("div.chat-date", { key: `date-${item.id}` }, day));
      }
      rows.push(item.view());
    }
    const unseen = ready ? unseenScenario() : undefined;
    const visibleTodos = shownTodos();
    const count = Math.max(
      0,
      log.pendingCount +
        log
          .ordered()
          .reduce(
            (change, message) =>
              change +
              pages(message.body).reduce(
                (delta, page) =>
                  delta +
                  Number(shownDecision(page).state === "pending") -
                  Number(page.state === "pending"),
                0,
              ),
            0,
          ),
    );
    const pending = ready && count ? firstPending() : null;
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
                  backlogError !== null
                    ? loadFeedback(backlogError)
                    : h("p.muted", { attrs: { role: "status" } }, "Загрузка…"),
                  ...(backlogError !== null
                    ? [button("Повторить загрузку", () => void load())]
                    : []),
                ]
              : []),
            ...(entryLinkError === null ? [] : [linkFeedback(entryLinkError)]),
            ...(ready && !rows.length
              ? [h("p.muted", "В чате пока нет сообщений.")]
              : []),
            ...rows,
            ...(outbox?.entries() ?? [])
              .filter(
                (entry) =>
                  entry.kind === "message" ||
                  entry.kind === "delay" ||
                  (entry.failed &&
                    !entry.reported &&
                    entry.kind !== "read" &&
                    entry.kind !== "viewed") ||
                  (!ready && entry.kind === "decision"),
              )
              .map(queuedRow),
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
            h("div.chat-chips", [
              ...(pending && pending.page !== seenDecision
                ? [
                    h(
                      "div.chat-pending",
                      { attrs: { "data-section": "decision" } },
                      [
                        button(
                          [h("span", pendingLabel(count)), chatIcon("up")],
                          jumpPending,
                        ),
                      ],
                    ),
                  ]
                : []),
              ...(ready && visibleTodos?.active && todos !== seenTasks
                ? [
                    h(
                      "div.chat-pending",
                      { attrs: { "data-section": "task" } },
                      [
                        button(
                          [
                            h("span", activeLabel(visibleTodos.active)),
                            chatIcon("up"),
                          ],
                          jumpTodo,
                        ),
                      ],
                    ),
                  ]
                : []),
              ...(unseen ? [scenarioChip(() => jumpScenario(unseen))] : []),
            ]),
            ...(reply || scenarioEdit
              ? [
                  h("div.chat-reply", [
                    h("span", [
                      chatIcon("reply"),
                      scenarioEdit
                        ? `Изменить «${scenarioTitle(scenarioEdit.name, scenarioEdit.title)}»`
                        : reply
                          ? quote(reply)
                          : "",
                    ]),
                    button("Убрать ответ", () => {
                      reply = null;
                      scenarioEdit = null;
                      render();
                    }),
                  ]),
                ]
              : []),
            slashComposer(
              reply || scenarioEdit ? "" : input,
              (command) => void submit(command),
              sending || !outbox,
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
                      disabled: sending || !outbox || !input.trim(),
                    },
                  },
                  [chatIcon("up")],
                ),
              ]),
            ),
          ],
        ),
        ...(sheet ? [sheetView(sheet)] : []),
      ]),
      h(
        "button.header-settings",
        {
          attrs: {
            type: "button",
            "aria-label": "Настройки",
            "aria-haspopup": "dialog",
          },
          on: { click: () => openRule("assistant") },
        },
        [chatIcon("settings")],
      ),
      identity.name(),
      offline ? "" : activity,
    );
    watch();
  }
  function queuedRow(entry: Entry) {
    if (entry.kind === "delay") {
      const published = new Set(
        log
          .ordered()
          .flatMap((message) =>
            message.body.kind === "service" &&
            (entry.recordedAt === undefined ||
              Number(message.at_ms) >= entry.recordedAt)
              ? plain(message.body.text).split("\n")
              : [],
          ),
      );
      const lines = entry.body
        .map(delayText)
        .filter((line) => !published.has(line));
      return lines.length
        ? h("article.chat-message.chat-service", { key: entry.id }, [
            h(
              "div.chat-bubble",
              lines.map((line) => h("div", line)),
            ),
          ])
        : null;
    }
    const target =
      entry.kind === "decision" || entry.kind === "revise"
        ? entry.body.target
        : entry.kind === "undo"
          ? entry.body
          : entry.kind === "message"
            ? entry.body.reply_to
            : null;
    const label =
      entry.kind === "message"
        ? entry.body.text
        : entry.kind === "decision"
          ? `Ответ «${entry.body.answer === "yes" ? "Да" : "Нет"}»`
          : entry.kind === "todo"
            ? entry.label || "Задача"
            : entry.kind === "workflow"
              ? scenarioTitle(entry.body.name)
              : entry.kind === "name"
                ? "Имя ассистента"
                : entry.kind === "preference"
                  ? profileTitle[entry.body.section]
                  : entry.kind === "automation"
                    ? "Правило сценария"
                    : entry.kind === "demo"
                      ? "Запуск демо"
                      : "Изменение решения";
    const status = entryStatus(entry);
    const linkSource = `queued:${entry.id}`;
    const linkedState = linkStates.get(linkSource);
    return h("div.chat-queued", { key: entry.id, attrs: { role: "status" } }, [
      h("div", label),
      ...(target
        ? [
            button(
              [chatIcon("reply"), h("span", "К карточке")],
              () => {
                if (log.get(target.message)) {
                  linkStates.delete(linkSource);
                  jump(target);
                } else if (ready) void openLinkedMessage(target, linkSource);
              },
              !ready,
            ),
          ]
        : []),
      ...(linkedState === undefined ? [] : [linkFeedback(linkedState)]),
      ...(status ? [h("small", status)] : []),
      ...(entry.failed
        ? [button("Скрыть", () => void outbox?.dismiss(entry.id))]
        : []),
    ]);
  }
  const stopResume = telegram?.onResume(() => void checkAccount());
  window.addEventListener("online", networkChanged);
  window.addEventListener("offline", networkChanged);
  document.addEventListener("visibilitychange", watch);
  void load();
  const scenarioTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void refreshScenarios();
  }, 5000);
  return () => {
    stopResume?.();
    window.clearInterval(scenarioTimer);
    active = false;
    telegram?.setBack(null);
    clearTimeout(retry);
    outbox?.close();
    demo?.bind();
    window.removeEventListener("online", networkChanged);
    window.removeEventListener("offline", networkChanged);
    stream?.close();
    observer?.disconnect();
    document.removeEventListener("visibilitychange", watch);
  };
}
