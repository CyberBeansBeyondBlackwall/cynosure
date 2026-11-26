import { h } from "snabbdom";
import type { CalendarItem, CalendarPreview } from "../generated/api";

const calendarDate = new Intl.DateTimeFormat("ru-RU", {
  weekday: "long",
  day: "numeric",
  month: "long",
  timeZone: "UTC",
});

// The server sends Moscow wall times. Do not reinterpret in the browser's zone.
function clock(at: string, day: string) {
  const clock = at.slice(11, 16);
  return at.startsWith(day)
    ? clock
    : `${at.slice(8, 10)}.${at.slice(5, 7)} ${clock}`;
}

function column(
  label: string,
  items: CalendarItem[],
  day: string,
  change: string,
) {
  return h("div.calendar-column", [
    h("h5", label),
    items.length
      ? h(
          "ul",
          items.map((item) =>
            h("li", { class: { "calendar-change": item.changed } }, [
              h(
                "span.calendar-time",
                `${clock(item.start, day)}–${clock(item.end, day)}`,
              ),
              h("span", item.title),
              ...(item.changed ? [h("strong", change)] : []),
            ]),
          ),
        )
      : h("p", "Нет встреч"),
  ]);
}

export function calendarReschedule(preview: CalendarPreview) {
  return h("section.calendar-reschedule", [
    h(
      "p.calendar-scope",
      "Проверен только календарь руководителя (МСК, UTC+03:00). Занятость других участников неизвестна.",
    ),
    ...preview.days.map((day) =>
      h("section.calendar-day", { key: day.date }, [
        h("h4", calendarDate.format(new Date(`${day.date}T00:00:00Z`))),
        h("div.calendar-columns", [
          column("Сейчас", day.before, day.date, "Освободится"),
          column("После переноса", day.after, day.date, "Новый слот"),
        ]),
      ]),
    ),
  ]);
}
