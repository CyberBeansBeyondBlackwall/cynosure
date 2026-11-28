import { h } from "snabbdom";

// Dialog remains mounted while pages change. Only the inner scroller is keyed.
export function sheetStack<T>() {
  const parents: {
    page: T;
    title: string;
    scroll: number;
    focus: number;
    expanded: boolean[];
  }[] = [];
  const scroller = () =>
    document.querySelector<HTMLElement>(".chat-sheet-scroll");
  const controls = (el?: Element | null) => [
    ...(el?.querySelectorAll<HTMLElement>("button, a[href], summary") ?? []),
  ];
  return {
    parent: () => parents.at(-1),
    clear: () => {
      parents.length = 0;
    },
    // Drops trailing parents that no longer describe valid pages.
    discard(stale: (page: T) => boolean) {
      let last = parents.at(-1);
      while (last && stale(last.page)) {
        parents.pop();
        last = parents.at(-1);
      }
    },
    push(page: T, title: string) {
      const el = scroller();
      parents.push({
        page,
        title,
        scroll: el?.scrollTop ?? 0,
        focus: controls(
          el ?? document.querySelector(".chat-sheet-content"),
        ).indexOf(document.activeElement as HTMLElement),
        expanded: [...(el?.querySelectorAll("details") ?? [])].map(
          (d) => d.open,
        ),
      });
    },
    back(render: (page: T) => void) {
      const parent = parents.pop();
      if (!parent) return;
      render(parent.page);
      const el = scroller();
      el?.querySelectorAll("details").forEach((d, i) => {
        d.open = parent.expanded[i] ?? false;
      });
      if (el) el.scrollTop = parent.scroll;
      const active = controls(
        el ?? document.querySelector(".chat-sheet-content"),
      )[parent.focus];
      (
        active ?? document.querySelector<HTMLElement>("#chat-sheet-title")
      )?.focus({ preventScroll: true });
    },
  };
}

// Create once per mounted sheet: the drag outlives re-renders mid-gesture.
export function sheetHandle(dismiss: () => void) {
  let drag:
    | {
        id: number;
        y: number;
        at: number;
        height: number;
        largeHeight: number;
        canExpand: boolean;
      }
    | undefined;
  const finish = (event: PointerEvent, commit: boolean) => {
    if (!drag || drag.id !== event.pointerId) return;
    const panel = (event.currentTarget as HTMLElement).closest("dialog");
    const { y, at, height, canExpand } = drag;
    const moved = event.clientY - y;
    const fast = moved > 28 && moved / Math.max(1, event.timeStamp - at) > 0.6;
    panel?.style.removeProperty("--sheet-drag");
    panel?.style.removeProperty("--sheet-drag-height");
    drag = undefined;
    if (!commit || !panel) return;
    if (moved > height / 4 || fast) dismiss();
    else if (canExpand && moved < -48) panel.setAttribute("data-large", "");
  };
  return () =>
    h(
      "div.chat-sheet-grip",
      {
        attrs: { "aria-hidden": "true" },
        on: {
          pointerdown: (event: PointerEvent) => {
            if (!event.isPrimary || event.button !== 0) return;
            const handle = event.currentTarget as HTMLElement;
            const panel = handle.closest("dialog");
            if (!panel) return;
            handle.setPointerCapture(event.pointerId);
            drag = {
              id: event.pointerId,
              y: event.clientY,
              at: event.timeStamp,
              height: panel.getBoundingClientRect().height,
              largeHeight: Number.parseFloat(getComputedStyle(panel).maxHeight),
              canExpand:
                panel.hasAttribute("data-fixed") &&
                !panel.hasAttribute("data-large"),
            };
          },
          pointermove: (event: PointerEvent) => {
            if (!drag || drag.id !== event.pointerId) return;
            const panel = (event.currentTarget as HTMLElement).closest(
              "dialog",
            );
            const moved = event.clientY - drag.y;
            const height = drag.canExpand
              ? Math.min(drag.largeHeight, drag.height - Math.min(0, moved))
              : drag.height;
            panel?.style.setProperty("--sheet-drag-height", `${height}px`);
            panel?.style.setProperty(
              "--sheet-drag",
              `translateY(${Math.max(0, moved)}px)`,
            );
          },
          pointerup: (event: PointerEvent) => finish(event, true),
          lostpointercapture: (event: PointerEvent) => finish(event, false),
          pointercancel: (event: PointerEvent) => finish(event, false),
        },
      },
      [h("div.chat-sheet-handle")],
    );
}
