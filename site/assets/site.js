// What every page of the site shares: the search over the documentation, the menu of the demos and
// the folding lists. No dependencies; the index is a file of the site, fetched when the field is used.

const form = document.querySelector("form.search");
const field = document.getElementById("search");
const root = form.dataset.root;

// --- the lists -----------------------------------------------------------------------------------

// A list that is closed on narrow screens has no summary to open it with on wide ones.
for (const [selector, query] of [["details.side", "(max-width: 899px)"], ["details.toc", "(max-width: 1279px)"]]) {
  const list = document.querySelector(selector);
  if (list) matchMedia(query).addEventListener("change", (e) => (list.open = !e.matches));
}
// On a narrow screen, going to a section closes the list it was chosen from.
document.querySelector("details.toc")?.addEventListener("click", (e) => {
  if (e.target.closest("a") && matchMedia("(max-width: 1279px)").matches) e.currentTarget.open = false;
});
document.querySelector("details.side a[aria-current]")?.scrollIntoView({ block: "nearest" });

const menu = document.querySelector(".top details.menu");
document.addEventListener("click", (e) => {
  if (!menu.contains(e.target)) menu.open = false;
});
menu.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && menu.open) {
    menu.open = false;
    menu.querySelector("summary").focus();
  }
});

// The section in view, in the table of contents.
const entries = new Map([...document.querySelectorAll("details.toc a")].map((a) => [decodeURIComponent(a.hash.slice(1)), a]));
if (entries.size) {
  const headings = [...entries.keys()].map((id) => document.getElementById(id)).filter(Boolean);
  let scheduled = false;
  const mark = () => {
    scheduled = false;
    const above = headings.findLast((h) => h.getBoundingClientRect().top < innerHeight / 4);
    for (const [id, a] of entries) {
      if (id === above?.id) a.setAttribute("aria-current", "true");
      else a.removeAttribute("aria-current");
    }
  };
  addEventListener("scroll", () => {
    if (!scheduled) requestAnimationFrame(mark);
    scheduled = true;
  }, { passive: true });
  mark();
}

// --- the search ------------------------------------------------------------------------------------

const LIMIT = 12;
let index = null;
let active = -1;
// The number of the current search. The index can take long to load, and what is found then must not open over
// a page on which the reader has gone on: whoever starts another search or dismisses this one counts up.
let current = 0;

const list = document.createElement("ul");
list.id = "search-results";
list.setAttribute("role", "listbox");
list.setAttribute("aria-label", "Search results");
const status = document.createElement("p");
status.className = "search-status";
status.setAttribute("role", "status");
const panel = document.createElement("div");
panel.className = "search-panel";
panel.hidden = true;
panel.append(list, status);
form.append(panel);
field.setAttribute("role", "combobox");
field.setAttribute("aria-controls", list.id);
field.setAttribute("aria-autocomplete", "list");
field.setAttribute("aria-expanded", "false");

/** The index: [url, page, heading, text] of every section, each also in lower case. */
function load() {
  index ??= fetch(new URL("search.json", import.meta.url))
    .then((response) => {
      if (!response.ok) throw new Error(`${response.status} ${response.statusText}`);
      return response.json();
    })
    .then((all) => all.map(([url, page, heading, text]) => ({ url, page, heading, text, p: page.toLowerCase(), h: heading.toLowerCase(), t: text.toLowerCase() })));
  index.catch(() => (index = null));
  return index;
}

/** How well a section answers the words; 0 if one of them is missing. */
function score(section, words, phrase) {
  let sum = 0;
  for (const w of words) {
    let best = 0;
    if (section.h === w) best = 60;
    else if (section.h.split(/[.\s]/).includes(w)) best = 40;
    else if (section.h.startsWith(w)) best = 30;
    else if (section.h.includes(w)) best = 20;
    if (section.p.includes(w)) best = Math.max(best, section.h ? 8 : 35);
    if (section.t.includes(w)) best += 1 + Math.min(4, section.t.split(w).length - 1);
    if (!best) return 0;
    sum += best;
  }
  if (section.h === phrase) sum += 60;
  else if (words.length > 1 && section.t.includes(phrase)) sum += 12;
  // Of equals, the shorter heading is the more general one.
  return sum - Math.min(10, section.h.length) / 100;
}

/** The text around the first word that occurs in it. */
function excerpt(section, words) {
  const at = Math.min(...words.map((w) => section.t.indexOf(w)).filter((i) => i >= 0));
  const from = Number.isFinite(at) ? Math.max(0, section.text.lastIndexOf(" ", Math.max(0, at - 40)) + 1) : 0;
  return (from ? "… " : "") + section.text.slice(from, from + 150);
}

/** Appends `text` to `node` with the words set off. */
function marked(node, text, words) {
  const pattern = new RegExp(`(${words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "gi");
  for (const [i, piece] of text.split(pattern).entries()) {
    if (!piece) continue;
    if (i % 2) node.append(Object.assign(document.createElement("mark"), { textContent: piece }));
    else node.append(piece);
  }
}

function choose(i) {
  active = i;
  for (const [j, item] of [...list.children].entries()) item.setAttribute("aria-selected", String(j === i));
  if (i >= 0) {
    field.setAttribute("aria-activedescendant", list.children[i].id);
    list.children[i].scrollIntoView({ block: "nearest" });
  } else field.removeAttribute("aria-activedescendant");
}

function show(open) {
  panel.hidden = !open;
  field.setAttribute("aria-expanded", String(open && list.children.length > 0));
  if (!open) choose(-1);
}

/** Closes the results, also those that are still to come. */
function dismiss() {
  current += 1;
  show(false);
}

/** Shows what is found for the text in the field, and returns whether the reader still waited for it. */
async function search() {
  const mine = ++current;
  const phrase = field.value.trim().toLowerCase();
  const words = phrase.split(/[\s()"'`]+/).filter(Boolean);
  if (!words.length) {
    list.replaceChildren();
    show(false);
    return true;
  }
  let found;
  try {
    found = (await load()).map((section) => ({ section, s: score(section, words, phrase) })).filter((x) => x.s > 0);
  } catch (e) {
    if (mine !== current) return false;
    list.replaceChildren();
    status.textContent = `The search index did not load (${e.message}).`;
    show(true);
    return true;
  }
  if (mine !== current) return false;
  found.sort((a, b) => b.s - a.s);
  list.replaceChildren(
    ...found.slice(0, LIMIT).map(({ section }, i) => {
      const item = document.createElement("li");
      item.id = `search-result-${i}`;
      item.setAttribute("role", "option");
      const link = document.createElement("a");
      link.href = root + section.url;
      link.tabIndex = -1;
      const title = document.createElement("strong");
      marked(title, section.heading || section.page, words);
      const where = document.createElement("span");
      where.textContent = section.heading ? section.page : "";
      const text = document.createElement("small");
      marked(text, excerpt(section, words), words);
      link.append(title, " ", where, text);
      item.append(link);
      return item;
    }),
  );
  status.textContent = found.length > LIMIT ? `${LIMIT} of ${found.length} results` : found.length === 1 ? "1 result" : `${found.length || "No"} results`;
  show(true);
  choose(found.length ? 0 : -1);
  return true;
}

// The index loads before the first letter, and text that is still there is searched for again.
field.addEventListener("focus", () => {
  load().catch(() => {});
  search();
});
field.addEventListener("input", search);
field.addEventListener("keydown", (e) => {
  const n = list.children.length;
  if (e.key === "Escape") {
    const closed = panel.hidden;
    dismiss();
    if (closed) return;
  } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && n) {
    show(true);
    choose((active + (e.key === "ArrowDown" ? 1 : n - 1) + (active < 0 && e.key === "ArrowUp" ? 1 : 0)) % n);
  } else return;
  e.preventDefault();
});
form.addEventListener("submit", async (e) => {
  e.preventDefault();
  if (panel.hidden && !(await search())) return;
  list.children[Math.max(0, active)]?.querySelector("a").click();
});
// Choosing a result on the same page leaves the results open otherwise.
list.addEventListener("click", dismiss);
form.addEventListener("focusout", (e) => {
  if (!form.contains(e.relatedTarget)) dismiss();
});
// The panel must not take the focus from the field before a click on it arrives.
panel.addEventListener("mousedown", (e) => e.preventDefault());
document.addEventListener("keydown", (e) => {
  const typing = e.target instanceof Element && e.target.closest("input, textarea, select, [contenteditable]");
  if (e.key === "/" && !typing && !e.ctrlKey && !e.metaKey && !e.altKey) {
    e.preventDefault();
    field.focus();
    field.select();
  }
});
