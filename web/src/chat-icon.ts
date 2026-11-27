import { h } from "snabbdom";

const paths = {
  check: "M2 6l2.6 2.6L10 3",
  cross: "M3 3l6 6M9 3L3 9",
  up: "M6 10V2M2.5 5.5 6 2l3.5 3.5",
  left: "M8 2 4 6l4 4",
  right: "M4 2l4 4-4 4",
};

export const chatIcon = (name: keyof typeof paths) =>
  h(
    "svg.chat-icon",
    {
      attrs: {
        viewBox: "0 0 12 12",
        "aria-hidden": "true",
        focusable: "false",
      },
    },
    [
      h("path", {
        attrs: {
          d: paths[name],
          fill: "none",
          stroke: "currentColor",
          "stroke-width": "1.5",
          "stroke-linecap": "square",
          "stroke-linejoin": "miter",
        },
      }),
    ],
  );
