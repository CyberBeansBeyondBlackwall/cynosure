import { h } from "snabbdom";

// The one drawn icon set: square caps and mitre joins match the sharp style,
// where font glyphs (✓ ✕ ↑) have round ends and overshoot the cap height.
// Arrows are drawn to the label's cap height with letter-weight strokes.
const icons = {
  settings: {
    d: "M4.9 1h2.2l.3 1.5.8.5 1.5-.5 1.1 1.9-1.1 1v1.1l1.1 1-1.1 1.9-1.5-.5-.8.5-.3 1.6H4.9l-.3-1.6-.8-.5-1.5.5-1.1-1.9 1.1-1V5.4l-1.1-1 1.1-1.9 1.5.5.8-.5zM6 4.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z",
    width: 0.8,
  },
  check: { d: "M2.2 6.4l2.6 2.6L9.8 3.2", width: 2 },
  cross: { d: "M3 3l6 6M9 3l-6 6", width: 2 },
  up: { d: "M6 11V1.8M2.2 5.6L6 1.8l3.8 3.8", width: 2.2 },
  down: { d: "M6 1v9.2M2.2 6.4L6 10.2l3.8-3.8", width: 2.2 },
  left: { d: "M8 2 4 6l4 4", width: 1.5 },
  right: { d: "M4 2l4 4-4 4", width: 1.5 },
  reply: {
    d: "M4.5 2.5 1.5 5.5l3 3M1.5 5.5H8a2.5 2.5 0 0 1 2.5 2.5v2",
    width: 1.5,
  },
};

export type IconName = keyof typeof icons;

export const chatIcon = (name: IconName) =>
  h(
    "svg.chat-icon",
    {
      attrs: {
        viewBox: "0 0 12 12",
        "aria-hidden": "true",
        focusable: "false",
        "data-icon": name,
      },
    },
    [
      h("path", {
        attrs: {
          d: icons[name].d,
          fill: "none",
          stroke: "currentColor",
          "stroke-width": String(icons[name].width),
          "stroke-linecap": "square",
          "stroke-linejoin": "miter",
        },
      }),
    ],
  );

// One tick: delivered; two: the assistant has read it.
export const chatTicks = (read: boolean) =>
  h(
    "svg.chat-icon.chat-ticks",
    {
      attrs: {
        viewBox: "0 0 16 10",
        "aria-hidden": "true",
        focusable: "false",
      },
    },
    ["M1 5.5l3 3L10.5 1.5", ...(read ? ["M7.5 8.5L14.5 1.5"] : [])].map((d) =>
      h("path", {
        attrs: {
          d,
          fill: "none",
          stroke: "currentColor",
          "stroke-width": "1.4",
          "stroke-linecap": "square",
          "stroke-linejoin": "miter",
        },
      }),
    ),
  );
