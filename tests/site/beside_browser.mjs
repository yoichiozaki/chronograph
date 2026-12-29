// Browser check of the built page "Side by side". No scripts/verify.py profile runs it; the Pages workflow does,
// before deploying (see docs/verification.md). It has no dependencies: browser.mjs serves the site locally and
// drives a Chromium-family browser.
//   node tests/site/beside_browser.mjs [build/site]
//
// The browser is found through CHROME_PATH or the usual install locations; without one the check
// is skipped (exit 0), unless CHRONOGRAPH_REQUIRE_BROWSER=1. The checks cover both sides at work in their workers,
// the same answers and the same picture on both maps, choosing and closing roads by pointer and keyboard, pausing,
// other towns, and small screens. tests/site/beside.mjs checks the answers themselves, against a third computation.

import { browserChecks } from "./browser.mjs";
import { OVERFLOW } from "./overflow.mjs";

const PAGE = "demo/beside/index.html";
const text = (selector) => `document.querySelector(${JSON.stringify(selector)}).textContent`;
const STATE = `document.getElementById("app")?.dataset.state`;
const VERDICT = text("#verdict");
const EFFECT = text("#effect");
const TRIED = (way) => `Number(${text(`[data-way="${way}"] [data-tried]`)}.split(" ")[0].replaceAll(",", ""))`;
const click = (selector) => `document.querySelector(${JSON.stringify(selector)}).click()`;
/** How many pixels of the two maps differ. */
const DIFFERENT = `(() => {
  const [a, b] = [...document.querySelectorAll("canvas[data-roads]")].map((c) => new Uint32Array(c.getContext("2d").getImageData(0, 0, c.width, c.height).data.buffer));
  return a.length === b.length ? a.reduce((n, x, i) => n + (x !== b[i]), 0) : Infinity;
})()`;
/** The part of a map's pixels, in per cent, that is this bright: roads whose closure delays somebody are. */
const BRIGHT = (way) => `(() => {
  const canvas = document.querySelector('[data-way="${way}"] canvas');
  const { data } = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height);
  let bright = 0;
  for (let i = 0; i < data.length; i += 4) if (data[i] > 140) bright++;
  return (400 * bright) / data.length;
})()`;

await browserChecks(
  { name: "beside", site: process.argv[2] ?? "build/site", needs: [PAGE, "playground/chronograph.wasm", "docs/alternatives.html"], size: [1280, 1000] },
  async (t) => {
    const { evaluate, until, check } = t;
    const done = (label) => until(`${STATE} === "done"`, label, 240000);
    const size = (side) => evaluate(`(() => { const s = document.getElementById("size"); s.value = "${side}"; s.dispatchEvent(new Event("change")); })()`);

    await t.emulate({ size: [1280, 1000], features: { "prefers-reduced-motion": "reduce" } });
    await t.open(PAGE);
    await until(`${STATE} === "paused" || ${STATE} === "running"`, "the town");
    check("reduced motion starts paused", await evaluate(`${STATE} === "paused" && ${text("#go")} === "Go on"`));
    await evaluate(`document.getElementById("browse").focus()`);
    for (const [key, name] of [["ArrowRight", "66th Street, 60th to 61st Avenue"], ["End", "1st Avenue, 1st to 2nd Street"]]) {
      await t.key(key);
      await until(`${text("#road")} === ${JSON.stringify(name)} && /^(Without this road|Closing it changes nothing)/.test(${EFFECT})`, `inspect ${name}`);
      check(`${key} announces the chosen road`, (await evaluate(`document.getElementById("browse").getAttribute("aria-valuetext")`)) === name);
    }
    check("both maps wait while individual roads can be inspected", await evaluate(`${TRIED("hand")} === 0 && ${TRIED("chronograph")} === 0 && !document.querySelector("#top button")`));
    await evaluate(`document.getElementById("go").focus()`);
    await t.key("Enter");
    await until(`${TRIED("hand")} > 0 && ${TRIED("chronograph")} > 0`, "both sides start on request");

    await t.emulate({ size: [1280, 1000] });
    await t.open(PAGE);
    await until(`${STATE} === "running" && ${TRIED("hand")} > 100 && ${TRIED("chronograph")} > 100`, "both sides at work");
    check("both sides begin by themselves", true);
    await until(`/^Chronograph is done after [\\d.]+ s\\. By hand it takes about [\\d.]+ (s|min) more\\.$/.test(${VERDICT})`, "Chronograph", 120000);
    check("Chronograph is done first", (await evaluate(TRIED("hand"))) < 17926);
    check("then the roads that matter most are known", (await evaluate(`document.querySelectorAll("#top button").length`)) === 5);
    await done("the side by hand");
    const verdict = await evaluate(VERDICT);
    t.note(verdict);
    const [, slow, fast, times] = /^The same answer for all 17,926 roads\. By hand: ([\d.]+) s, with Chronograph: ([\d.]+) s\. That is ([\d.]+) times as fast\.$/.exec(verdict) ?? [];
    check("the answers are the same, and one side needs a part of the time", Number(slow) > 2 * Number(fast) && Number(times) > 2, verdict);
    const [bright, different] = [await evaluate(BRIGHT("hand")), await evaluate(DIFFERENT)];
    check("both maps show the same picture, pixel by pixel", bright > 2 && different === 0, `${bright} ${different}`);
    check("the page says how many places a closed road concerns", /on average those of \d+ places out of 10,000/.test(await evaluate(text("#concerned"))));

    // Choosing a road, from the list and on the map.
    const first = await evaluate(`(() => { const b = document.querySelector("#top button"); b.focus(); b.click(); return b.textContent; })()`);
    await until(`/^Without this road, the fire brigade would reach [\\d,]+ places? later, by .+ on average and .+ at most(, and could not reach .+)?\\.$/.test(${EFFECT})`, "what the road is about");
    check("a road from the list is chosen", (await evaluate(text("#road"))) === first && (await evaluate(`document.querySelector("#top button").getAttribute("aria-pressed")`)) === "true");
    const place = await evaluate(`(() => { const b = document.querySelector('[data-way="chronograph"] .map').getBoundingClientRect(); return [b.left + b.width * 0.31, b.top + b.height * 0.72]; })()`);
    for (const type of ["mousePressed", "mouseReleased"]) await t.mouse(type, ...place);
    await until(`${text("#road")} !== ${JSON.stringify(first)} && /^(Without this road|Closing it changes nothing)/.test(${EFFECT})`, "a road on the map");
    check("a click on a map chooses the road there", /(Street|Avenue), \d+|^Bridge on/.test(await evaluate(text("#road"))));

    // Closing it for good, and opening it again, from the keyboard.
    await evaluate(`document.querySelector("#top button").focus()`);
    await t.key("Enter");
    await until(`!document.getElementById("close").hidden && ${text("#road")} === ${JSON.stringify(first)}`, "the first road again");
    await evaluate(`document.getElementById("close").focus()`);
    await t.key("Enter");
    await until(`${STATE} === "running" && document.querySelectorAll("#closed li").length === 1`, "a town without it");
    check("a closed road is listed", (await evaluate(text("#closed li"))).startsWith(first), await evaluate(text("#closed li")));
    await done("both sides without the road");
    check("both sides agree about the town without it", (await evaluate(VERDICT)).startsWith("The same answer for all 17,925 roads."), await evaluate(VERDICT));
    check("other roads matter most now", !(await evaluate(`[...document.querySelectorAll("#top button")].map((b) => b.textContent)`)).includes(first));
    await evaluate(`document.querySelector("#closed button").focus()`);
    await t.key("Enter");
    await until(`${STATE} === "running" && !document.querySelector("#closed li")`, "the road open again");

    // Another town, in the middle of a run; pausing.
    await size(200);
    await until(`${TRIED("hand")} > 20 && ${text('[data-way="hand"] [data-tried]')}.includes("of 72,215 roads")`, "a large town");
    await evaluate(click("#go"));
    await t.sleep(400);
    const before = await evaluate(TRIED("hand"));
    await t.sleep(600);
    check("a pause is one", (await evaluate(`${STATE} === "paused" && ${text("#go")} === "Go on"`)) && (await evaluate(TRIED("hand"))) === before);
    await evaluate(click("#go"));
    await until(`${TRIED("hand")} > ${before}`, "the run goes on");
    await size(40);
    await done("a small town");
    check("a small town says what it shows", /^The same answer for all 2,792 roads\. .*(needs nothing better than Dijkstra's algorithm|times as fast)/.test(await evaluate(VERDICT)), await evaluate(VERDICT));

    check("the programs of both sides can be read", (await evaluate(text('[data-code="hand"]'))).includes("Dijkstra's algorithm with a binary heap") && (await evaluate(text('[data-code="chronograph"]'))).includes('"index_at"'));
    await t.audit("every control has a name, no ID twice");
    for (const width of [320, 360, 390, 760]) {
      await t.emulate({ size: [width, 780], scale: 2 });
      await t.sleep(200);
      const { page, out } = await evaluate(OVERFLOW);
      check(`the page fits ${width} pixels`, page === 0 && out.length === 0, `${page} ${out.join(", ")}`);
      const tops = await evaluate(`[...document.querySelectorAll(".map")].map((m) => Math.round(m.getBoundingClientRect().top))`);
      check(`the maps are side by side at ${width} pixels`, tops[0] === tops[1], tops.join(" "));
    }
    check("the maps are drawn anew for the size of the screen", (await evaluate(BRIGHT("hand"))) > 2);
  },
);
