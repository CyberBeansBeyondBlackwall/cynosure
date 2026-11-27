import type {
  AutomationCase,
  AutomationRule,
  AutomationUpdate,
  ChatBody,
  ChatChange,
  ChatDecision,
  ChatDecisionRevision,
  ChatHistory,
  ChatLink,
  ChatMessage,
  ChatPageRevision,
  ChatSend,
  EntityProfile,
  WorkflowRule,
  WorkflowRuleUpdate,
} from "../generated/api";
import { get, request } from "./api";

type RequestOptions = Parameters<typeof request>[2];

export const chatApi = {
  automation: () => get<AutomationRule | null>("chat/automation", {}),
  workflowRules: () => get<WorkflowRule[]>("workflows/rules", {}),
  updateWorkflowRule: (input: WorkflowRuleUpdate) =>
    request<void>("/api/workflows/rules", input),
  offer: (target: ChatLink) =>
    request<AutomationCase | null>("/api/chat/automation/offer", target),
  updateRule: (input: AutomationUpdate) =>
    request<AutomationRule>("/api/chat/automation", input),
  ruleLinks: (id: string) =>
    get<number[]>(`chat/automation/links/${encodeURIComponent(id)}`, {}),
  history: (before: string | null, options?: RequestOptions) =>
    get<ChatHistory>("chat", { before }, options),
  message: (link: ChatLink, options?: RequestOptions) =>
    get<ChatMessage>(
      `chat/messages/${encodeURIComponent(link.message)}`,
      {
        page: link.page,
      },
      options,
    ),
  read: (id: string) =>
    request<ChatMessage>(
      `/api/chat/messages/${encodeURIComponent(id)}/read`,
      {},
    ),
  send: (input: ChatSend, options?: RequestOptions) =>
    request<ChatMessage>("/api/chat", input, options),
  decide: (input: ChatDecision, options?: RequestOptions) =>
    request<unknown>("/api/chat/decisions", input, options),
  revise: (input: ChatDecisionRevision) =>
    request<unknown>("/api/chat/decisions/revise", input),
  undo: (input: ChatPageRevision) =>
    request<unknown>("/api/chat/decisions/undo", input),
  profile: (id: string) => get<EntityProfile>("entity-profile", { id }),
};

export const pages = (body: ChatBody) =>
  body.kind === "decisions" || body.kind === "morning" ? body.pages : [];
export const unread = (m: ChatMessage) =>
  m.body.kind !== "user" && !m.read_by_user;
export const href = ({ message, page }: ChatLink) =>
  `/?${new URLSearchParams(page ? { chat: message, page } : { chat: message })}`;
export function deepLink(search: string): ChatLink | null {
  const query = new URLSearchParams(search);
  const message = query.get("chat");
  return message ? { message, page: query.get("page") } : null;
}

// A history page is authoritative through its snapshot cursor. A single-row
// HTTP response has no cursor; it can only supersede events seen at dispatch.
export function chatLog() {
  const rows = new Map<string, { message: ChatMessage; through: bigint }>();
  let cursor: bigint | null = null;
  let count = 0;
  function put(message: ChatMessage, through: bigint) {
    const old = rows.get(message.id);
    if (!old || old.through <= through)
      rows.set(message.id, { message, through });
  }
  function pending(sequence: bigint, total: number) {
    if (cursor === null || sequence > cursor) {
      cursor = sequence;
      count = total;
    }
  }
  let applied = -1n;
  return {
    get cursor() {
      return applied;
    },
    get pendingCount() {
      return count;
    },
    get: (id: string) => rows.get(id)?.message,
    put,
    ordered: () =>
      Array.from(rows.values(), ({ message }) => message).sort((a, b) =>
        BigInt(a.position) < BigInt(b.position)
          ? -1
          : BigInt(a.position) > BigInt(b.position)
            ? 1
            : 0,
      ),
    history(page: ChatHistory) {
      const seq = BigInt(page.cursor);
      pending(seq, page.pending_count);
      for (const row of page.messages) put(row, seq);
    },
    start(cursor: string) {
      applied = BigInt(cursor);
    },
    change(change: ChatChange) {
      const seq = BigInt(change.sequence);
      if (seq <= applied) return false;
      applied = seq;
      pending(seq, change.pending_count);
      put(change.message, seq);
      return true;
    },
  };
}

const plural = new Intl.PluralRules("ru");
export const pendingLabel = (n: number) =>
  `${n} ${plural.select(n) === "one" ? "решение" : plural.select(n) === "few" ? "решения" : "решений"} ↑`;
