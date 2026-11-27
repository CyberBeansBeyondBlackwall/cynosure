import type { DecisionPage } from "../generated/api";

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
