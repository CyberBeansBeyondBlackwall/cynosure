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
import type { Result } from "./api";
import type { ProfileAction, ProfileSection } from "./assistant-profile";

export const scopeHeader = "x-cynosure-outbox-scope";
export const actionHeader = "x-cynosure-action-id";
const remembered = "cynosure.chat.account";
export const accountHeaders = (scope: string) => ({ [scopeHeader]: scope });

type Write = (
  | { kind: "message"; body: ChatSend }
  | { kind: "decision"; body: ChatDecision; due?: number }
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
  at?: number;
  failed?: string;
  reported?: boolean;
  superseded?: boolean;
};
export type Outbox = ReturnType<typeof chatOutbox>;
const maxPending = 64;
const maxMessageBytes = 16 * 1024;
const savingAfter = 900;
const stillSavingAfter = 6000;

export function entryStatus(
  entry: Entry,
  now = Date.now(),
  online = navigator.onLine,
) {
  if (entry.failed) return entry.failed;
  if (!online) return "Отправится при подключении";
  const elapsed = now - (entry.at ?? 0);
  if (elapsed >= stillSavingAfter)
    return "Ещё не сохранилось — продолжаю пробовать";
  if (elapsed >= savingAfter) return "Сохраняю…";
}

export function actionKey(write: Write): string | undefined {
  switch (write.kind) {
    case "message":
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

// Keep the existing key and the original send IDs so an upgrade can resume
// older message and decision entries. Separate locks protect writes and drains.
export function chatOutbox(
  scope: string,
  changed: () => void,
  canDeliver: () => boolean,
  deliver: (entry: Entry) => Promise<Result<unknown>>,
  accountChanged: () => void,
  storageError: (message?: string) => void,
) {
  const key = `cynosure.chat.outbox.v1:${scope}`;
  let entries: Entry[] = [];
  let closed = false;
  let working = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let notice: ReturnType<typeof setTimeout> | undefined;
  let backoff = 1000;
  const lock = <T>(name: string, apply: () => T) =>
    navigator.locks
      ? navigator.locks.request(name, apply)
      : Promise.resolve(apply());

  function read(): Entry[] {
    return JSON.parse(localStorage.getItem(key) ?? "[]");
  }
  function notify() {
    clearTimeout(notice);
    const now = Date.now();
    const next = entries
      .filter((entry) => !entry.failed)
      .flatMap(({ at }) =>
        [savingAfter, stillSavingAfter].map((delay) => (at ?? 0) + delay),
      )
      .filter((at) => at > now);
    if (next.length) notice = setTimeout(notify, Math.min(...next) - now);
    changed();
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
          const head = read().find((entry) => !entry.failed);
          if (!head) break;
          const result = await deliver(head);
          if (closed) break;
          if (!result.ok && (result.status === 401 || result.status === 412)) {
            accountChanged();
            break;
          }
          if (
            !result.ok &&
            (result.status === 0 ||
              result.status === 408 ||
              result.status === 425 ||
              result.status === 429 ||
              result.status >= 500)
          ) {
            retry = setTimeout(() => {
              retry = undefined;
              void flush();
            }, backoff);
            backoff = Math.min(30_000, backoff * 2);
            break;
          }
          backoff = 1000;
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
    backoff = 1000;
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
  window.addEventListener("online", online);
  window.addEventListener("storage", storage);
  return {
    entries: () => entries,
    latest: (key: string) =>
      entries
        .filter((entry) => !entry.superseded && actionKey(entry) === key)
        .at(-1),
    flush,
    async enqueue(write: Write) {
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
              "Сначала нужно сохранить действия в очереди. Подключитесь к сети.",
            );
            return null;
          }
          return [
            ...rows.map((row) =>
              target && row.failed && actionKey(row) === target
                ? { ...row, superseded: true }
                : row,
            ),
            { ...write, id, at: Date.now() },
          ];
        });
        void flush();
        return result;
      } catch {
        storageError();
        return false;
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
      window.removeEventListener("online", online);
      window.removeEventListener("storage", storage);
    },
  };
}
