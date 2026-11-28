import { h } from "snabbdom";
import { request } from "./api";
import { entryStatus, type Outbox } from "./chat-outbox";

type Phase = "idle" | "running" | "done" | "failed";

export function demoAction(
  endpoint: "/api/debug/live-morning" | "/api/debug/meeting-protocol",
  label: string,
  running: string,
  failed: string,
  repaint: () => void,
  outbox: () => Outbox | undefined,
  canStart = () => true,
) {
  let phase: Phase | undefined;
  let disconnected = false;
  let version = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const entry = () => outbox()?.latest(endpoint);
  const pending = () => {
    const action = entry();
    return Boolean(action && !action.failed);
  };

  async function refresh() {
    const read = ++version;
    clearTimeout(timer);
    const result = await request<Phase>(endpoint, undefined, {
      signal: AbortSignal.timeout(5000),
    });
    if (read !== version) return;
    disconnected = !result.ok && result.status !== 404 && phase !== undefined;
    if (result.ok) phase = result.value;
    else if (result.status === 404) phase = undefined;
    if (phase === "running" || disconnected)
      timer = setTimeout(() => void refresh(), 750);
    repaint();
  }

  return {
    discover: () => void refresh(),
    done: () => phase === "done",
    control: () =>
      phase &&
      h(
        "button.live-morning-toggle",
        {
          attrs: {
            type: "button",
            disabled:
              phase !== "idle" ||
              pending() ||
              disconnected ||
              !outbox() ||
              !canStart(),
          },
          on: {
            click: () => {
              if (phase === "idle" && !pending() && !disconnected && canStart())
                void outbox()?.enqueue({ kind: "demo", path: endpoint });
            },
          },
        },
        label,
      ),
    busy: () => (pending() || phase === "running" ? running : null),
    status: () => {
      const action = entry();
      const status =
        (action && entryStatus(action)) ??
        (disconnected
          ? "Проверяю состояние демо…"
          : phase === "failed"
            ? failed
            : null);
      return (
        status &&
        h("div.live-morning-status", { attrs: { role: "status" } }, status)
      );
    },
  };
}
