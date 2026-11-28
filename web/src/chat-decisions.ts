import type { ChatAnswer, DecisionPage } from "../generated/api";
import { type Entry, overdue } from "./chat-outbox";

export type DecisionAction = ChatAnswer | "reopen" | "undo" | "edit";

export function canFollowDecision(action: DecisionAction, previous?: Entry) {
  if (!previous) return true;
  if (action === "reopen")
    return previous.kind === "decision" && previous.due !== undefined;
  return (
    (action === "yes" || action === "no") &&
    previous.kind === "revise" &&
    previous.body.action === "reopen"
  );
}

// Each grace-held answer and revision advances the card revision once. Skip
// writes the server page already reflects before projecting the queued ones.
export function projectDecision(
  page: DecisionPage,
  writes: readonly Entry[],
  clock?: number,
): DecisionPage {
  for (const entry of writes) {
    if (entry.failed || entry.superseded) continue;
    if (entry.kind === "undo") {
      if (entry.body.page === page.id && entry.body.revision === page.revision)
        page = { ...page, state: "pending", undoable: false };
      continue;
    }
    if (entry.kind !== "decision" && entry.kind !== "revise") continue;
    const target = entry.body.target;
    if (target.page !== page.id || target.revision !== page.revision) continue;
    if (entry.kind === "decision") {
      page = {
        ...page,
        revision: page.revision + (entry.due === undefined ? 0 : 1),
        state: entry.body.answer === "yes" ? "approved" : "rejected",
        change_until: entry.due,
        receipt: overdue(entry, clock) ? { kind: "delayed" } : page.receipt,
      };
    } else {
      const draft = page.card.draft;
      page = {
        ...page,
        revision: page.revision + 1,
        state: "pending",
        change_until: undefined,
        receipt: undefined,
        ...(entry.body.action === "edit" && draft
          ? {
              card: {
                ...page.card,
                draft: { ...draft, text: entry.body.text },
              },
              previous_drafts: [...page.previous_drafts, draft],
            }
          : {}),
      };
    }
  }
  return page;
}

// The open list is a single attention tier. Preserve its previous order for
// equal evidence and keep adjacent pages from one message together as a deck.
// This does not apply to the order chosen for a morning message.
export function openDecisionGroups<T>(
  sources: readonly T[],
  pages: (source: T) => readonly DecisionPage[],
) {
  const entries = sources.flatMap((source) =>
    pages(source)
      .filter((page) => page.state === "pending")
      .map((page) => ({ source, page })),
  );
  entries.sort(({ page: a }, { page: b }) => {
    const count = (b.repeats?.count ?? 0) - (a.repeats?.count ?? 0);
    if (count !== 0) return count;
    if (a.repeats && b.repeats)
      return b.repeats.latest_received_at - a.repeats.latest_received_at;
    return 0;
  });
  const groups: { source: T; pages: [DecisionPage, ...DecisionPage[]] }[] = [];
  for (const { source, page } of entries) {
    const last = groups.at(-1);
    if (last?.source === source) last.pages.push(page);
    else groups.push({ source, pages: [page] });
  }
  return groups;
}
