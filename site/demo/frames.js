// Tables and other wide things in frames of their own (used by Ontology Studio and the Resilience Lab):
// where the screen is narrower than the table, the frame (`.wide`, or `.scroll` for the long ones)
// scrolls and the page stays in place. A frame with something to scroll and no control inside is a
// named stop for Tab, where the arrow keys scroll it; one that shows everything is not.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

export const FRAMES = ".wide, .scroll";

const sizes = new ResizeObserver((entries) => {
  for (const { target } of entries) if (!target.isConnected) sizes.unobserve(target);
  for (const frame of new Set(entries.map(({ target }) => target.closest(FRAMES)))) if (frame?.isConnected) mark(frame);
});

function mark(frame) {
  const scrolls = frame.scrollWidth > frame.clientWidth || frame.scrollHeight > frame.clientHeight;
  if (scrolls && !frame.querySelector("a[href], button, input, select, summary, textarea")) {
    frame.tabIndex = 0;
    frame.setAttribute("role", "region");
    frame.setAttribute("aria-label", title(frame));
  } else for (const name of ["tabindex", "role", "aria-label"]) frame.removeAttribute(name);
}

/** What a frame shows: the caption of its table, the label of its content or the heading above it. */
function title(frame) {
  const above = [...document.querySelectorAll("h2, h3")].filter((h) => h.compareDocumentPosition(frame) & Node.DOCUMENT_POSITION_FOLLOWING);
  return frame.querySelector("caption")?.textContent ?? frame.firstElementChild.getAttribute("aria-label") ?? above.at(-1)?.textContent ?? "Table";
}

/** Follows the sizes of the frames in `root` (or of `root`, if it is one) and of what they hold; to be
 * called for everything that was drawn anew. */
export function watchFrames(root) {
  for (const frame of root.matches(FRAMES) ? [root] : root.querySelectorAll(FRAMES)) {
    for (const e of [frame, ...frame.children]) sizes.observe(e);
  }
}
