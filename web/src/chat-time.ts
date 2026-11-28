export function chatTime(timeZone?: string) {
  const date = new Intl.DateTimeFormat("ru", {
    dateStyle: "long",
    timeZone,
  });
  const time = new Intl.DateTimeFormat("ru", { timeStyle: "short", timeZone });
  const shortDate = new Intl.DateTimeFormat("ru", {
    day: "numeric",
    month: "long",
    timeZone,
  });
  const calendar = new Intl.DateTimeFormat("en-US", {
    year: "numeric",
    month: "numeric",
    day: "numeric",
    timeZone,
  });
  const day = (at: number) => {
    const parts = calendar.formatToParts(at);
    const get = (type: Intl.DateTimeFormatPartTypes) =>
      Number(parts.find((part) => part.type === type)?.value);
    return Date.UTC(get("year"), get("month") - 1, get("day")) / 86_400_000;
  };
  return {
    date: date.format,
    time: time.format,
    shortDate: shortDate.format,
    day,
    label(at: number, now: number) {
      const daysAgo = day(now) - day(at);
      const full = date.format(at);
      if (daysAgo === 0) return `Сегодня, ${full}`;
      if (daysAgo === 1) return `Вчера, ${full}`;
      return full;
    },
  };
}
