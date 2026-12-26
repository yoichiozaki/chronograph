// Browser check of the built Constellation page. No scripts/verify.py profile runs it; the Pages
// workflow does, before deploying (see docs/verification.md). It has no dependencies: browser.mjs
// serves the site locally and drives a Chromium-family browser.
//   node tests/site/constellation_browser.mjs [build/site]
//
// The browser is found through CHROME_PATH or the usual install locations; without one the check
// is skipped (exit 0), unless CHRONOGRAPH_REQUIRE_BROWSER=1. The checks cover the network running
// live in the worker, the globe being drawn, the three ways to keep a route table, the storm on its
// branch, rewinding, keyboard and small screens, reduced motion, a machine without a graphics card
// and a browser without WebGL.
// tests/site/constellation.mjs checks the results themselves, against independent computations.

import { browserChecks } from "./browser.mjs";
import { OVERFLOW } from "./overflow.mjs";

const PAGE = "demo/constellation/index.html";
const text = (id) => `document.getElementById("${id}").textContent`;
const count = (id) => `Number(${text(id)}.replaceAll(",", ""))`;
const click = (selector) => `document.querySelector('${selector}').click()`;
const RUNNING = `document.getElementById("app")?.dataset.state === "running"`;
/** The picture on the globe as pixels, taken in a frame in which it was drawn: without a graphics
 * card that is not every frame, and in the others the canvas is empty. */
const PICTURE = `new Promise((done) => {
  const take = (left) => requestAnimationFrame(() => {
    const to = Object.assign(document.createElement("canvas"), { width: 200, height: 140 }).getContext("2d");
    to.drawImage(document.getElementById("globe"), 0, 0, 200, 140);
    const picture = [...to.getImageData(0, 0, 200, 140).data].filter((_, i) => i % 4 !== 3);
    if (left && !picture.some((x) => x)) take(left - 1);
    else done(picture);
  });
  take(120);
})`;

await browserChecks(
  {
    name: "constellation",
    site: process.argv[2] ?? "build/site",
    needs: [PAGE, "playground/chronograph.wasm", "docs/constellation.html"],
    size: [1440, 900],
    // CI machines have no graphics card: draw in software.
    flags: ["--enable-unsafe-swiftshader"],
  },
  async (t) => {
    const { evaluate, until, check } = t;
    const number = (id) => evaluate(count(id));
    /** A value once it has stopped changing, or the last one after ten seconds. */
    const settled = async (what) => {
      let last = await evaluate(what);
      for (let i = 0; i < 25; i++) {
        await t.sleep(400);
        const now = await evaluate(what);
        if (now === last) break;
        last = now;
      }
      return last;
    };
    await t.emulate({ size: [1440, 900] });
    const listened = await t.before(`addEventListener("DOMContentLoaded", () => {
      const line = document.getElementById("checked");
      window.checked = [];
      new MutationObserver(() => window.checked.push(line.textContent)).observe(line, { childList: true });
    });`);
    await t.open(PAGE);
    await until(RUNNING, "the engine");
    await until(`${count("versions")} > 60000`, "sixty thousand versions", 120000);
    await until(`/^Compared [1-9]/.test(${text("checked")})`, "comparisons with fresh computations");
    await listened();
    const [one, two] = await evaluate(`window.checked`);
    check("the first comparison is one, the next ones are counted", one === "Compared once with a fresh computation: no difference." && /^Compared [2-9]\d* times with a fresh computation: no difference\.$/.test(two), `${one} ${two}`);
    const [rate, each, scratch] = [await number("rate"), parseFloat(await evaluate(text("per-version"))), parseFloat((await evaluate(text("from-scratch"))).replace(",", ""))];
    t.note(`${rate} versions per second, ${each} µs per version, ${scratch} µs from scratch, ${await evaluate(text("pace"))}`);
    check("it starts by itself and commits thousands of versions per second", rate > 2000, `${rate}`);
    check("a version costs a small part of a computation from scratch", each * 8 < scratch, `${each} µs against ${scratch} µs`);
    check("no latency ever differs from a fresh computation", (await evaluate(text("checked"))).endsWith("no difference."));

    // The picture: something is there, it glows, and it moves.
    const first = await evaluate(PICTURE);
    await t.sleep(700);
    const second = await evaluate(PICTURE);
    const lit = first.filter((x) => x > 60).length;
    const moved = first.filter((x, i) => Math.abs(x - second[i]) > 12).length;
    check("the globe is drawn and moves", (await evaluate(text("notice"))) === "" && lit > 3000 && moved > 1500, `${lit} bright, ${moved} changed`);
    const labels = `[...document.querySelectorAll("#labels span")].filter((e) => e.style.visibility === "visible").map((e) => e.textContent)`;
    const shown = await evaluate(labels);
    check("cities carry their latency", shown[0] === "Tokyo" && shown.some((x) => /^London[\d.]+ ms$/.test(x)) && shown.length >= 4, shown.join(", "));
    const row = (n) => evaluate(`[...document.querySelectorAll("#routes tr")][${n}].innerText.split(/\\s*\\t\\s*/)`);
    const [name, latency, fibre, hops] = await row(0);
    check("the table lists the routes", name === "London" && parseFloat(latency) > 32 && parseFloat(latency) < 45 && fibre === "46.9 ms" && Number(hops) >= 5, `${name} ${latency} ${fibre} ${hops}`);

    // The two other ways to keep a table.
    await evaluate(click('input[value="recompute"]'));
    await until(`/^Just as exact/.test(${text("mode-note")}) && ${text("mode-note")}.includes("instead of")`, "the slow mode");
    await t.sleep(2500);
    const slow = await number("rate");
    check("computing every table anew slows the network down", slow > 0 && slow * 8 < rate, `${slow} against ${rate} per second`);
    await evaluate(click('input[value="refresh"]'));
    await until(`/[1-9]\\d* of 119 cities/.test(${text("mode-note")})`, "cities that an old table cuts off", 120000);
    check("a table refreshed every 15 seconds cuts cities off", true);
    await evaluate(click('input[value="follow"]'));
    await until(`/^Every change moves/.test(${text("mode-note")})`, "the first mode again");

    // Another source and another target.
    await evaluate(`(() => { const s = document.getElementById("source"); s.value = [...s.options].find((o) => o.text === "Cairo").value; s.dispatchEvent(new Event("change")); })()`);
    await until(`document.querySelector("[data-source]").textContent === "Cairo" && [...document.querySelectorAll("#routes tr")].every((r) => !r.innerText.startsWith("Cairo"))`, "routes from Cairo");
    await evaluate(`[...document.querySelectorAll("#routes button")].find((b) => b.textContent === "Mumbai").click()`);
    await until(`${text("strip-title")}.startsWith("Cairo to Mumbai")`, "the latency from Cairo to Mumbai");
    check("routes start from any city and lead to any", (await evaluate(`document.querySelector("#routes tr.selected").innerText`)).startsWith("Mumbai"));

    // Rewinding with the pointer.
    const box = await evaluate(`(() => { const b = document.getElementById("strip").getBoundingClientRect(); return [b.left, b.top, b.width, b.height]; })()`);
    const newest = Number(await evaluate(`document.getElementById("strip").getAttribute("aria-valuemax")`));
    await t.mouse("mousePressed", box[0] + box[2] * 0.9, box[1] + 40);
    await t.mouse("mouseMoved", box[0] + box[2] * 0.93, box[1] + 40);
    await t.mouse("mouseReleased", box[0] + box[2] * 0.93, box[1] + 40);
    await until(`/opened in ([\\d.]+ ms|less than a millisecond)/.test(${text("strip-title")})`, "a version of the past");
    const past = await settled(text("clock"));
    const at = Number(await evaluate(`document.getElementById("strip").getAttribute("aria-valuenow")`));
    check("dragging the timeline opens an older version and pauses", past === (await evaluate(text("clock"))) && at < newest + 5 && (await evaluate(`${text("pace")} === "paused" && !document.getElementById("live").disabled`)), `${past}, ${at} of ${newest}`);
    t.note(await evaluate(text("strip-title")));

    // A storm from there, on a branch, while the network as it is stays what it was.
    await evaluate(click("#storm"));
    await until(`!document.getElementById("branch-row").hidden && Number(${text("branch-note")}.split(" of ")[0].replace(",", "")) > 1500`, "1,500 lost satellites", 120000);
    const note = await evaluate(text("branch-note"));
    check("a storm takes out satellites on a branch", /cities are [\d.]+ ms further away/.test(note), note);
    // Both lines at the same moment: without the losses no city is further away, and some are closer.
    await evaluate(click("#play"));
    await until(`${text("pace")} === "paused"`, "the pause");
    const latencies = `JSON.stringify([...document.querySelectorAll("#routes tr")].map((r) => r.children[1].textContent))`;
    const stormy = JSON.parse(await settled(latencies));
    await evaluate(click('[data-line="0"]'));
    await until(`document.getElementById("app").dataset.shown === "0"`, "the network as it is");
    const calm = JSON.parse(await settled(latencies));
    const away = (latency) => (latency === "cut off" ? Infinity : parseFloat(latency));
    check("the network as it is goes on beside it", calm.length === 7 && calm.every((latency, i) => away(latency) <= away(stormy[i])) && calm.some((latency, i) => away(latency) < away(stormy[i])), `${calm} beside ${stormy}`);
    await evaluate(click("#play"));
    check("both lines are compared with fresh computations", (await evaluate(text("checked"))).endsWith("no difference."), await evaluate(text("checked")));
    await t.audit("every control has a name, no ID twice");
    await evaluate(click("#discard"));
    await until(`document.getElementById("branch-row").hidden`, "the end of the branch");
    await evaluate(click("#first-hop"));
    await until(`${text("branch-note")}.startsWith("1 of 4,408 satellites is gone.")`, "a lost satellite");
    check("a single satellite can be taken out", true);

    // The keyboard: the timeline, the globe.
    await evaluate(`document.getElementById("strip").focus()`);
    await t.key("Home");
    await until(`${text("pace")} === "paused" && !document.getElementById("live").disabled`, "the oldest version");
    const oldest = Number(await evaluate(`document.getElementById("strip").getAttribute("aria-valuenow")`));
    await t.key("PageUp");
    await until(`Number(document.getElementById("strip").getAttribute("aria-valuenow")) >= ${oldest + 14}`, "fifteen seconds later");
    await t.key("End");
    await until(`document.getElementById("live").disabled`, "the newest version");
    await t.key("Enter");
    await until(`${text("pace")} !== "paused"`, "the clock");
    await t.key("Enter");
    await until(`${text("pace")} === "paused"`, "the pause");
    await evaluate(`document.getElementById("globe").focus()`);
    const still = await evaluate(PICTURE);
    for (let i = 0; i < 4; i++) await t.key("ArrowLeft");
    await t.sleep(300);
    const turned = await evaluate(PICTURE);
    check("the keyboard moves through time and turns the globe", still.filter((x, i) => Math.abs(x - turned[i]) > 12).length > 2000);

    // A phone.
    const pulse = `(() => { const b = document.getElementById("pulse").getBoundingClientRect(); return b.height > 0 && b.bottom + scrollY < innerHeight / 2 && ${text("pulse")} === ${text("rate")}; })()`;
    const beside = await evaluate(pulse);
    await t.emulate({ size: [360, 780], scale: 2 });
    await t.sleep(400);
    check("a small screen shows the counter at once, a large one only in the panel", !beside && (await evaluate(pulse)));
    const wide = [];
    for (const width of [320, 360, 390]) {
      await t.emulate({ size: [width, 780], scale: 2 });
      await t.sleep(200);
      const { page, out } = await evaluate(OVERFLOW);
      if (page > 0 || out.length) wide.push(`at ${width}: ${page} pixels, ${out.join(", ")}`);
    }
    check("nothing sticks out on a small screen", wide.length === 0, wide.join("; "));
    await t.audit("and everything still has a name there");

    // Reduced motion: nothing moves until somebody presses play.
    await t.emulate({ size: [1200, 800], features: { "prefers-reduced-motion": "reduce" } });
    await t.open(PAGE);
    await until(RUNNING, "the engine");
    await until(`document.querySelectorAll("#routes tr").length === 8`, "the first version");
    await t.sleep(800);
    check("with reduced motion it waits", (await evaluate(text("clock"))) === "0:00.0" && (await evaluate(text("notice"))) === "Press play to set it in motion.");
    await evaluate(click("#play"));
    await until(`${text("clock")} !== "0:00.0" && ${text("notice")} === ""`, "the start");
    check("and starts when asked", true);

    // Single versions. The orbits are the same every time: the changes that make the versions 18,238
    // to 18,240 share a microsecond, so no moment stands for the first two.
    await until(`${count("versions")} > 20000`, "twenty thousand versions", 120000);
    check("while it runs, it says how to get to a single version", (await evaluate(text("change"))) === "Pause to go from one version to the next.");
    await evaluate(click("#play"));
    await until(`${text("pace")} === "paused" && ${text("change")} !== "Pause to go from one version to the next."`, "the pause");
    const display = () => evaluate(`({ version: document.getElementById("version").value, change: ${text("change")}, title: ${text("strip-title")}, clock: ${text("clock")}, focus: document.activeElement.id, said: ${text("say")} })`);
    const shows = async (version, change, label) => {
      await until(`document.getElementById("version").value === "${version}" && ${text("change")}.endsWith(${JSON.stringify(change)})`, label).catch(async () => t.note(JSON.stringify(await display())));
      return display();
    };
    await evaluate(`(() => { const f = document.getElementById("version"); f.focus(); f.select(); })()`);
    await t.text("18239");
    await t.key("Enter");
    const typed = await shows(18239, "2 of 3 in this microsecond", "version 18,239");
    check("a number opens the version it names", typed.version === "18239" && typed.change === "S1-65-16 – S1-66-16: 3.12 → 3.14 ms at 0:10.720694, 2 of 3 in this microsecond" && typed.title.includes("Version 18,239 was opened in ") && typed.clock === "0:10.7", JSON.stringify(typed));
    check("and what made it is read out", typed.said.startsWith("Version 18,239: S1-65-16"), typed.said);
    await t.key("ArrowUp");
    const raised = await shows(18240, "3 of 3 in this microsecond", "version 18,240");
    check("the field goes on from there", raised.version === "18240" && raised.focus === "version", JSON.stringify(raised));
    await evaluate(`document.getElementById("back").focus()`);
    await t.key(" ");
    await shows(18239, "2 of 3 in this microsecond", "one version back");
    await t.key(" ");
    const stepped = await shows(18238, "1 of 3 in this microsecond", "two versions back");
    check("a button goes from version to version, within a microsecond too", stepped.version === "18238" && stepped.clock === "0:10.7" && stepped.focus === "back", JSON.stringify(stepped));
    await evaluate(`document.getElementById("strip").focus()`);
    await t.text("..");
    await shows(18240, "3 of 3 in this microsecond", "two versions on");
    await t.text(",");
    const again = await shows(18239, "2 of 3 in this microsecond", "one version back by its key");
    const spoken = await evaluate(`document.getElementById("strip").getAttribute("aria-valuetext")`);
    check("so do the keys , and . on the timeline", again.version === "18239" && spoken === "0:10, version 18,239", `${JSON.stringify(again)} ${spoken}`);
    const middle = await evaluate(`(() => { const b = document.getElementById("cells").getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()`);
    for (const type of ["mousePressed", "mouseReleased"]) await t.mouse(type, middle[0] + 40, middle[1]);
    await until(`document.getElementById("version").value === "18243"`, "the fourth cell to the right");
    check("a click opens the version of a cell", true);
    // A branch from the middle of a microsecond goes on from that very version.
    await evaluate(`(() => { const f = document.getElementById("version"); f.value = "18239"; f.dispatchEvent(new Event("change")); })()`);
    await shows(18239, "2 of 3 in this microsecond", "version 18,239 again");
    await evaluate(click("#first-hop"));
    await until(`${text("branch-note")}.startsWith("1 of 4,408 satellites is gone.")`, "a lost satellite");
    await evaluate(click("#play"));
    await until(`${text("pace")} === "paused"`, "the pause");
    await evaluate(`(() => { const f = document.getElementById("version"); f.value = "18241"; f.dispatchEvent(new Event("change")); })()`);
    const lost = await shows(18241, "at 0:10.720695", "the lost satellite");
    check("a branch starts from a single version", /^S\d-\d+-\d+ fails with \d+ links at 0:10\.720695$/.test(lost.change), JSON.stringify(lost));
    // At the ends the buttons do nothing, and keep the focus.
    await evaluate(click("#discard"));
    await evaluate(`(() => { const f = document.getElementById("version"); f.value = "-7"; f.dispatchEvent(new Event("change")); document.getElementById("back").focus(); })()`);
    await shows(0, "The launch", "the launch");
    await t.key(" ");
    await t.sleep(200);
    const launch = await display();
    check("the first version is the launch", launch.version === "0" && launch.change === "The launch" && launch.clock === "0:00.0" && launch.focus === "back" && (await evaluate(`document.getElementById("back").getAttribute("aria-disabled")`)) === "true", JSON.stringify(launch));
    await evaluate(`document.getElementById("live").focus()`);
    await t.key("Enter");
    await until(`document.getElementById("live").disabled && ${text("pace")} !== "paused"`, "the newest version");
    check("back to the newest one, the focus goes on to the button that pauses", (await display()).focus === "play", (await display()).focus);

    // An old table is worth the same whether one watches it or goes back to it: nobody is cut off when
    // it is new, and the counter agrees with the routes.
    await t.open(PAGE);
    await until(RUNNING, "the engine");
    await until(`document.querySelectorAll("#routes tr").length === 8`, "the first version");
    await evaluate(click('input[value="refresh"]'));
    await evaluate(`(() => { const s = document.getElementById("speed"); s.value = "10"; s.dispatchEvent(new Event("change")); })()`);
    const outage = () => evaluate(`({ note: ${text("mode-note")}, routes: [...document.querySelectorAll("#routes tr")].map((r) => r.children[1].textContent).join(), clock: ${text("clock")}, title: ${text("strip-title")} })`);
    await until(`${text("mode-note")}.includes(" 0 of 119 cities ")`, "the old table");
    const launched = await outage();
    await evaluate(click("#play"));
    await until(`/[1-9]\\d of 119 cities are cut off now, [1-9]/.test(${text("mode-note")}) && /cut off/.test(document.getElementById("routes").textContent)`, "cities that the old table cuts off", 120000);
    await evaluate(click("#play"));
    await until(`${text("pace")} === "paused"`, "the pause");
    await t.sleep(300);
    const paused = await outage();
    await evaluate(`document.getElementById("strip").focus()`);
    await t.key("Home");
    await until(`${text("clock")} === "0:00.0"`, "the launch");
    await t.sleep(300);
    const home = await outage();
    check("going back to the start, nobody is cut off by the table", home.note.endsWith("0 of 119 cities were cut off at this moment, 0% on average until then.") && home.routes === launched.routes && !home.routes.includes("cut off"), JSON.stringify([launched, home]));
    // The first link to go cuts off one city, in version 690.
    await evaluate(`(() => { const f = document.getElementById("version"); f.value = "690"; f.dispatchEvent(new Event("change")); })()`);
    await until(`${text("mode-note")}.includes(" 1 of 119 ")`, "version 690").catch(() => {});
    const single = await outage();
    check("one city is cut off, not more", single.note.endsWith("1 of 119 cities was cut off at this moment, 0% on average until then."), JSON.stringify(single));
    await evaluate(`document.getElementById("strip").focus()`);
    await t.key("End");
    await until(`document.getElementById("live").disabled`, "the newest version");
    await t.sleep(300);
    const end = await outage();
    check("and at the end it is as it was", JSON.stringify(end) === JSON.stringify(paused) && paused.routes.includes("cut off"), JSON.stringify([paused, end]));
    // The mode chosen afterwards tells the same story about the past.
    await evaluate(click('input[value="follow"]'));
    await until(`/^Every change moves/.test(${text("mode-note")})`, "the exact table");
    const exact = await outage();
    await evaluate(click('input[value="refresh"]'));
    await until(`/^Until the next refresh/.test(${text("mode-note")})`, "the old table again");
    await t.sleep(300);
    check("switched off and on again, too, and the exact routes are there in between", !exact.routes.includes("cut off") && JSON.stringify(await outage()) === JSON.stringify(paused), JSON.stringify([exact, await outage()]));

    // Without a graphics card the processor draws; here every picture takes 25 ms more.
    const pixels = `(() => { const c = document.getElementById("globe"); return c.width * c.height; })()`;
    let undo = await t.before(`
      const get = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (kind, options) {
        return options?.failIfMajorPerformanceCaveat ? null : get.call(this, kind, options);
      };
      const { viewport, readPixels } = WebGL2RenderingContext.prototype;
      let start = 0;
      window.drawing = 0;
      WebGL2RenderingContext.prototype.viewport = function (...of) {
        start = performance.now();
        return viewport.apply(this, of);
      };
      WebGL2RenderingContext.prototype.readPixels = function (...of) {
        readPixels.apply(this, of);
        const done = performance.now();
        while (performance.now() < done + 25);
        window.drawing += performance.now() - start;
      };`);
    await t.emulate({ size: [1440, 900] });
    await t.open(PAGE);
    await until(`${count("versions")} > 20000`, "versions without a graphics card", 120000);
    const share = await evaluate(`(async () => {
      const [from, drawn] = [performance.now(), window.drawing];
      await new Promise((done) => setTimeout(done, 3000));
      return (window.drawing - drawn) / (performance.now() - from);
    })()`);
    const bright = (await evaluate(PICTURE)).filter((x) => x > 60).length;
    check("without a graphics card, drawing leaves the processor to the network", share > 0 && share < 0.4 && (await evaluate(pixels)) < 360_000 && bright > 3000, `${Math.round(100 * share)}% of the time, ${await evaluate(pixels)} pixels, ${bright} bright`);
    await undo();

    // A browser that does not say so, but takes 70 ms for every picture.
    undo = await t.before(`
      const get = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (kind, options) {
        return get.call(this, kind, options && { ...options, failIfMajorPerformanceCaveat: false });
      };
      const next = window.requestAnimationFrame;
      window.requestAnimationFrame = (draw) => next((now) => {
        const start = performance.now();
        while (performance.now() < start + 70);
        draw(now);
      });`);
    await t.open(PAGE);
    await until(`${count("versions")} > 1000`, "versions beside slow pictures", 120000);
    const full = await evaluate(pixels);
    await until(`${pixels} < 360000`, "fewer pixels");
    check("nor does it need to be told: slow pictures show it", full > 600_000, `${full} pixels at first`);
    await undo();

    // Without WebGL the network runs all the same.
    await t.before(`const get = HTMLCanvasElement.prototype.getContext; HTMLCanvasElement.prototype.getContext = function (kind, ...rest) { return kind === "webgl2" ? null : get.call(this, kind, ...rest); };`);
    await t.emulate({ size: [1200, 800] });
    await t.open(PAGE);
    await until(RUNNING, "the engine");
    await until(`${count("versions")} > 5000`, "versions without a globe", 120000);
    check("without WebGL it says so and runs", (await evaluate(text("notice"))).startsWith("This browser offers no WebGL 2"));
  },
);