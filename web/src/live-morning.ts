import { h } from "snabbdom";

type Phase = "idle" | "running" | "done" | "failed";

export function demoAction(
  endpoint: string,
  label: string,
  running: string,
  failed: string,
  repaint: () => void,
  canStart = () => true,
) {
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
    done: () => phase === "done",
    control: () =>
      phase &&
      h(
        "button.live-morning-toggle",
        {
          attrs: {
            type: "button",
            disabled:
              phase !== "idle" || pending || disconnected || !canStart(),
          },
          on: {
            click: () => {
              if (phase !== "idle" || pending || disconnected || !canStart())
                return;
              pending = true;
              repaint();
              void request(true);
            },
          },
        },
        label,
      ),
    busy: () => (pending || phase === "running" ? running : null),
    status: () =>
      (disconnected || phase === "failed") &&
      h(
        "div.live-morning-status",
        { attrs: { role: "status" } },
        disconnected ? "Проверяем состояние демо…" : failed,
      ),
  };
}
