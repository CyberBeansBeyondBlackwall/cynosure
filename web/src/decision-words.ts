import type { DecisionPage } from "../generated/api";

// Card wording that depends only on numbers and dates, kept apart from
// rendering so it can be checked on its own.
// «Сдвинет ещё 1 дело», «… 3 дела», «… 5 дел», «… 21 дело», «… 12 дел».
export function movesLabel(n: number) {
  const tens = n % 100;
  const ones = n % 10;
  const word =
    ones === 1 && tens !== 11
      ? "дело"
      : ones >= 2 && ones <= 4 && (tens < 12 || tens > 14)
        ? "дела"
        : "дел";
  return `Сдвинет ещё ${n} ${word}`;
}

const sinceWeekday = [
  "с воскресенья",
  "с понедельника",
  "со вторника",
  "со среды",
  "с четверга",
  "с пятницы",
  "с субботы",
];
// When a request first came, said from `reference` (the message's time):
// the hour today, the weekday within the week, otherwise the date.
export function sinceLabel(
  since: number,
  reference: number,
  timeZone?: string,
) {
  const day = (ms: number) =>
    new Intl.DateTimeFormat("en-CA", {
      timeZone,
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
    }).format(ms);
  const days = Math.round(
    (Date.parse(day(reference)) - Date.parse(day(since))) / 86_400_000,
  );
  if (days <= 0)
    return `с ${new Intl.DateTimeFormat("ru", { timeStyle: "short", timeZone }).format(since)}`;
  if (days < 7) {
    const weekday = new Date(`${day(since)}T12:00:00Z`).getUTCDay();
    return sinceWeekday[weekday] ?? "";
  }
  return `с ${new Intl.DateTimeFormat("ru", { day: "numeric", month: "long", timeZone }).format(since)}`;
}

// A repeated request, said neutrally: who waits and since when, no counter.
export function waitLine(
  repeats: NonNullable<DecisionPage["repeats"]>,
  reference: number,
  timeZone?: string,
  requesterPlural?: boolean,
) {
  if (repeats.since === undefined) return undefined;
  const since = sinceLabel(repeats.since, reference, timeZone);
  if (!repeats.requester) return `Ждут ответа ${since}`;
  const verb = requesterPlural === true ? "ждут" : "ждёт";
  return `${repeats.requester} ${verb} ответа ${since}`;
}
