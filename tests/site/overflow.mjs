// What is wider than the screen: for the checks of the demos at the widths of phones.

/** Evaluated in a page, gives how far the page scrolls sideways (`page`, in pixels) and the elements in
 * <main> that end outside of the box they belong to, and of whatever cuts them off, without a frame
 * between the two that scrolls (`out`). */
export const OVERFLOW = `(() => {
  const root = document.documentElement;
  const name = (e) => e.tagName.toLowerCase() + (e.id ? "#" + e.id : "") + [...e.classList].map((c) => "." + c).join("");
  const outside = (e) => {
    const { left, right, width } = e.getBoundingClientRect();
    if (width <= 1 || e.matches("svg *, .labels *")) return null; // hidden, only for screen readers, or in a picture
    for (let p = e.parentElement; p; p = p.parentElement) {
      const { overflowX } = getComputedStyle(p), box = p.getBoundingClientRect();
      if (/auto|scroll/.test(overflowX)) return null;
      if ((overflowX !== "visible" || p.matches("main, section, .box, .bar")) && (right > box.right + 1 || left < box.left - 1)) return p;
      if (p.matches("main")) return null;
    }
  };
  const out = [];
  for (const e of document.querySelectorAll("main *")) {
    const box = outside(e);
    if (box) out.push(name(e) + " in " + name(box));
  }
  return { page: root.scrollWidth - root.clientWidth, out: out.slice(0, 5) };
})()`;
