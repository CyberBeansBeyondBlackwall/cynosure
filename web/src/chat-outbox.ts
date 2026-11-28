import type {
  AutomationUpdate,
  ChatDecision,
  ChatDecisionRevision,
  ChatPageRevision,
  ChatSend,
  ScenarioDetail,
  TodoStatus,
  WorkflowRuleUpdate,
} from "../generated/api";
import { type Result, retryable, retryDelay } from "./api";
import type { ProfileAction, ProfileSection } from "./assistant-profile";

export const scopeHeader = "x-cynosure-outbox-scope";
export const retiredScopeHeader = "x-cynosure-retired-outbox-scope";
export const actionHeader = "x-cynosure-action-id";
const remembered = "cynosure.chat.account";
export const accountHeaders = (scope: string) => ({ [scopeHeader]: scope });

type DelayReason = "reach" | "service" | "unconfirmed";
type Delay = {
  id: string;
  target: ChatPageRevision;
  reason: DelayReason;
  title?: string;
  notDone?: string;
};

type Write = (
  | { kind: "message"; body: ChatSend }
  | {
      kind: "decision";
      body: ChatDecision;
      due?: number;
      dueAt?: number;
      noticeGraceMs?: number;
      title?: string;
      notDone?: string;
    }
  | { kind: "delay"; body: Delay[]; recordedAt?: number }
  | { kind: "revise"; body: ChatDecisionRevision }
  | { kind: "undo"; body: ChatPageRevision }
  | { kind: "read"; message: string }
  | {
      kind: "todo";
      body: { id: string; from: TodoStatus; to: TodoStatus };
      label: string;
    }
  | { kind: "viewed"; revision: string }
  | { kind: "workflow"; body: WorkflowRuleUpdate; preview: ScenarioDetail }
  | { kind: "automation"; body: AutomationUpdate }
  | { kind: "name"; body: { name: string } }
  | {
      kind: "preference";
      body: {
        section: ProfileSection;
        expected: string | null;
      } & ProfileAction;
      preview?: string;
    }
  | {
      kind: "demo";
      path: "/api/debug/live-morning" | "/api/debug/meeting-protocol";
    }
) & { after?: string };

export type Entry = Write & {
  id: string;
  delayReason?: DelayReason;
  delayReported?: boolean;
  failed?: string;
  reported?: boolean;
  superseded?: boolean;
};
export type Outbox = ReturnType<typeof chatOutbox>;
const maxPending = 64;
const maxMessageBytes = 16 * 1024;
export const entryStatus = (entry: Entry) => entry.failed;

function noticeRemaining(entry: Entry, clock?: number) {
  if (
    entry.kind !== "decision" ||
    entry.body.answer !== "yes" ||
    entry.due === undefined
  )
    return Infinity;
  return (
    Math.min(
      entry.due - (clock ?? -Infinity),
      (entry.dueAt ?? Infinity) - Date.now(),
    ) + (entry.noticeGraceMs ?? 120_000)
  );
}

export function overdue(entry: Entry, clock?: number) {
  return noticeRemaining(entry, clock) <= 0;
}

export function delayText({ title, notDone, reason }: Delay) {
  const [detail, next] = (
    {
      reach: [
        "не удалось связаться с сервисом",
        "Сделаю, как только он ответит.",
      ],
      service: [
        "сервис не подтвердил сохранение",
        "Повторю, как только сервис ответит.",
      ],
      unconfirmed: ["ещё жду ответа сервиса", "Сделаю, как только он ответит."],
    } as const
  )[reason];
  if (notDone) return `${notDone}: ${detail}. ${next}`;
  const action = title ? `: «${title}»` : "";
  return `Ещё не выполнил решение${action}. ${detail.charAt(0).toUpperCase()}${detail.slice(1)}. ${next}`;
}

export function actionKey(write: Write): string | undefined {
  switch (write.kind) {
    case "message":
    case "delay":
      return undefined;
    case "decision":
    case "revise":
      return `decision:${write.body.target.page}`;
    case "undo":
      return `decision:${write.body.page}`;
    case "read":
      return `read:${write.message}`;
    case "todo":
      return `todo:${write.body.id}`;
    case "viewed":
      return `viewed:${write.revision}`;
    case "workflow":
      return `workflow:${write.body.name}`;
    case "preference":
      return `preference:${write.body.section}`;
    case "demo":
      return write.path;
    default:
      return write.kind;
  }
}

export function rejection(entry: Entry, status: number): string {
  if (status === 403)
    return "Для этого действия нужен доступ. Проверьте настройки доступа.";
  switch (entry.kind) {
    case "decision":
    case "revise":
    case "undo":
      return status === 409
        ? "Карточка уже изменилась. Проверьте её и выберите снова."
        : "Этот вариант больше недоступен. Откройте карточку и проверьте текущие варианты.";
    case "todo":
      return "Задача уже изменилась. Проверьте её в списке.";
    case "workflow":
      return "Сценарий уже изменился. Откройте его текущую схему.";
    case "automation":
      return "Правило уже изменилось. Проверьте текущий выбор в настройках.";
    case "name":
      return "Это имя не подошло. Выберите другое в настройках.";
    case "preference":
      return status === 409
        ? "Настройки уже изменились. Откройте текущую версию и внесите правку снова."
        : "Эту версию не удалось сохранить. Проверьте текст или выберите другую версию.";
    case "message":
      if (entry.body.scenario_revision && status === 409)
        return "Сценарий уже изменился. Откройте его и нажмите «Изменить» снова.";
      return status === 404
        ? "Карточка для ответа недоступна. Отправьте сообщение без привязки к ней."
        : "Проверьте текст сообщения и отправьте его снова.";
    case "delay":
      return "Сведения о задержке пока остались на этом устройстве.";
    case "demo":
      return "Действие сейчас недоступно. Проверьте состояние демо.";
    case "read":
    case "viewed":
      return "Эта запись больше недоступна.";
  }
}

export function rememberedScope() {
  try {
    return sessionStorage.getItem(remembered);
  } catch {
    return null;
  }
}
export function rememberScope(scope: string | null) {
  try {
    if (scope) sessionStorage.setItem(remembered, scope);
    else sessionStorage.removeItem(remembered);
  } catch {
    // An unavailable session store only disables offline reload.
  }
}

const outboxKey = (scope: string) => `cynosure.chat.outbox.v1:${scope}`;

export function forgetRetiredScope(scope: string | null) {
  if (!scope || !/^[0-9a-f]{64}$/.test(scope)) return;
  try {
    localStorage.removeItem(outboxKey(scope));
  } catch {
    // The new generation still uses a different key.
  }
}

// Keep the existing key and the original send IDs so an upgrade can resume
// older message and decision entries. Separate locks protect writes and drains.
export function chatOutbox(
  scope: string,
  changed: () => void,
  canDeliver: () => boolean,
  deliver: (entry: Entry) => Promise<Result<unknown>>,
  accountChanged: (retired: string | null) => void,
  storageError: (message?: string) => void,
  clock: () => number | undefined,
) {
  const key = outboxKey(scope);
  let entries: Entry[] = [];
  // Show an answer during the storage lock wait. Delivery reads only the journal.
  const stagedAnswers = new Map<string, Entry>();
  const visibleEntries = () =>
    stagedAnswers.size
      ? [
          ...entries,
          ...[...stagedAnswers.values()].filter(
            ({ id }) => !entries.some((entry) => entry.id === id),
          ),
        ]
      : entries;
  let closed = false;
  let working = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let notice: ReturnType<typeof setTimeout> | undefined;
  let retryAttempt = 0;
  let wasOffline = !navigator.onLine;
  const lock = <T>(name: string, apply: () => T) =>
    navigator.locks
      ? navigator.locks.request(name, apply)
      : Promise.resolve(apply());

  function read(): Entry[] {
    return JSON.parse(localStorage.getItem(key) ?? "[]");
  }
  function canReportDelay(entry: Entry, rows: Entry[]) {
    // A queued predecessor may still own the server revision. A successor
    // supersedes this answer's deadline while that successor is pending.
    return (
      !entry.failed &&
      !entry.delayReported &&
      !rows.some((row) => row.id === entry.after || row.after === entry.id)
    );
  }
  function scheduleDeadlines() {
    clearTimeout(notice);
    const serverNow = clock();
    const deadlines = entries.map((entry) =>
      canReportDelay(entry, entries)
        ? noticeRemaining(entry, serverNow)
        : Infinity,
    );
    const next = Math.min(...deadlines);
    if (Number.isFinite(next)) {
      notice = setTimeout(
        next > 0
          ? notify
          : () =>
              void collectDue()
                .then(flush)
                .catch(() => storageError()),
        Math.min(2_147_483_647, next > 0 ? next : 350),
      );
    }
  }
  function notify() {
    scheduleDeadlines();
    changed();
  }
  function collectDue() {
    return update((rows) => {
      const body: Delay[] = [];
      const now = clock();
      const updated = rows.map((entry) => {
        if (
          entry.kind !== "decision" ||
          !canReportDelay(entry, rows) ||
          !overdue(entry, now)
        )
          return entry;
        body.push({
          id: entry.id,
          target: entry.body.target,
          title: entry.title,
          notDone: entry.notDone,
          reason:
            wasOffline || !navigator.onLine
              ? "reach"
              : (entry.delayReason ?? "unconfirmed"),
        });
        return { ...entry, delayReported: true };
      });
      return body.length
        ? [
            ...updated,
            { kind: "delay", id: crypto.randomUUID(), body, recordedAt: now },
          ]
        : null;
    });
  }
  function reload() {
    try {
      entries = read();
    } catch {
      storageError();
    }
  }
  function update(f: (rows: Entry[]) => Entry[] | null) {
    return lock(key, () => {
      if (closed) return false;
      const next = f(read());
      if (next === null) return false;
      if (next.length) localStorage.setItem(key, JSON.stringify(next));
      else localStorage.removeItem(key);
      entries = next;
      notify();
      return true;
    });
  }
  async function flush() {
    if (
      closed ||
      working ||
      retry !== undefined ||
      !canDeliver() ||
      !navigator.onLine ||
      !entries.some((entry) => !entry.failed)
    )
      return;
    working = true;
    try {
      await lock(`${key}:delivery`, async () => {
        while (!closed && canDeliver() && navigator.onLine) {
          await collectDue();
          wasOffline = false;
          const rows = read().filter((entry) => !entry.failed);
          const head = rows.find((entry) => entry.kind === "delay") ?? rows[0];
          if (!head) break;
          const result = await deliver(head);
          if (closed) break;
          if (!result.ok && (result.status === 401 || result.status === 412)) {
            accountChanged(result.headers?.get(retiredScopeHeader) ?? null);
            break;
          }
          if (!result.ok && retryable(result.status)) {
            if (
              head.kind === "decision" &&
              head.due !== undefined &&
              !head.delayReported
            ) {
              const reason = result.status === 0 ? "reach" : "service";
              await update((rows) =>
                rows.map((entry) =>
                  entry.id === head.id
                    ? { ...entry, delayReason: reason }
                    : entry,
                ),
              );
            }
            retry = setTimeout(() => {
              retry = undefined;
              void flush();
            }, retryDelay(retryAttempt++));
            break;
          }
          retryAttempt = 0;
          await update((rows) => {
            const rejected = new Set<string>();
            return rows.flatMap((row) => {
              if (row.after && rejected.has(row.after)) {
                rejected.add(row.id);
                return [];
              }
              if (row.id !== head.id) return [row];
              if (result.ok) return [];
              rejected.add(row.id);
              return [
                {
                  ...row,
                  failed: rejection(head, result.status),
                  reported: result.headers?.has("x-cynosure-action-reported"),
                },
              ];
            });
          });
        }
      });
    } catch {
      storageError();
    } finally {
      working = false;
    }
  }
  function online() {
    clearTimeout(retry);
    retry = undefined;
    retryAttempt = 0;
    notify();
    void flush();
  }
  function storage(event: StorageEvent) {
    if (event.key !== key && event.key !== null) return;
    reload();
    notify();
    void flush();
  }
  reload();
  notice = setTimeout(notify, 0);
  const offline = () => {
    wasOffline = true;
  };
  window.addEventListener("offline", offline);
  window.addEventListener("online", online);
  window.addEventListener("storage", storage);
  return {
    entries: visibleEntries,
    scheduleDeadlines,
    latest: (key: string) =>
      visibleEntries()
        .filter((entry) => !entry.superseded && actionKey(entry) === key)
        .at(-1),
    flush,
    async enqueue(write: Write) {
      let stagedId: string | undefined;
      try {
        if (
          write.kind === "message" &&
          new TextEncoder().encode(write.body.text).length > maxMessageBytes
        ) {
          storageError("Сообщение слишком длинное: максимум 16 КБ.");
          return false;
        }
        const id = crypto.randomUUID();
        const target = actionKey(write);
        const entry = { ...write, id };
        if (write.kind === "decision") {
          stagedId = id;
          stagedAnswers.set(id, entry);
          notify();
        }
        const result = await update((rows) => {
          const previous =
            target && rows.filter((row) => actionKey(row) === target).at(-1);
          const after = write.after;
          if (previous && !previous.failed && previous.id !== after)
            return null;
          if (after && rows.some((row) => row.id === after && row.failed))
            return null;
          if (rows.filter((row) => !row.failed).length >= maxPending) {
            storageError(
              "В очереди много действий. Попробуйте ещё раз чуть позже.",
            );
            return null;
          }
          return [
            ...rows.map((row) =>
              target && row.failed && actionKey(row) === target
                ? { ...row, superseded: true }
                : row,
            ),
            entry,
          ];
        });
        void flush();
        return result;
      } catch {
        storageError();
        return false;
      } finally {
        if (
          stagedId &&
          stagedAnswers.delete(stagedId) &&
          !closed &&
          !entries.some((entry) => entry.id === stagedId)
        )
          notify();
      }
    },
    dismiss: (id: string) =>
      update((rows) =>
        rows.filter((row) => row.id !== id || !row.failed),
      ).catch(() => storageError()),
    close() {
      closed = true;
      clearTimeout(retry);
      clearTimeout(notice);
      window.removeEventListener("offline", offline);
      window.removeEventListener("online", online);
      window.removeEventListener("storage", storage);
    },
  };
}
