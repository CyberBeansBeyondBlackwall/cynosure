import { h, type VNode } from "snabbdom";
import type {
  AssistantWork,
  AutomationMode,
  AutomationRule,
  ChatAnswer,
  ChatChange,
  ChatDay,
  ChatDecisionRevision,
  ChatLink,
  ChatMessage,
  DecisionPage,
  EntityProfile,
  MorningSummary,
  ScenarioChange,
  ScenarioDetail,
  TextPart,
  TodoRow,
  TodoStatus,
  TodoView,
  WorkflowRuleUpdate,
} from "../generated/api";
import type { Result } from "./api";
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
  chatOutbox,
  type Entry,
  entryStatus,
  rememberedScope,
  rememberScope,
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
import { alert, button } from "./ui";
import { apiPath, inTelegram } from "./web-context";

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
  | ScenarioSheet
  | {
      kind: "entity";
      request: EntityOpen;
      data?: Result<EntityProfile>;
      fallback?: DayDetails;
    }
  | WorkSheet
  | { kind: "calendar"; details: DayDetails; pending?: boolean }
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
  },
) {
  const log = chatLog();
  let zone: string | undefined;
  let calendar = chatTime();
  let clock: { server: number; received: number } | undefined;
  const now = () =>
    clock ? clock.server + performance.now() - clock.received : Date.now();
  function sampleClock(value: string | null | undefined) {
    if (!value) return;
    const server = Number(value);
    if (!Number.isSafeInteger(server)) return;
    clock = { server, received: performance.now() };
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
  const stack = sheetStack<Sheet>();
  const pageKeys = new WeakMap<Sheet, number>();
  let pageKey = 0;
  let entering = false;
  const titleElement = () =>
    document.querySelector<HTMLElement>("#chat-sheet-title");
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
    stack.discard((page) => page.kind === "assistant-preference");
    backSheet();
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
      update: (row: TodoRow, status: TodoStatus) =>
        void updateTodo(row, status),
      busy: todoBusy,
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
    const selected = todos && morningTodos(todos, summary);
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
  function jumpTodo() {
    const widgets = thread?.querySelectorAll<HTMLElement>("[data-todo=tasks]");
    const latest = widgets?.[widgets.length - 1];
    seenTasks = todos;
    render();
    if (latest) latest.scrollIntoView({ block: "start" });
    else void submit("/задачи");
  }
  let rule: AutomationRule | null = null;
  let ruleError: string | null = null;
  let ruleBusy = false;
  let scenarios: ScenarioChange[] | undefined;
  let scenarioError: string | null = null;
  const scenarioReading = new Set<string>();
  const scenarioDetailsByRevision = new Map<string, Result<ScenarioDetail>>();
  const scenarioLoading = new Set<string>();
  let refreshingScenarios: Promise<void> | undefined;
  const latestScenario = (name: string) =>
    scenarios?.find((c) => c.latest && c.name === name);
  const unseenScenario = () =>
    scenarios
      ?.filter((c) => !c.viewed && !scenarioReading.has(c.revision))
      .at(-1);
  let workflowError: string | null = null;
  let workflowBusy = false;
  const ruleLinks = new Map<string, number[]>();
  const loadingLinks = new Set<string>();
  let stream: EventSource | undefined;
  let activity: string = "";
  let observer: IntersectionObserver | undefined;
  let thread: HTMLElement | undefined;
  let reply: ChatLink | null = null;
  let input = "";
  let sending = false;
  let active = true;
  let offline = false;
  let ready = false;
  let loading = false;
  let scope: string | null = null;
  const identity = assistantIdentity(render, () =>
    scope ? accountHeaders(scope) : {},
  );
  let outbox: ReturnType<typeof chatOutbox> | undefined;
  const interactiveOffers = new Set<string>();
  let backlogError: string | null = null;
  let error: string | null = null;
  let before: string | null = null;
  const entryLink = telegram ? telegram.link : deepLink(location.search);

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
          if (message && unread(message)) void markRead(message.id);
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
    });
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
      !telegram,
    );
  }
  function accountChanged() {
    outbox?.close();
    if (!telegram) rememberScope(null);
    // Drop all in-memory views before opening the current account.
    location.reload();
  }
  async function deliver(entry: Entry) {
    const through = log.cursor;
    const headers = accountHeaders(scope ?? "");
    const options = { headers, signal: AbortSignal.timeout(12_000) };
    if (entry.kind === "message") {
      const follow = atEnd();
      const result = await chatApi.send(entry.body, {
        ...options,
        headers: { ...headers, "x-cynosure-send-id": entry.id },
      });
      if (active && result.ok) {
        log.put(result.value, through);
        render();
        if (follow) end();
      }
      return result;
    }
    const { target } = entry.body;
    const link = { message: target.message, page: target.page };
    const result = await chatApi.decide(entry.body, options);
    if (!active) return result;
    if (!result.ok) interactiveOffers.delete(target.page);
    if (result.ok || result.status === 409) {
      // Even on conflict, fetch the whole current message. The stable page
      // may have moved; never substitute its new revision into this write.
      const cursor = log.cursor;
      const fresh = await chatApi.message(link, {
        headers,
        signal: AbortSignal.timeout(5000),
      });
      if (active && fresh.ok) log.put(fresh.value, cursor);
    }
    if (result.ok && interactiveOffers.delete(target.page))
      void showOffer(link);
    return result;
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
          if (result.status === 412) accountChanged();
          else if (result.status === 0) {
            const previous = telegram ? null : rememberedScope();
            if (!scope && previous && !navigator.onLine) useScope(previous);
            offline = true;
            backlogError = "История чата доступна при подключении.";
          } else {
            if (!telegram) rememberScope(null);
            backlogError = result.message;
          }
          render();
          if (navigator.onLine && result.status === 0) retryLoad();
          return;
        }
        const verified = result.headers?.get(scopeHeader);
        if (!verified) {
          backlogError = "Не удалось подтвердить аккаунт чата.";
          render();
          return;
        }
        if (scope && scope !== verified) {
          accountChanged();
          return;
        }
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
      const first = log.ordered().find(unread);
      ready = true;
      if (target) jump(target);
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
    if (answer === "yes" || answer === "no") {
      if (!offline && navigator.onLine) interactiveOffers.add(page.id);
      const saved = await outbox?.enqueue({
        kind: "decision",
        body: { target, answer },
      });
      if (!saved) interactiveOffers.delete(page.id);
      deciding.delete(page.id);
      render();
      return;
    }
    const revision: ChatDecisionRevision | null =
      answer === "reopen"
        ? { action: "reopen", target }
        : typeof answer === "object"
          ? { action: "edit", target, text: answer.text }
          : null;
    const r = revision
      ? await chatApi.revise(revision)
      : await chatApi.undo(target);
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
  }
  function discuss(link: ChatLink) {
    reply = link;
    render();
    composer()?.focus({ preventScroll: true });
  }
  async function submit(text: string) {
    if (!text || sending || !outbox) return;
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
    render();
    const saved = await outbox.enqueue({
      kind: "message",
      body: { text, reply_to: respondingTo },
    });
    if (!active) return;
    sending = false;
    if (!saved) {
      render();
      return;
    }
    if (reply === respondingTo) reply = null;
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
    else if (!ruleBusy && !preferencesBusy) dismiss();
  }
  async function refreshRule() {
    const fresh = await chatApi.automation();
    if (!active) return;
    if (fresh.ok) rule = fresh.value;
    ruleError = fresh.ok ? null : fresh.message;
    render();
  }
  async function loadScenarioDetail(revision: string) {
    if (scenarioLoading.has(revision)) return;
    scenarioLoading.add(revision);
    const result = await scenarioApi.detail(revision);
    scenarioLoading.delete(revision);
    if (!active) return;
    scenarioDetailsByRevision.set(revision, result);
    render();
  }
  function openScenario(name: string, mode: ScenarioSheet["mode"] = "flow") {
    workflowError = null;
    const revision = latestScenario(name)?.revision;
    if (revision) void loadScenarioDetail(revision);
    pushSheet({ kind: "scenario", name, mode });
  }
  function refreshScenarios() {
    refreshingScenarios ??= (async () => {
      const result = await scenarioApi.changes();
      if (!active) return;
      const nextError = result.ok ? null : result.message;
      const changed =
        scenarioError !== nextError ||
        (result.ok &&
          JSON.stringify(result.value) !== JSON.stringify(scenarios));
      scenarioError = nextError;
      if (!changed) return;
      const wasAtEnd = atEnd();
      if (result.ok) scenarios = result.value;
      if (sheet?.kind === "scenario") {
        const revision = latestScenario(sheet.name)?.revision;
        if (revision && !scenarioDetailsByRevision.has(revision))
          void loadScenarioDetail(revision);
      }
      render();
      if (wasAtEnd && !sheet) end();
    })().finally(() => {
      refreshingScenarios = undefined;
    });
    return refreshingScenarios;
  }
  async function viewScenario(revision: string) {
    if (
      scenarioReading.has(revision) ||
      scenarios?.find((c) => c.revision === revision)?.viewed
    )
      return;
    scenarioReading.add(revision);
    const result = await scenarioApi.viewed(revision);
    scenarioReading.delete(revision);
    if (!active || !result.ok) return;
    scenarios = scenarios?.map((c) =>
      c.revision === revision ? { ...c, viewed: true } : c,
    );
    render();
  }
  function jumpScenario(change: ScenarioChange) {
    document
      .getElementById(`scenario-${change.revision}`)
      ?.scrollIntoView({ block: "center" });
    void viewScenario(change.revision);
  }
  async function updateWorkflow(update: WorkflowRuleUpdate) {
    if (workflowBusy) return;
    workflowBusy = true;
    render();
    const saved = await chatApi.updateWorkflowRule(update);
    await refreshingScenarios;
    await refreshScenarios();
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
      if (scope) void identity.refresh();
      void refreshScenarios();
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
            )
          : open.fallback && data?.status === 404
            ? meetingFallback(open.fallback)
            : data
              ? [alert("Не удалось открыть карточку.")]
              : [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")];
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
                    : part.text,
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
      case "assistant": {
        title = "Настройки";
        content = [
          ...identity.editor(),
          ...profileSummary(
            preferences,
            () => void refreshPreferences(),
            () => openPreference("instructions"),
            (index) => openPreference("rules", index),
            () => openPreference("rules"),
          ),
        ];
        const scenarioItems = [sectionTitle("Сценарии")];
        if (rule) {
          const at = new Date(Number(rule.changed_at_ms));
          const changed =
            calendar.day(at.getTime()) === calendar.day(now())
              ? "изменено сегодня"
              : `изменено ${calendar.date(at)}`;
          scenarioItems.push(
            h("div", [
              h("p", rule.label),
              h(
                "p.muted",
                `${rule.mode === "auto" ? "Без вопроса" : "Сначала спрашивать"} · ${changed}`,
              ),
              button("Изменить правило", () => openRule("edit-rule")),
            ]),
          );
        }
        scenarioItems.push(
          ...scenarioList(
            scenarios,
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
        title = scenarioTitle(open.name);
        const change = latestScenario(open.name);
        content = change
          ? scenarioDetails(
              open,
              change,
              scenarioDetailsByRevision.get(change.revision),
              now(),
              calendar,
              workflowBusy,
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
            )
          : [h("p.muted", "Сценарий недоступен.")];
        if (workflowError) content.push(alert(workflowError));
        break;
      }
    }
    if (
      ruleError &&
      (open.kind === "assistant" ||
        open.kind === "offer" ||
        open.kind === "edit-rule")
    )
      content.push(alert(ruleError));
    const playEnter = entering;
    entering = false;
    const fixed = !["decision-edit", "offer", "edit-rule"].includes(open.kind);
    const parent = stack.parent();
    const back = backSheet;
    const previous =
      parent &&
      button(
        [chatIcon("left"), h("span", parent.title)],
        back,
        preferencesBusy,
      );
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
      decisionDeck(shown, selected.get(source.id), {
        profile,
        select: (page) => {
          selected.set(source.id, page);
          render();
        },
        discuss: (page) => discuss({ message: source.id, page: page.id }),
        decide: (page, selection) => void answer(source, page, selection),
        blocked: (page) =>
          deciding.has(page.id) ||
          !!outbox
            ?.entries()
            .some(
              (e) =>
                !e.failed &&
                e.kind === "decision" &&
                e.body.target.page === page.id,
            ),
        status: (page) =>
          outbox
            ?.entries()
            .filter(
              (e) => e.kind === "decision" && e.body.target.page === page.id,
            )
            .map(entryStatus)
            .at(-1),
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
    if (dayCommand)
      content = dayCommandView(
        days.get(id),
        (details) => void openMeeting(details),
      );
    if (workCommand)
      content = workView(
        workReports.get(id),
        profile,
        openWork,
        () => void loadWork(id, true),
      );
    if (scenarioCommand)
      content = h("section.chat-section", [
        sectionTitle("Сценарии", "assistant"),
        ...scenarioList(
          scenarios,
          scenarioError,
          openScenario,
          now(),
          calendar,
        ),
      ]);
    if (decisionsCommand) {
      const pending = openDecisionGroups(log.ordered(), (m) => pages(m.body));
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
    const widget =
      body.kind === "morning" || body.kind === "decisions" || commandWidget;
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
                  [chatIcon("reply"), h("span", quote(linked))],
                ),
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
          ...(unread(message)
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
                  ...(change.viewed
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
    const count = log.pendingCount;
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
            ...(offline && ready
              ? [
                  h(
                    "p.muted",
                    { attrs: { role: "status" } },
                    "Переподключение…",
                  ),
                ]
              : []),
            ...rows,
            ...(outbox?.entries() ?? [])
              .filter(
                (entry) => entry.kind === "message" || entry.failed || !ready,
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
              ...(ready && todos?.active && todos !== seenTasks
                ? [
                    h(
                      "div.chat-pending",
                      { attrs: { "data-section": "task" } },
                      [
                        button(
                          [
                            h("span", activeLabel(todos.active)),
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
            ...(reply
              ? [
                  h("div.chat-reply", [
                    h("span", [chatIcon("reply"), quote(reply)]),
                    button("Убрать ответ", () => {
                      reply = null;
                      render();
                    }),
                  ]),
                ]
              : []),
            slashComposer(
              reply ? "" : input,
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
    const target =
      entry.kind === "decision" ? entry.body.target : entry.body.reply_to;
    return h("div.chat-queued", { key: entry.id, attrs: { role: "status" } }, [
      h(
        "div",
        entry.kind === "message"
          ? entry.body.text
          : `Ответ «${entry.body.answer === "yes" ? "Да" : "Нет"}»`,
      ),
      ...(target
        ? [
            button(
              [chatIcon("reply"), h("span", "К карточке")],
              () => {
                if (log.get(target.message)) jump(target);
                else if (ready)
                  void resolveLink(target).then((link) => {
                    if (link) jump(link);
                  });
              },
              !ready,
            ),
          ]
        : []),
      h("small", entryStatus(entry)),
      ...(entry.failed
        ? [button("Скрыть", () => void outbox?.dismiss(entry.id))]
        : []),
    ]);
  }
  window.addEventListener("online", networkChanged);
  window.addEventListener("offline", networkChanged);
  document.addEventListener("visibilitychange", watch);
  void load();
  const scenarioTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void refreshScenarios();
  }, 5000);
  return () => {
    window.clearInterval(scenarioTimer);
    active = false;
    telegram?.setBack(null);
    clearTimeout(retry);
    outbox?.close();
    window.removeEventListener("online", networkChanged);
    window.removeEventListener("offline", networkChanged);
    stream?.close();
    observer?.disconnect();
    document.removeEventListener("visibilitychange", watch);
  };
}
