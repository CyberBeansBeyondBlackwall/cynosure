import type { ChatDecision, ChatSend } from "../generated/api";
import type { Result } from "./api";

export const scopeHeader = "x-cynosure-outbox-scope";
const remembered = "cynosure.chat.account";
export const accountHeaders = (scope: string) => ({ [scopeHeader]: scope });

type Write =
  | { kind: "message"; body: ChatSend }
  | { kind: "decision"; body: ChatDecision };
export type Entry = Write & { id: string; failed?: string };
const maxEntries = 64;
const maxMessageBytes = 16 * 1024;
const waiting = "Отправится при подключении";
export const entryStatus = (entry: Entry) => entry.failed ?? waiting;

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

// The journal stores user input, not API responses. Separate locks serialize
// storage edits and delivery across tabs without blocking enqueue on a fetch.
export function chatOutbox(
  scope: string,
  changed: () => void,
  canDeliver: () => boolean,
  deliver: (entry: Entry) => Promise<Result<unknown>>,
  rejected: (entry: Entry) => void,
  storageError: (message?: string) => void,
) {
  const key = `cynosure.chat.outbox.v1:${scope}`;
  let entries: Entry[] = [];
  let closed = false;
  let working = false;
  function read(): Entry[] {
    return JSON.parse(localStorage.getItem(key) ?? "[]");
  }
  function reload() {
    try {
      entries = read();
    } catch {
      storageError();
    }
  }
  function update(f: (rows: Entry[]) => Entry[] | null) {
    return navigator.locks.request(key, () => {
      if (closed) return false;
      const next = f(read());
      if (next === null) return false;
      if (next.length) localStorage.setItem(key, JSON.stringify(next));
      else localStorage.removeItem(key);
      entries = next;
      changed();
      return true;
    });
  }
  async function flush() {
    if (
      closed ||
      working ||
      !canDeliver() ||
      !navigator.onLine ||
      !entries.some((e) => !e.failed)
    )
      return;
    working = true;
    try {
      await navigator.locks.request(
        `${key}:delivery`,
        { ifAvailable: true },
        async (lock) => {
          if (!lock) return;
          while (!closed && canDeliver() && navigator.onLine) {
            const head = read().find((e) => !e.failed);
            if (!head) break;
            const result = await deliver(head);
            if (closed) break;
            if (
              !result.ok &&
              (result.status === 401 ||
                result.status === 403 ||
                result.status === 412)
            ) {
              rejected(head);
              break;
            }
            if (
              !result.ok &&
              (result.status === 0 ||
                result.status === 429 ||
                result.status >= 500)
            )
              break;
            const failed = result.ok
              ? undefined
              : head.kind === "decision" && result.status === 409
                ? "Ответ не подтверждён: карточка уже изменилась."
                : `Не отправлено: ${result.message}`;
            await update((rows) =>
              rows.flatMap((row) =>
                row.id !== head.id ? [row] : failed ? [{ ...row, failed }] : [],
              ),
            );
          }
        },
      );
    } catch {
      storageError();
    } finally {
      working = false;
    }
  }
  function storage(event: StorageEvent) {
    if (event.key !== key && event.key !== null) return;
    reload();
    changed();
    void flush();
  }
  reload();
  // `online` alone does not fire when the service comes back on a working LAN.
  const timer = window.setInterval(flush, 3000);
  window.addEventListener("online", flush);
  window.addEventListener("storage", storage);
  return {
    entries: () => entries,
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
        const result = await update((rows) => {
          if (
            write.kind === "decision" &&
            rows.some(
              (row) =>
                !row.failed &&
                row.kind === "decision" &&
                row.body.target.page === write.body.target.page,
            )
          )
            return rows;
          if (rows.length >= maxEntries) {
            storageError(
              "Очередь заполнена. Подключитесь к сети или скройте неотправленные записи.",
            );
            return null;
          }
          return [...rows, { ...write, id }];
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
      clearInterval(timer);
      window.removeEventListener("online", flush);
      window.removeEventListener("storage", storage);
    },
  };
}
