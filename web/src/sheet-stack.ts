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

// Touch moves stay native until the direction and the scroller's starting
// position identify a sheet gesture. Pointer capture handles desktop dragging.
export function sheetGestures(dismiss: () => void) {
  type Point = { x: number; y: number; at: number };
  type Drag = {
    panel: HTMLDialogElement;
    header: boolean;
    canScroll: boolean;
    canExpand: boolean;
    id: number;
    start: Point;
    last: Point;
    previous: Point;
    height: number;
    largeHeight: number;
    active: boolean;
  };
  let drag: Drag | undefined;
  let snapBack: Animation | undefined;
  let draggedWithMouse = false;
  const point = (event: Touch | PointerEvent, at: number): Point => ({
    x: event.clientX,
    y: event.clientY,
    at,
  });

  function start(event: Event, id: number, first: Point, touch: boolean) {
    const panel = event.currentTarget as HTMLDialogElement;
    const target = event.target;
    if (!(target instanceof Element)) return;
    const header = Boolean(
      target.closest(".chat-sheet-grip, .chat-sheet-nav, #chat-sheet-title"),
    );
    const scroll = target.closest<HTMLElement>(".chat-sheet-scroll");
    if (!header && (!touch || !scroll || scroll.scrollTop > 0)) return;
    if (target.closest("input, textarea, select, [contenteditable]")) return;

    snapBack?.cancel();
    drag = {
      panel,
      header,
      canScroll: Boolean(scroll && scroll.scrollHeight > scroll.clientHeight),
      canExpand:
        panel.hasAttribute("data-fixed") && !panel.hasAttribute("data-large"),
      id,
      start: first,
      last: first,
      previous: first,
      height: panel.offsetHeight,
      largeHeight: Number.parseFloat(getComputedStyle(panel).maxHeight),
      active: false,
    };
  }

  function move(current: Drag, next: Point, claim: () => boolean) {
    const { panel, start, active, canExpand, height, largeHeight } = current;
    const moved = next.y - start.y;
    if (!active) {
      if (Math.max(Math.abs(next.x - start.x), Math.abs(moved)) < 6) return;
      if (
        Math.abs(next.x - start.x) >= Math.abs(moved) ||
        (moved < 0 && (!canExpand || (!current.header && current.canScroll))) ||
        !claim()
      ) {
        drag = undefined;
        return;
      }
      current.active = true;
    }
    if (next.y !== current.last.y) {
      current.previous = current.last;
      current.last = next;
    }
    if (canExpand)
      panel.style.setProperty(
        "--sheet-drag-height",
        `${Math.min(largeHeight, height - Math.min(0, moved))}px`,
      );
    panel.style.setProperty(
      "--sheet-drag",
      `translateY(${Math.max(0, moved)}px)`,
    );
  }

  function finish(current: Drag, end?: Point) {
    drag = undefined;
    if (!current.active) return;
    const { panel, start, previous, height, canExpand } = current;
    const moved = end ? end.y - start.y : 0;
    const lastInterval = end ? end.at - previous.at : 0;
    const fast =
      end &&
      moved > 28 &&
      lastInterval < 100 &&
      (end.y - previous.y) / Math.max(1, lastInterval) > 0.6;
    const shouldDismiss = moved > height / 4 || fast;
    const shouldExpand = canExpand && moved < -48;
    const animate =
      !shouldDismiss &&
      !shouldExpand &&
      !matchMedia("(prefers-reduced-motion: reduce)").matches;
    const pose = () => {
      const style = getComputedStyle(panel);
      return { transform: style.transform, height: style.height };
    };
    const from = animate ? pose() : null;
    panel.style.removeProperty("--sheet-drag");
    panel.style.removeProperty("--sheet-drag-height");
    if (shouldDismiss) dismiss();
    else if (shouldExpand) panel.setAttribute("data-large", "");
    else if (from && panel.open)
      snapBack = panel.animate([from, pose()], {
        duration: 200,
        easing: "cubic-bezier(.2,.8,.3,1)",
      });
  }

  function touch(event: TouchEvent) {
    return Array.from(event.changedTouches).find(
      ({ identifier }) => identifier === drag?.id,
    );
  }

  return {
    consumeClick(event: MouseEvent) {
      if (!draggedWithMouse || event.detail === 0) return false;
      draggedWithMouse = false;
      return true;
    },
    on: {
      pointerdown(event: PointerEvent) {
        draggedWithMouse = false;
        if (
          event.pointerType === "touch" ||
          !event.isPrimary ||
          event.button !== 0
        )
          return;
        drag = undefined;
        start(event, event.pointerId, point(event, event.timeStamp), false);
      },
      pointermove(event: PointerEvent) {
        if (event.pointerType === "touch" || drag?.id !== event.pointerId)
          return;
        const current = drag;
        move(current, point(event, event.timeStamp), () => {
          current.panel.setPointerCapture(event.pointerId);
          draggedWithMouse = true;
          return true;
        });
      },
      pointerup(event: PointerEvent) {
        if (event.pointerType !== "touch" && drag?.id === event.pointerId)
          finish(drag, point(event, event.timeStamp));
      },
      lostpointercapture(event: PointerEvent) {
        if (event.pointerType !== "touch" && drag?.id === event.pointerId)
          finish(drag);
      },
      pointerleave(event: PointerEvent) {
        if (
          event.pointerType !== "touch" &&
          drag?.id === event.pointerId &&
          !drag.active
        )
          drag = undefined;
      },
      touchstart(event: TouchEvent) {
        if (drag) finish(drag);
        const first = event.changedTouches[0];
        if (event.touches.length === 1 && first)
          start(event, first.identifier, point(first, event.timeStamp), true);
      },
      touchmove(event: TouchEvent) {
        const next = touch(event);
        if (!next || !drag) return;
        move(drag, point(next, event.timeStamp), () => event.cancelable);
        if (drag?.active && event.cancelable) event.preventDefault();
      },
      touchend(event: TouchEvent) {
        const end = touch(event);
        if (end && drag) finish(drag, point(end, event.timeStamp));
      },
      touchcancel(event: TouchEvent) {
        if (touch(event) && drag) finish(drag);
      },
    },
  };
}
