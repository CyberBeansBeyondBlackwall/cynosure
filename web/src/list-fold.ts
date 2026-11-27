// A list property: past three items the rest folds under «ещё K», unfolding in
// place. A single remaining item is shown rather than folded.
export const foldAfter = 3;
export function foldSplit<T>(items: readonly T[]): [T[], T[]] {
  return items.length > foldAfter + 1
    ? [items.slice(0, foldAfter), items.slice(foldAfter)]
    : [items.slice(), []];
}
