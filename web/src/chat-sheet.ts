// Drag only from the handle, so vertical gestures in the body remain scrolls.
export function sheetDrag(dismiss: () => void) {
  let drag:
    | { id: number; y: number; time: number; sheet: HTMLDialogElement }
    | undefined;
  function release(e: PointerEvent, allowDismiss: boolean) {
    if (!drag || e.pointerId !== drag.id) return;
    const { sheet, y, time } = drag;
    drag = undefined;
    const dy = e.clientY - y;
    sheet.style.removeProperty("transform");
    if (
      allowDismiss &&
      (dy > sheet.offsetHeight / 4 ||
        (dy > 24 && dy / Math.max(1, e.timeStamp - time) > 0.65))
    )
      dismiss();
  }
  return {
    pointerdown(e: PointerEvent) {
      if (drag || !e.isPrimary || e.button !== 0) return;
      const handle = e.currentTarget as HTMLElement;
      const sheet = handle.closest("dialog");
      if (!sheet) return;
      handle.setPointerCapture(e.pointerId);
      drag = { id: e.pointerId, y: e.clientY, time: e.timeStamp, sheet };
    },
    pointermove(e: PointerEvent) {
      if (drag?.id === e.pointerId)
        drag.sheet.style.transform = `translateY(${Math.max(0, e.clientY - drag.y)}px)`;
    },
    pointerup: (e: PointerEvent) => release(e, true),
    pointercancel: (e: PointerEvent) => release(e, false),
    lostpointercapture: (e: PointerEvent) => release(e, false),
  };
}
