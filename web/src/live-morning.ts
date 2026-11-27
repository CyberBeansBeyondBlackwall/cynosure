import { h } from "snabbdom";

const endpoint = "/api/debug/live-morning";
type Phase = "idle" | "running" | "done" | "failed";

export function liveMorning(repaint: () => void) {
  let phase: Phase | undefined;
  let pending = false;
  let disconnected = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function refreshLater() {
    clearTimeout(timer);
    timer = setTimeout(() => void request(false), 750);
  }

  async function request(start: boolean) {
    try {
      const response = await fetch(endpoint, {
        cache: "no-store",
        ...(start && {
          method: "POST",
          headers: { "x-cynosure-live-morning": "start" },
        }),
      });
      if (response.status === 404) {
        phase = undefined;
        disconnected = false;
      } else {
        if (!response.ok) throw new Error("Demo request failed");
        const value: unknown = await response.json();
        if (
          value !== "idle" &&
          value !== "running" &&
          value !== "done" &&
          value !== "failed"
        ) {
          throw new Error("Invalid demo status");
        }
        phase = value;
        disconnected = false;
      }
    } catch {
      // Never retry the mutating request. Discover which state the server reached.
      disconnected = phase !== undefined;
    } finally {
      pending = false;
      if (phase === "running" || disconnected) refreshLater();
      repaint();
    }
  }

  return {
    discover: () => void request(false),
    control: () =>
      phase &&
      h(
        "button.theme-toggle.live-morning-toggle",
        {
          attrs: {
            type: "button",
            disabled: phase !== "idle" || pending || disconnected,
          },
          on: {
            click: () => {
              if (phase !== "idle" || pending || disconnected) return;
              pending = true;
              repaint();
              void request(true);
            },
          },
        },
        "демо: утро",
      ),
    status: () =>
      phase &&
      h(
        "div.live-morning-status",
        { attrs: { role: "status" } },
        disconnected
          ? "Проверяем состояние демо…"
          : pending || phase === "running"
            ? "Собираю утреннюю сводку…"
            : phase === "failed"
              ? "Не удалось запустить утро. Подробности в журнале сервера."
              : "",
      ),
  };
}
