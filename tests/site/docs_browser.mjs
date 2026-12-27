// The documentation pages in a real browser: they fit every width, links land below the header, the
// navigation and the search work from the keyboard, and nothing leaves the site.
//
//     node tests/site/docs_browser.mjs build/site
//
// See browser.mjs for how the browser is found and what fails every check.

import { readdirSync } from "node:fs";
import { join, relative, resolve, sep } from "node:path";
import { browserChecks } from "./browser.mjs";

const site = resolve(process.argv[2] ?? "build/site");
const pages = readdirSync(site, { recursive: true, withFileTypes: true })
  .filter((f) => f.isFile() && f.name.endsWith(".html"))
  .map((f) => relative(site, join(f.parentPath, f.name)).split(sep).join("/"))
  .sort();
// The Rust API pages come from rustdoc, which has checks of its own: the first page and one of each crate.
const rustdoc = pages.filter((p) => p.startsWith("rustdoc/"));
const documentation = pages.filter((p) => !p.startsWith("rustdoc/") && !p.startsWith("demo/") && !p.startsWith("playground/"));

await browserChecks(
  { name: "documentation", site, needs: ["index.html", "assets/search.json", "docs/reference/algorithms.html"] },
  async (t) => {
    const go = async (path) => {
      await t.open(path);
      const file = path.split("#")[0];
      await t.until(`location.pathname.endsWith(${JSON.stringify(`/${file}`)}) && document.readyState === "complete"`, path);
    };
    const width = "[document.documentElement.scrollWidth, document.documentElement.clientWidth]";

    // 1. Every page at every width.
    for (const size of [[1440, 900], [1000, 768], [360, 740]]) {
      await t.emulate({ size });
      const wide = [], tall = [];
      for (const path of documentation) {
        await go(path);
        const [scroll, client] = await t.evaluate(width);
        if (scroll > client) wide.push(`${path} ${scroll} > ${client}`);
        const height = await t.evaluate("document.querySelector('.top').getBoundingClientRect().height");
        if (height > (size[0] > 760 ? 64 : 100)) tall.push(`${path} ${height}`);
      }
      t.check(`${documentation.length} pages fit ${size[0]} pixels without scrolling sideways`, wide.length === 0, wide.join(", "));
      t.check(`the header takes ${size[0] > 760 ? "one line" : "two lines"} at ${size[0]} pixels`, tall.length === 0, tall.join(", "));
    }

    // Systems differ in their fonts: a wide one must not break the header into more lines.
    for (const path of ["docs/library.html", "demo/constellation/index.html", "playground/index.html"]) {
      await t.emulate({ size: [360, 740] });
      await go(path);
      const height = await t.evaluate(`(() => {
        document.head.append(Object.assign(document.createElement("style"), { textContent: "body, .top * { font-family: Verdana, 'DejaVu Sans', sans-serif !important }" }));
        return document.querySelector(".top").getBoundingClientRect().height;
      })()`);
      t.check(`the header of ${path} takes two lines on a phone in a wide font`, height <= 100, `${height}`);
    }

    // 2. A link to a section shows its heading.
    for (const size of [[1440, 900], [667, 375], [390, 844]]) {
      await t.emulate({ size });
      await go("index.html");
      await go("docs/semantics.html#repositories");
      await t.sleep(200);
      const heading = await t.evaluate(`(() => {
        const h = document.getElementById("repositories"), b = h.getBoundingClientRect();
        const top = document.querySelector(".top").getBoundingClientRect();
        return { below: b.top >= Math.max(0, top.bottom) - 1 && b.bottom <= innerHeight, hit: document.elementFromPoint(b.left + 10, b.top + 10) === h };
      })()`);
      t.check(`at ${size.join("x")} a link to a section shows its heading`, heading.below && heading.hit, JSON.stringify(heading));
    }

    // 3. Where the reader is.
    await t.emulate({ size: [1440, 900] });
    const lost = [];
    for (const path of documentation) {
      await go(path);
      if (path === "rustdoc/index.html") continue;
      const marks = await t.evaluate(`document.querySelectorAll('.side a[aria-current="page"]').length`);
      if (marks !== 1) lost.push(`${path} ${marks}`);
    }
    t.check("the list of pages marks the current one", lost.length === 0, lost.join(", "));
    await go("docs/reference/algorithms.html#algorithms.modularity");
    await t.sleep(200);
    t.check("the table of contents marks the section in view", (await t.evaluate(`document.querySelector('.toc a[aria-current]')?.textContent`)) === "Communities");
    await t.audit("names, labels and IDs of a reference page are sound");

    // 4. The lists fold on a narrow screen.
    await t.emulate({ size: [390, 844] });
    await go("docs/library.html");
    t.check("the lists are folded on a phone", await t.evaluate("!document.querySelector('.side').open && !document.querySelector('.toc').open"));
    t.check("the title is on the first screen of a phone", await t.evaluate("document.querySelector('h1').getBoundingClientRect().bottom < innerHeight / 2"));
    await t.evaluate("document.querySelector('.toc').open = true; document.querySelector('.toc a[href=\"#centrality\"]').click()");
    await t.sleep(100);
    t.check("choosing a section folds the list and shows the section", await t.evaluate("!document.querySelector('.toc').open && Math.abs(document.getElementById('centrality').getBoundingClientRect().top) < 60"));
    await t.audit("names, labels and IDs are sound on a phone");

    // 5. The keyboard alone: the skip link, the menu, the search.
    await t.emulate({ size: [1440, 900] });
    await go("docs/library.html");
    await t.key("Tab");
    t.check("the first stop of the Tab key skips to the content", (await t.evaluate("document.activeElement.className")) === "skip");
    await t.key("Enter");
    t.check("and leads there", (await t.evaluate("location.hash")) === "#main");
    await t.evaluate("document.querySelector('.menu summary').focus()");
    await t.key("Enter");
    t.check("Enter opens the menu of the demos", await t.evaluate("document.querySelector('.menu').open && document.querySelector('.menu a').offsetParent !== null"));
    await t.key("Tab");
    t.check("Tab goes into the menu", (await t.evaluate("document.activeElement.textContent")) === "Interactive demo");
    await t.key("Escape");
    t.check("Escape closes the menu and returns", await t.evaluate("!document.querySelector('.menu').open && document.activeElement.tagName === 'SUMMARY'"));

    await t.evaluate("document.activeElement.blur()");
    await t.text("/");
    t.check("the slash key goes to the search", (await t.evaluate("document.activeElement.id")) === "search");
    const search = async (words) => {
      await t.evaluate("document.getElementById('search').value = ''");
      await t.text(words);
      await t.until(`document.getElementById("search").value === ${JSON.stringify(words)} && document.querySelector(".search-status").textContent.includes("result")`, `results for ${words}`);
      await t.sleep(100);
      return t.evaluate(`[...document.querySelectorAll(".search-panel li")].map((li) => li.querySelector("strong").textContent + " @ " + li.querySelector("a").getAttribute("href"))`);
    };
    let found = await search("stochastic_block_model");
    t.check("the search finds a function by its name", found[0] === "stochastic_block_model @ ../docs/reference/generators.html#generators.stochastic_block_model", found.slice(0, 3).join(" | "));
    found = await search("PageRankIndex.at");
    t.check("and a method", found[0] === "PageRankIndex.at @ ../docs/reference/chronograph.html#PageRankIndex.at", found.slice(0, 3).join(" | "));
    found = await search("merge conflict");
    t.check("and a subject", found.length > 3 && found.some((x) => x.includes("docs/semantics.html")), found.join(" | "));
    const none = await search("zzzz");
    t.check("and says when there is nothing", none.length === 0 && (await t.evaluate("document.querySelector('.search-status').textContent")) === "No results");
    await search("treewidth");
    await t.key("ArrowDown");
    const second = await t.evaluate(`(() => { const f = document.getElementById("search"), a = document.getElementById(f.getAttribute("aria-activedescendant")); return [a.getAttribute("aria-selected"), a === document.querySelectorAll(".search-panel li")[1], f.getAttribute("aria-expanded"), a.querySelector("a").href]; })()`);
    t.check("the arrow keys choose a result", second[0] === "true" && second[1] && second[2] === "true", JSON.stringify(second));
    await t.audit("names, labels and IDs are sound with the results open");
    await t.key("Enter");
    await t.until(`location.href === ${JSON.stringify(second[3])}`, "the chosen result");
    t.check("Enter opens it", true);
    await go("docs/library.html");
    await t.evaluate("document.getElementById('search').focus()");
    await search("louvain");
    await t.key("Escape");
    t.check("Escape closes the results", await t.evaluate("document.querySelector('.search-panel').hidden && document.activeElement.id === 'search'"));

    // The index can take long, or not come at all. The reader has gone on then, and nothing opens over the page.
    await t.emulate({ size: [320, 690] });
    for (const [how, answer] of [["late", "resolve(load(url, ...rest))"], ["lost", "reject(new TypeError('no network'))"]]) {
      const restore = await t.before(`(() => {
        const load = window.fetch;
        window.fetch = (url, ...rest) => window.online || !String(url).endsWith("search.json") ? load(url, ...rest) : new Promise((resolve, reject) => (window.answer = () => void ${answer}));
      })()`);
      const state = () => t.evaluate(`(() => {
        const field = document.getElementById("search"), panel = document.querySelector(".search-panel");
        return { on: document.activeElement.tagName, hidden: panel.hidden, expanded: field.getAttribute("aria-expanded"), page: location.pathname, found: panel.querySelectorAll("li").length };
      })()`);
      // Whoever pressed Enter before leaving is not taken to another page either.
      for (const keys of [["Tab"], ["Enter", "Tab"]]) {
        await go("docs/library.html");
        await t.evaluate("document.activeElement.blur()");
        await t.text("/");
        await t.text("from_arrow");
        for (const key of keys) await t.key(key);
        await t.evaluate("answer()");
        await t.sleep(600);
        const after = await state();
        t.check(`a ${how} index opens nothing after ${keys.join(" and ")}`, after.on !== "INPUT" && after.hidden && after.expanded === "false" && after.page.endsWith("/docs/library.html"), JSON.stringify(after));
      }
      // Back in the field, the text that is still there has its results.
      await t.evaluate("window.online = true; document.getElementById('search').focus()");
      await t.until("!document.querySelector('.search-panel').hidden", "the results");
      const back = await state();
      t.check(`and back in the field the results of a ${how} index are there`, back.found > 0 && back.expanded === "true", JSON.stringify(back));
      await restore();
    }
    await t.emulate({ size: [1440, 900] });

    // 6. The reference: the parameters of a function, one step from the library page.
    await go("docs/library.html");
    await t.evaluate(`[...document.querySelectorAll("a.api-link")].find((a) => a.textContent === "node2vec_walks").click()`);
    await t.until("location.pathname.endsWith('/docs/reference/algorithms.html') && document.readyState === 'complete'", "the reference");
    const entry = await t.evaluate(`document.getElementById("algorithms.node2vec_walks").closest("section").textContent`);
    t.check("the library page leads to a function's signature", entry.includes("walk_length: int") && entry.includes("q: float = 1.0") && entry.includes("Cost"), entry.slice(0, 200));

    // 7. The Rust API: its pages take the icon from this site and lead back to an index.
    if (rustdoc.length) {
      for (const path of ["rustdoc/index.html", ...rustdoc.filter((p) => /^rustdoc\/chronograph_\w+\/index\.html$/.test(p)), "rustdoc/chronograph_core/algorithms/fn.bfs_edges.html"]) {
        if (!rustdoc.includes(path)) continue;
        await go(path);
        t.check(`${path} shows the icon`, await t.evaluate(`[...document.images].filter((i) => i.src.includes("icon")).every((i) => i.complete && i.naturalWidth > 0)`));
      }
      // The source file that lies deepest: rustdoc on Windows wrote a backslash into the paths of such pages.
      const [source] = rustdoc.filter((p) => p.startsWith("rustdoc/src/")).sort((a, b) => b.split("/").length - a.split("/").length);
      if (source) {
        await go(source);
        const assets = await t.evaluate(`(async () => {
          const urls = [...document.querySelectorAll("link[href], script[src]")].map((e) => e.href || e.src);
          const lost = (await Promise.all(urls.map(async (url) => [(await fetch(url)).status, url]))).filter(([status]) => status !== 200);
          return { fonts: document.querySelectorAll("link[rel=preload][as=font]").length, lost, slashes: !document.head.innerHTML.includes("..\\\\") };
        })()`);
        t.check(`${source} finds its fonts, styles and scripts`, assets.fonts > 0 && assets.lost.length === 0 && assets.slashes, JSON.stringify(assets));
      }
      for (const path of ["rustdoc/help.html", "rustdoc/settings.html"]) {
        if (!rustdoc.includes(path)) continue;
        await go(path);
        const [href, status] = await t.evaluate(`(async () => { const a = document.querySelector("a.logo-container"); return a ? [a.href, (await fetch(a.href)).status] : ["none", 200]; })()`);
        t.check(`${path} leads back to the crates`, status === 200, `${href} ${status}`);
      }
    }
  },
);
