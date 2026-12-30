// Headless browser check of the Resilience Lab's playback on the built site (see browser.mjs).
//
//   node tests/site/resilience_lab_browser.mjs [site directory, default build/site] [report.json ...]
//
// It watches the first replay play by itself, then works the time axis with the keyboard, the mouse,
// a finger and the page's own buttons in every view that has one. What the map and the panel show is compared
// with the report. The playback logic has tests of its own (resilience_lab.mjs). Further reports, made with
// other parameters, are loaded in place of the site's: every view must have numbers for them, too.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { browserChecks } from "./browser.mjs";
import { OVERFLOW } from "./overflow.mjs";

const site = process.argv[2] ?? "build/site";
const page = { name: "lab", site, needs: ["demo/resilience/index.html", "demo/resilience/data.json"], size: [1440, 900] };
const PATH = "demo/resilience/index.html";

await browserChecks(page, async (t) => {
  const { evaluate, until, key, check } = t;
  const report = JSON.parse(readFileSync(join(site, "demo", "resilience", "data.json"), "utf8"));
  const column = Object.fromEntries(report.events.columns.map((name, i) => [name, i]));
  const byId = new Map(report.events.rows.map((row) => [row[column.id], row]));
  const fmt = (n) => Math.round(n).toLocaleString("en-US");
  const player = (what) => evaluate(`window.lab.player.${what}`);
  const text = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? ""`);
  const live = (name) => text(`[data-live="${name}"]`);
  const press = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
  /** A fingerprint of the canvas with the goods and hazards, and how many pixels it paints. */
  const canvas = () =>
    evaluate(`(() => {
      const c = document.getElementById("stage"), d = c.getContext("2d").getImageData(0, 0, c.width, c.height).data;
      let hash = 0, ink = 0;
      for (let i = 3; i < d.length; i += 4) if (d[i]) (ink += 1), (hash = (hash * 31 + i + d[i]) | 0);
      return { hash, ink };
    })()`);
  /** For every return period of the Annual view: the losses of the table, and those that the chart above it draws,
   * read from its lines and its axes. Each line is a step up at every loss, so the last one up to the period counts. */
  const returns = () =>
    evaluate(`(() => {
      const chart = document.querySelector('svg[aria-label^="Lost pallet-days against the return period"]');
      const number = (e) => parseFloat(e.textContent.replaceAll(",", ""));
      const scale = (anchor, name, shift) => {
        const ticks = [...chart.querySelectorAll(\`text[text-anchor="\${anchor}"]\`)].filter((e) => number(e) > 0);
        const [[x0, v0], [x1, v1]] = [ticks[0], ticks.at(-1)].map((e) => [e.getAttribute(name) - shift, Math.log10(number(e))]);
        return { place: (v) => x0 + ((Math.log10(v) - v0) / (v1 - v0)) * (x1 - x0), value: (x) => 10 ** (v0 + ((x - x0) / (x1 - x0)) * (v1 - v0)) };
      };
      const drawn = (line, period) => {
        let x = 0, loss = 0;
        for (const [, to, at] of line?.getAttribute("d").matchAll(/([MHV])([^MHV]+)/g) ?? []) {
          const [first, last] = [at.split(",").at(0), at.split(",").at(-1)].map(Number);
          if (to !== "V") x = first;
          if (to !== "H" && x <= scale("middle", "x", 0).place(period) + 1e-6) loss = Math.round(scale("end", "y", 3).value(last));
        }
        return loss;
      };
      const table = [...document.querySelectorAll("#panel table")].find((e) => e.querySelector("th").textContent === "Return period");
      return [...table.querySelectorAll("tbody tr")].map((row) => {
        const [period, ...told] = [...row.cells].map(number);
        return { period, told, drawn: [":not(.after)", ".after"].map((line) => drawn(chart?.querySelector("path.line" + line), period)) };
      });
    })()`);
  /** What is wrong with the maps of the quarters, forward and then backward. A lane is there, for the eye and for the
   * pointer, if its capacity history says so, or dashed if it goes in this quarter; a hub or depot is if one of its
   * lanes is. */
  const quarterMaps = async ({ geo, quarters }) => {
    const order = new Map(quarters.map((q, i) => [q.version_id, i])), wrong = [];
    const opened = (id) => quarters.findIndex((q) => q.changes?.rows.some(([kind, , v, before]) => kind === "supply" && v === id && before == null));
    await press("#tab-history");
    for (const at of [...quarters.keys(), ...[...quarters.keys()].reverse()]) {
      await evaluate(`window.lab.player.seek(window.lab.player.timeline.segments[${at}].start)`);
      const map = await evaluate(`(() => {
        const all = (selector) => [...document.querySelectorAll("#map " + selector)], seen = (e) => getComputedStyle(e).display !== "none";
        const sites = all("[data-site]").sort((a, b) => a.dataset.site - b.dataset.site);
        const look = (e) => (!seen(e) ? "hidden" : getComputedStyle(e).strokeDasharray === "none" ? "solid" : "dashed");
        return { lanes: all(".lane:not(.hit)").map(look), hits: all(".lane.hit").map(seen), sites: sites.map(seen), plants: sites.map((e) => e.classList.contains("plant")), goods: [...window.lab.player.timeline.steps[${at}].goods] };
      })()`);
      const ends = new Set();
      geo.lanes.forEach(({ u, v, history }, i) => {
        const last = history.filter(([version]) => order.get(version) <= at).at(-1), there = last?.[2] != null;
        if (there) ends.add(u).add(v);
        const look = there ? "solid" : order.get(last?.[0]) === at ? "dashed" : "hidden";
        if (map.lanes[i] !== look || map.hits[i] !== (look !== "hidden") || (map.goods[i] && look !== "solid")) wrong.push(`${quarters[at].label}: ${u}–${v} ${map.lanes[i]} ${map.hits[i]} ${map.goods[i]}`);
      });
      geo.sites.forEach(([id, kind], i) => {
        if ((kind !== "point" && map.sites[i] !== ends.has(id)) || map.plants[i] !== (id in geo.production && opened(id) <= at)) wrong.push(`${quarters[at].label}: ${id} ${map.sites[i]} ${map.plants[i]}`);
      });
    }
    return wrong;
  };
  /** The lines of the tooltip of something on the map, but for its name and the hint. */
  const tooltip = (selector) => evaluate(`(() => {
    const e = document.querySelector(${JSON.stringify(selector)}), { left, top, width, height } = e.getBoundingClientRect(), tip = document.getElementById("tooltip");
    e.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, clientX: left + width / 2, clientY: top + height / 2 }));
    return tip.hidden ? "" : tip.innerText.split("\\n").slice(1).filter((line) => line !== "click for history").join(" | ");
  })()`);
  const load = async (hash, options = {}) => {
    await t.emulate(options);
    await t.open(`${PATH}?${encodeURIComponent(hash)}-${t.requests.length}#${hash}`);
    await until("Boolean(window.lab)", "the report");
  };

  // The first replay plays by itself: goods move, the storm arrives, deliveries stop, repairs follow.
  await load("");
  const [typhoon] = report.replay.featured, storm = byId.get(typhoon);
  check("the lab opens on the replay of a typhoon", (await text("#panel h2")) === storm[column.label] && (await text("#tabs [aria-selected=true]")) === "Replay");
  const places = await evaluate(`[".map-wrap", "#transport", "#panel"].map((s) => { const e = document.querySelector(s), r = e.getBoundingClientRect(); return { left: Math.round(r.left), right: Math.round(r.right), top: Math.round(r.top), frame: getComputedStyle(e.parentElement).overflowY }; })`);
  check("the map is on the left, the playback and the panel beside it", places[0].right < places[1].left && places[0].top === places[1].top && places[1].left === places[2].left && places[1].top < places[2].top && places.every((p) => p.frame === "visible"), JSON.stringify(places));
  await until("window.lab.player.clock > 0.3", "the playback to start");
  const first = await canvas();
  await t.sleep(300);
  const second = await canvas();
  check("goods move over the map", first.ink > 500 && first.hash !== second.hash, JSON.stringify([first, second]));
  check("the button pauses while it plays", (await evaluate(`document.getElementById("play").getAttribute("aria-label")`)) === "Pause");
  await until(`document.querySelector("#caption span").textContent === ${JSON.stringify(storm[column.label])}`, "the strike");
  await until(`document.querySelectorAll("#map .lane.failed:not(.hit)").length > 0`, "a lane to break");
  check("the network still delivers while the storm is on its way", (await live("now.unserved")) === "0");
  await until(`window.lab.player.clock > window.lab.player.timeline.segments[2].start`, "the end of the strike");
  check("the strike costs what the report says", (await live("now.unserved")) === fmt(storm[column.unserved]) && (await live("plan.unserved")) === fmt(storm[column.unserved_after]), await live("now.unserved"));
  check("regions that go short are marked", (await evaluate(`document.querySelectorAll("#map .tag").length`)) > 0);

  // Pausing stops everything; playing goes on from there.
  await press("#play");
  const held = [await player("clock"), (await canvas()).hash];
  await t.sleep(400);
  check("pausing stops time, goods and hazards", JSON.stringify(held) === JSON.stringify([await player("clock"), (await canvas()).hash]) && !(await player("playing")));
  await evaluate(`(() => { const s = document.getElementById("speed"); s.value = "4"; s.dispatchEvent(new Event("change")); })()`);
  await press("#play");
  await until("!window.lab.player.playing", "the end of the replay", 20000);
  check("the replay ends with everything repaired", (await live("now.damage")) === "0 · 0 · 0" && (await live("now.unserved")) === "0" && (await live("now.lost")) === fmt(storm[column.lost]) && (await live("plan.lost")) === fmt(storm[column.lost_after]), await live("now.lost"));
  check("it offers to play again", (await evaluate(`document.getElementById("play").getAttribute("aria-label")`)) === "Play again");

  // The time axis from the keyboard.
  await evaluate(`document.getElementById("strip").focus()`);
  await key("Home");
  check("Home goes to the start", (await player("clock")) === 0 && (await text("#clock")) === "Before");
  const clocks = [0];
  for (let i = 0; i < 3; i++) {
    await key("ArrowRight");
    clocks.push(await player("clock"));
  }
  check("ArrowRight steps from change to change", clocks.every((c, i) => !i || c > clocks[i - 1]), String(clocks));
  const spoken = await evaluate(`document.getElementById("strip").getAttribute("aria-valuetext")`);
  check("the axis says where it is and what happened", spoken.startsWith(await text("#clock")) && spoken.includes(await text("#caption span")) && (await text("#say")) === spoken, spoken);
  await key("ArrowLeft");
  check("ArrowLeft steps back", (await player("clock")) === clocks[2]);
  await key("End");
  check("End goes to the last repair", (await evaluate(`Number(document.getElementById("strip").getAttribute("aria-valuenow"))`)) === 100);
  await key(" ");
  check("Space plays again from the start", (await player("playing")) && (await player("clock")) < 5);

  // Dragging the playhead: time follows the pointer and goes on when it is let go.
  const box = await evaluate(`(() => { const r = document.getElementById("strip").getBoundingClientRect(); return { x: r.x, y: r.y + r.height / 2, w: r.width }; })()`);
  await t.mouse("mousePressed", box.x + box.w * 0.3, box.y, { buttons: 1 });
  await t.mouse("mouseMoved", box.x + box.w * 0.5, box.y, { buttons: 1 });
  const dragged = (await player("clock")) / (await player("timeline.seconds"));
  check("the playhead follows the pointer", Math.abs(dragged - 0.5) < 0.02 && !(await player("playing")), String(dragged));
  await t.mouse("mouseReleased", box.x + box.w * 0.5, box.y);
  check("playback goes on after a drag", await player("playing"));

  // The same storm on the network with the plan.
  await evaluate(`document.querySelector('[data-chapter="0"]').click(); document.getElementById("play").click()`);
  await press(`[data-network="plan"]`);
  const plan = await evaluate(`({
    built: document.querySelectorAll("#map .lane.built:not(.hit)").length,
    saved: [...document.querySelectorAll("#map .tag.saved")].map((e) => e.textContent),
    short: document.querySelectorAll("#map .tag:not(.saved)").length,
    shown: document.querySelector("[data-column].shown").dataset.column,
    chapter: document.querySelector('[data-chapter="0"]').textContent,
  })`);
  const relieved = storm[column.unserved_after] === 0; // as on every platform tried so far
  const effect = relieved ? plan.saved.length > 0 && plan.short === 0 && /Every delivery still arrives/.test(plan.chapter) : plan.short > 0;
  check("the plan's network shows what it saves", plan.built > 0 && plan.shown === "plan" && effect, JSON.stringify(plan));

  // Another disaster, then a whole year.
  await press(`[data-scenario="earthquake"]`);
  await t.sleep(900);
  const zoomed = await evaluate(`document.getElementById("map").viewBox.baseVal.width`);
  await press(`[data-scenario="disaster"]`);
  await t.sleep(900);
  check("the map closes in on an earthquake and back out for a year", zoomed < 0.7 * (await evaluate(`document.getElementById("map").viewBox.baseVal.width`)), String(zoomed));
  const year = report.replay.years.find((y) => y.id === "disaster");
  check("a year lists its events", (await evaluate(`document.querySelectorAll("#chapters li").length`)) === new Set(year.events.map((e) => e[0])).size);
  // Read in the step that clicks: the year plays on, and at this speed the day is over after 24 ms.
  const worst = await evaluate(`(() => {
    const list = [...document.querySelectorAll("#chapters .pair")].map((p) => Number(p.title.match(/[\\d,]+/)[0].replace(/,/g, "")));
    const i = list.indexOf(Math.max(...list)), entry = document.querySelector('[data-chapter="' + i + '"]');
    entry.click();
    const text = (selector) => document.querySelector(selector).textContent;
    const marked = [...document.querySelectorAll("#chapters li")].findIndex((li) => li.classList.contains("current"));
    return { i, marked, value: list[i], unserved: text('[data-live="now.unserved"]'), date: entry.querySelector("b").textContent, clock: text("#clock") };
  })()`);
  check("a click on an event goes to its day", worst.clock === worst.date && worst.unserved === fmt(worst.value), JSON.stringify(worst));
  check("the list marks the event", worst.marked === worst.i, JSON.stringify(worst));
  await evaluate(`window.lab.player.seek(1e9)`);
  check("the year loses what the report says", (await live("now.lost")) === fmt(year.lost[0]) && (await live("plan.lost")) === fmt(year.lost[1]));
  // While the next event strikes, the losses of the ones before stand still; they do not go back.
  const lostBy = (rows, day) => rows.reduce((sum, [from, unserved], i) => sum + unserved * Math.max(0, Math.min(day, rows[i + 1]?.[0] ?? day) - from), 0);
  const moved = [];
  for (const y of report.replay.years) {
    await press(`[data-scenario="${y.id}"]`);
    const shown = await evaluate(`(() => {
      const { player } = window.lab, lost = (clock) => (player.seek(clock), ["now", "plan"].map((n) => document.querySelector('[data-live="' + n + '.lost"]').textContent).join(" "));
      return player.timeline.segments.filter((s) => s.type === "strike").map((s) => [s.start, s.start + s.seconds / 2, s.start + s.seconds].map(lost));
    })()`);
    [...new Set(y.events.map((e) => e[0]))].forEach((day, i) => {
      const lost = [y.now, y.plan].map((rows) => fmt(lostBy(rows, day))).join(" ");
      if (shown[i].some((x) => x !== lost)) moved.push(`${y.id}, day ${day}: ${shown[i].join(", then ")} instead of ${lost}`);
    });
  }
  check("what is lost so far stands still while an event strikes", moved.length === 0, moved.join("; "));

  // Any event can be replayed, with or without computed goods.
  const local = report.events.rows.find((row) => !report.replay.events[row[column.id]] && row[column.failed].length > 1 && row[column.isolated] > 0);
  await load(`events/${local[column.id]}`);
  check("a link opens and plays an event", (await text("#event-detail h2")).includes(local[column.label]) && (await player("timeline.id")) === local[column.id]);
  await evaluate(`window.lab.player.pause(); window.lab.player.seek(window.lab.player.timeline.segments[2].start)`);
  check("without computed goods none are drawn", (await canvas()).ink === 0 && /goods were computed for/.test(await text("#event-detail")));
  check("its damage is", (await evaluate(`document.querySelectorAll("#map .lane.failed:not(.hit)").length`)) === local[column.failed].length);
  // Its marks look as the legend says: a sea route that is slowed, and a lane that the plan has built and that is cut.
  const planFailed = report.replay.course_columns.indexOf("plan_failed"), marks = [];
  const slowed = report.events.rows.find((row) => row[column.degraded].some((i) => report.geo.lanes[i].kind === "sea"));
  const severed = report.events.rows.find((_, i) => report.replay.courses[i][planFailed].length);
  for (const [row, network] of [[slowed, "now"], [severed, "plan"]]) {
    await load(`events/${row[column.id]}`);
    await press(`[data-network="${network}"]`);
    await evaluate(`window.lab.player.pause(); window.lab.player.seek(window.lab.player.timeline.segments[2].start)`);
    marks.push(await evaluate(`(() => {
      const colors = new Map([...document.querySelectorAll("#legend span")].map((e) => [e.textContent, getComputedStyle(e.firstChild).color]));
      const { failed, degraded } = window.lab.player.timeline.tracks["${network}"][0], lanes = document.querySelectorAll("#map .lane:not(.hit)");
      const looks = (list) => [...list].map((i) => getComputedStyle(lanes[i])).map((s) => [s.stroke, s.strokeDasharray === "none" ? "solid" : "dashed"].join(" "));
      return { count: failed.size + degraded.size, odd: [...looks(failed).filter((x) => x !== colors.get("lane cut") + " solid"), ...looks(degraded).filter((x) => x !== colors.get("slowed") + " dashed")] };
    })()`));
  }
  check("damaged lanes look as in the legend, on the sea and in the plan, too", marks.every((x) => x.count > 0 && !x.odd.length), JSON.stringify(marks));
  await press(`[data-event="${typhoon}"]`);
  await until(`window.lab.player.playing && window.lab.player.timeline.id === ${typhoon}`, "the chosen event to play");
  check("choosing an event plays it", (await evaluate(`location.hash`)) === `#events/${typhoon}`);
  // They are those of the worst events of all and of every hazard. So a severe event can be without them
  // while a milder one has them, and the page says why.
  const ranked = report.events.rows.filter((row) => row[column.unserved]).sort((a, b) => b[column.unserved] - a[column.unserved] || a[column.id] - b[column.id]);
  const routed = Object.keys(report.replay.events).length;
  const severe = ranked.slice(0, routed).find((row) => !report.replay.events[row[column.id]]);
  const milder = ranked.slice(routed).find((row) => report.replay.events[row[column.id]]);
  const notes = [];
  for (const row of [severe, milder]) {
    await load(`events/${row[column.id]}`);
    notes.push((await text("#event-detail p")).replace(/\s+/g, " "));
  }
  const { top_events: top, replay_per_kind: each } = report.meta.params;
  check("an event without goods says which events have them", notes[0].includes(`the goods were computed for ${routed} events only: those with a loss among the ${top} worst of all and the ${each} worst of each hazard`) && !notes[1].includes("goods"), JSON.stringify(notes));

  // The list of events is one stop for Tab; within it the arrow keys move, and the focus, the
  // selection, the details and the address stay together.
  await load("events");
  const events = () => evaluate(`(() => {
    const list = document.getElementById("event-list"), rows = [...list.children], at = document.activeElement;
    const selected = rows.filter((r) => r.getAttribute("aria-selected") === "true");
    const [frame, row] = [list, selected[0]].map((e) => e?.getBoundingClientRect());
    return {
      count: rows.length, stops: rows.filter((r) => r.tabIndex === 0).length, index: rows.indexOf(selected[0]), selected: selected.length,
      focused: rows.indexOf(at), on: at.id || at.dataset.kind || at.tagName, detail: document.querySelector("#event-detail .muted")?.textContent.match(/#(\\d+)/)?.[1], id: selected[0]?.dataset.event,
      hash: location.hash, listed: Number(document.getElementById("event-count")?.textContent.replace(",", "")), visible: Boolean(row) && row.top >= frame.top - 1 && row.bottom <= frame.bottom + 1,
    };
  })()`);
  const together = (s, index = s.index) => s.selected === 1 && s.stops === 1 && s.index === index && s.focused === index && s.detail === s.id && s.hash === `#events/${s.id}`;
  const all = report.events.rows.length;
  await evaluate(`document.getElementById("loss-only").focus()`);
  await key("Tab");
  const entered = await events();
  check("Tab enters the list at the selected event", entered.count === all && together(entered, 0), JSON.stringify(entered));
  await key("Tab");
  const left = await events();
  check("and leaves it with the next step", left.focused === -1 && left.on === "zoom-event", JSON.stringify(left));
  await evaluate(`document.querySelector("#event-list [tabindex='0']").focus()`);
  const path = [];
  for (const [name, index] of [["ArrowDown", 1], ["ArrowDown", 2], ["ArrowUp", 1], ["End", all - 1], ["ArrowDown", all - 1], ["PageUp", all - 11], ["Home", 0], ["ArrowUp", 0], ["PageDown", 10]]) {
    await key(name);
    const s = await events();
    path.push([name, together(s, index) && s.visible, s.index, s.focused, s.detail === s.id, s.visible]);
  }
  check("the keys move focus, selection and details together", path.every(([, ok]) => ok), JSON.stringify(path));
  const chosen = (await events()).id;
  await evaluate(`window.lab.player.pause(); window.lab.player.seek(1)`);
  await press("#loss-only");
  const losing = await events();
  check("a filter that keeps the event leaves its replay alone", losing.listed < all && losing.count === losing.listed && losing.stops === 1 && losing.id === chosen && losing.visible && (await player("clock")) === 1, JSON.stringify(losing));

  // Filters stay where they are, and so does the focus.
  await evaluate(`document.querySelector("#panel button[data-kind=typhoon]").focus()`);
  await key(" ");
  const typhoons = await events();
  const kinds = await evaluate(`[...document.querySelectorAll("#panel [data-kind]")].filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.dataset.kind)`);
  const some = report.events.rows.filter((r) => r[column.kind] === "typhoon" && r[column.unserved] > 0).length;
  check("a filter keeps the focus while the list changes", typhoons.on === "typhoon" && kinds.join() === "typhoon" && typhoons.count === some && typhoons.listed === some && typhoons.stops === 1, JSON.stringify([typhoons, kinds, some]));
  await evaluate(`(() => { const s = document.getElementById("sort"); s.focus(); s.value = "id"; s.dispatchEvent(new Event("change")); })()`);
  const sorted = await evaluate(`[...document.getElementById("event-list").children].map((r) => Number(r.dataset.event))`);
  check("so does the order", (await events()).on === "sort" && sorted.length === some && sorted.every((id, i) => !i || id > sorted[i - 1]), String(sorted.slice(0, 5)));
  // The box of a lane gives the focus back to the link that opened it.
  await press(`[data-kind="all"]`);
  await press(`[data-event="${typhoon}"]`);
  await evaluate(`document.querySelector("#event-detail a[data-lane]").focus()`);
  await key("Enter");
  const link = await evaluate(`document.activeElement.dataset.lane`);
  await evaluate(`document.getElementById("lane-close").focus()`);
  await key(" ");
  check("closing a lane's box goes back to its link", Boolean(link) && (await evaluate(`document.activeElement.dataset.lane`)) === link && (await evaluate(`document.getElementById("lane-box").hidden`)), String(link));
  // A link from one view to another leads to that view.
  await press("#tab-replay");
  await evaluate(`document.querySelector('#panel a[href="#plan"]').focus()`);
  await key("Enter");
  await until(`document.querySelector("#tabs [aria-selected=true]").dataset.tab === "plan"`, "the plan");
  check("a link to another view leads to its heading", (await evaluate(`document.activeElement === document.querySelector("#panel h2")`)) && (await text("#panel h2")).startsWith("Where should"), await text("#panel h2"));
  // What a click on a row does, the keyboard does with the link or button in it.
  const mute = [];
  for (const tab of ["replay", "events", "risk", "annual", "history", "plan", "families", "engine"]) {
    await press(`#tab-${tab}`);
    const rows = await evaluate(`[...document.querySelectorAll("#panel tr.clickable")].map((r) => Boolean(r.querySelector("a[href], button")))`);
    if (!rows.every(Boolean)) mute.push(`${rows.filter((r) => !r).length} of ${rows.length} in ${tab}`);
    if (["risk", "plan", "families"].includes(tab) && !rows.length) mute.push(`none in ${tab}`);
  }
  check("every row that can be clicked has a control", mute.length === 0, mute.join(", "));
  await press("#tab-risk");
  await evaluate(`document.querySelector("#panel tr.clickable a").focus()`);
  const lane = await evaluate(`document.activeElement.dataset.lane`);
  await key("Enter");
  check("a lane of the table opens its box", !(await evaluate(`document.getElementById("lane-box").hidden`)) && (await text("#lane-box h3")).startsWith(await text(`#panel tr[data-lane="${lane}"] a`)), await text("#lane-box h3"));
  await evaluate(`document.getElementById("lane-close").focus()`);
  await key("Enter");
  check("and has the focus again afterwards", (await evaluate(`document.activeElement.dataset.lane`)) === lane);
  await press("#tab-plan");
  const project = await evaluate(`(() => { const b = document.querySelector("#panel tr.clickable button"); b.focus(); return b.closest("tr").dataset.project; })()`);
  await key(" ");
  const shown = await evaluate(`({ hash: location.hash, pressed: document.activeElement.getAttribute("aria-pressed"), row: document.activeElement.closest("tr")?.dataset.project })`);
  await key(" ");
  const free = await evaluate(`({ hash: location.hash, pressed: document.activeElement.getAttribute("aria-pressed"), row: document.activeElement.closest("tr")?.dataset.project })`);
  check("a project of the table goes on the map and off again", JSON.stringify([shown, free]) === JSON.stringify([{ hash: `#plan/${project}`, pressed: "true", row: project }, { hash: "#plan", pressed: "false", row: project }]), JSON.stringify([shown, free]));
  await press("#tab-families");
  const linked = await evaluate(`(() => { const a = document.querySelector("#panel tr.clickable a[href^='#events/']"); a.focus(); return a.getAttribute("href"); })()`);
  await key("Enter");
  await until(`document.querySelector("#tabs [aria-selected=true]").dataset.tab === "events"`, "the event");
  const reached = await evaluate(`({ hash: location.hash, focus: document.activeElement.tagName, event: document.querySelector("#event-list .active")?.dataset.event })`);
  check("an event of the table is replayed", reached.hash === linked && `#events/${reached.event}` === linked && reached.focus === "H2", JSON.stringify([linked, reached]));
  // While the history plays, its panel is drawn anew with every quarter.
  await load("history/2");
  await evaluate(`document.querySelector("#panel a[data-lane]").focus()`);
  await evaluate(`window.lab.player.step(1)`);
  check("a quarter that is drawn anew has the focus too", (await text("#clock")) === report.quarters[3].label && (await evaluate(`document.getElementById("panel").contains(document.activeElement)`)));

  // The network's history and the plan, step by step.
  await load("history/0");
  await evaluate(`document.getElementById("strip").focus()`);
  await key("ArrowRight");
  await key("ArrowRight");
  const quarter = report.quarters[2];
  check("the history steps through the quarters", (await text("#clock")) === quarter.label && (await text("#panel")).includes(quarter.note) && (await evaluate("location.hash")) === "#history/2");
  // An address without a number, or with something else in its place, is no address of the first quarter or event.
  const shown = [];
  for (const [address, selector] of [["history/", "#clock"], ["history/ ", "#clock"], ["events/42", "#event-detail .muted"], ["events/", "#event-detail .muted"], ["events/0x1", "#event-detail .muted"]]) {
    await evaluate(`location.hash = ${JSON.stringify(address)}`);
    await t.sleep(100);
    shown.push(await text(selector));
  }
  check("an address without a number keeps the quarter and the event", shown[0] === quarter.label && shown[1] === quarter.label && /#42\b/.test(shown[2]) && shown[3] === shown[2] && shown[4] === shown[2], JSON.stringify(shown));
  await load("history/2");
  // The map has the network of the quarter, not today's: the ferry carries goods until it goes, the depots open and
  // close, and the tooltips have the figures of the time.
  const stray = await quarterMaps(report);
  check("every quarter is drawn on the network of its time", stray.length === 0, `${stray.length}: ${stray.slice(0, 4).join("; ")}`);
  const { lanes, sites, production } = report.geo, laneOf = (u, v) => lanes.findIndex((l) => l.u === u && l.v === v);
  const onLane = (i) => `[data-lane="${i}"]`, onSite = (id) => `[data-site="${sites.findIndex((s) => s[0] === id)}"]`;
  const step = (at) => () => evaluate(`window.lab.player.seek(window.lab.player.timeline.segments[${at}].start)`);
  /** The tooltips that do not end as they should, for a list of what to do, what to point at, and how it should. */
  const wrongTips = async (list) => {
    const wrong = [];
    for (const [go, target, end] of list) {
      await go();
      const tip = await tooltip(target);
      if (!tip.endsWith(end)) wrong.push(`${await text("#clock")}: ${tip}, not ${end}`);
    }
    return wrong.join("; ");
  };
  const [, u, v, pallets, , minutes] = report.quarters[2].changes.rows[0], ferry = laneOf(u, v);
  const [, point, , ordered, orders] = report.quarters[6].changes.rows.find(([kind]) => kind === "demand");
  const busiest = lanes.reduce((a, b, i) => (b.critical[0] > lanes[a].critical[0] ? i : a), 0), busy = ` · ${fmt(lanes[busiest].minutes)} min`;
  const tips = await wrongTips([
    [step(1), onLane(ferry), `sea route · ${fmt(pallets)} pallets/day · ${fmt(minutes)} min`],
    [step(2), onLane(ferry), "sea route · not in the network of 2025 Q3"],
    [step(2), onSite("hub:Kumamoto"), "regional hub"],
    [step(3), onSite("hub:Kumamoto"), `regional hub | plant: ${fmt(production["hub:Kumamoto"])} pallets/day`],
    [step(5), onSite(point), `delivery point · ${fmt(ordered)} pallets/day`],
    [step(6), onSite(point), `delivery point · ${fmt(orders)} pallets/day`],
    [step(6), onLane(busiest), busy],
    [step(7), onLane(busiest), `${busy} | in every minimum cut of ${fmt(lanes[busiest].critical[0])} events`],
  ]);
  await step(0)();
  check("the tooltips of a quarter have the figures of its time, and go with it", !tips && (await evaluate(`document.getElementById("tooltip").hidden`)), tips);
  await press(`#tab-plan`);
  const rounds = report.replay.rounds.length;
  const built = () => evaluate(`document.querySelectorAll("#panel li[data-built]:not(.later)").length`);
  check("the plan opens with every project built", (await text("#clock")) === `Round ${rounds - 1}` && (await built()) === rounds - 1);
  await key("Tab");
  await evaluate(`document.getElementById("strip").focus()`);
  await key("Home");
  await key("ArrowRight");
  check("its rounds build one project at a time", (await text("#clock")) === "Round 1" && (await built()) === 1 && (await evaluate(`document.querySelectorAll("#map .lane.chosen:not(.hit)").length`)) > 0);
  // Pointing at a project shows it with the whole plan, and then the round is back as it was. One that is chosen stays.
  const pointed = [];
  for (const at of [1, rounds - 1]) {
    await step(at)();
    pointed.push(await evaluate(`(() => {
      const look = () => [...document.querySelectorAll("#map .lane, #map .site")].map((e) => e.getAttribute("class") + e.getAttribute("style")).join() + document.getElementById("legend").textContent;
      const row = document.querySelector('tr[data-project="${report.plan.projects.at(-1).id}"]'), point = (type) => (row.dispatchEvent(new MouseEvent(type)), look());
      const before = look(), over = point("mouseenter"), after = point("mouseleave");
      row.click();
      const chosen = [look(), point("mouseleave")];
      row.click();
      return { shown: over !== before, back: after === before, stays: chosen[0] === chosen[1] || ${at} > 1, free: point("mouseleave") === before };
    })()`));
  }
  check("pointing at a project leaves the round as it was", pointed.every((x) => Object.values(x).every(Boolean)), JSON.stringify(pointed));
  // The lanes, capacities and stock points of the plan are on its map, in its rounds and in the replays, and on no other.
  const [added, wider, stock] = ["add", "capacity", "supply"].map((kind) => report.plan.changes.flatMap((x) => x.rows).find((row) => row[0] === kind));
  const [bridge, road, hub] = [laneOf(added[1], added[2]), laneOf(wider[1], wider[2]), onSite(stock[2])], since = report.plan.changes.findIndex((x) => x.rows.includes(added)) + 1;
  const spare = report.plan.projects.filter((p) => !report.plan.portfolio.includes(p.id)).map((p) => laneOf(...p.lanes[0])).find((i) => lanes[i]?.capacity === null);
  const cuts = lanes[road].critical[0] ? ` | in every minimum cut of ${fmt(lanes[road].critical[0])} events` : "";
  const planTips = await wrongTips([
    [step(since), onLane(bridge), ` · ${fmt(added[4])} pallets/day · ${fmt(added[5])} min`],
    [step(rounds - 1), onLane(spare), " · not in the network with the plan"],
    [step(rounds - 1), onLane(road), ` · ${fmt(wider[4])} pallets/day · ${fmt(lanes[road].minutes)} min`],
    [() => load("replay/typhoon"), hub, "regional hub"],
    [() => press(`[data-network="plan"]`), hub, `regional hub | plant: ${fmt(stock[4])} pallets/day`],
    [() => {}, onLane(bridge), ` · ${fmt(added[4])} pallets/day · ${fmt(added[5])} min`],
    [() => {}, onLane(road), ` · ${fmt(wider[4])} pallets/day · ${fmt(lanes[road].minutes)} min`],
    [() => press(`[data-network="now"]`), onLane(road), ` · ${fmt(wider[3])} pallets/day · ${fmt(lanes[road].minutes)} min${cuts}`],
  ]);
  // Its new lanes are solid, and dashed are those that are not there: other candidates, and what the history closed.
  await press("#tab-plan");
  const drawnSolid = await evaluate(`[...document.querySelectorAll("#map .lane:not(.hit)")].map((e) => getComputedStyle(e).strokeDasharray === "none")`);
  const news = report.plan.changes.flatMap((x) => x.rows).filter(([kind]) => kind === "add").map(([, u, v]) => laneOf(u, v));
  const odd = lanes.filter((l, i) => drawnSolid[i] !== (l.capacity !== null || news.includes(i))).map((l) => `${l.u}–${l.v}`);
  await load("replay/typhoon");
  const plants = [];
  for (const network of ["plan", "now"]) {
    await press(`[data-network="${network}"]`);
    plants.push(await evaluate(`document.querySelector('${hub}').classList.contains("plant")`));
  }
  check("the map with the plan has its lanes, capacities and stock points", !planTips && !odd.length && plants.join() === "true,false", `${planTips} ${odd} ${plants}`);

  // What the page says about the plan is what the report proves: the one of the site, and reports that
  // other parameters make (without a search, with one that stops, without a stratum floor).
  const claims = () => evaluate(`({ verdict: document.getElementById("verdict").textContent, search: [...document.querySelectorAll("#exact tbody tr")].map((row) => [3, 5].map((i) => row.children[i].textContent)), sample: document.querySelector("#panel p").textContent.replace(/\\s+/g, " ") })`);
  const annual = async () => {
    await press("#tab-annual");
    return (await text("#panel p")).replace(/\s+/g, " ");
  };
  const given = async (change) => {
    const undo = await t.before(`const get = window.fetch; window.fetch = async (...request) => {
      const response = await get(...request);
      if (!String(request[0]).endsWith("data.json")) return response;
      const report = await response.json();
      (${change})(report);
      return new Response(JSON.stringify(report));
    };`);
    await load("plan");
    await undo();
    return claims();
  };
  const optimal = /the greedy portfolio is the best one|the best portfolio is/;
  const last = report.plan.exact.at(-1);
  const own = await given("() => {}");
  check("the plan calls a portfolio the best one if that is proved", optimal.test(own.verdict) === last.proved && own.search.every(([gap, how], i) => report.plan.exact[i].proved === (how === "optimal") && report.plan.exact[i].proved === !gap.startsWith("≤")), JSON.stringify(own));
  const undo = await t.before(`window.fetch = async () => new Response(JSON.stringify(${JSON.stringify({ ...report, meta: { ...report.meta, format: undefined }, plan: { ...report.plan, changes: undefined } })}));`);
  await t.open(PATH);
  await until(`document.querySelector("#panel h2")`, "a word about the report");
  await undo();
  check("a report of an older lab is said to be one", /^Could not load the report\s*The report has format 1, and this page reads format \d+: make it again/.test((await text("#panel")).trim()), await text("#panel"));
  await load("plan");
  const { standalone, greedy, lazy } = report.plan.trials;
  check("both planners are counted from the projects on their own", (await text("#lazy")).startsWith(`Both planners start from the ${standalone} projects evaluated on their own. From there the greedy one evaluated ${greedy} merged plans.`) && (await text("#lazy")).includes(`, evaluated ${lazy} and chose`) && standalone + greedy === report.plan.greedy_trials, await text("#lazy"));
  // The axes of the exceedance curve: pallets, and a share of the events, not of the demand.
  const losses = report.events.rows.map((row) => row[column.unserved]), hurt = losses.filter((n) => n > 0).length / losses.length;
  const axes = await evaluate(`[...document.querySelectorAll('svg[aria-label="Loss exceedance curve"] text')].map((e) => e.textContent)`);
  check("the exceedance curve says that it counts events", axes.at(-1) === `unserved pallets/day (log scale) — share of events that lose more (${fmt(losses.length)} in all)` && axes.at(-2) === `${(100 * hurt).toFixed(0)}%` && losses.length !== report.network.demand && !axes.join().includes(fmt(report.network.demand)), JSON.stringify(axes));
  await press("#tab-risk");
  const cards = await evaluate(`[...document.querySelectorAll("#panel .stat")].map((e) => e.textContent).filter((x) => /(expected unserved|worst event)/.test(x))`);
  check("and the cards that their percentages are shares of the demand", cards.join() === [[report.risk.expected_unserved, 1, "expected unserved", 2], [report.risk.max_unserved, 0, "worst event", 1]].map(([n, d, label, digits]) => `${n.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d })}${label} · ${((100 * n) / report.network.demand).toFixed(digits)}% of demand`).join(), JSON.stringify(cards));
  const skipped = await given(`({ plan, meta }) => { meta.params.exact_limit = 0; for (const row of plan.exact) Object.assign(row, { best: row.greedy, nodes: 0, proved: false, gap: 0.1021 }); }`);
  check("without a search it does not", skipped.verdict === `At ¥${last.budget}B nobody has looked for a better portfolio than the greedy one. The greedy portfolio saves at least 89.7% of what the best one does.` && skipped.search.every((row) => row.join() === "≤ 10.3%,no search: bound"), JSON.stringify(skipped));
  const halted = await given(`({ plan, meta }) => { meta.params.exact_limit = 40; Object.assign(plan.exact.at(-1), { nodes: 40, proved: false, gap: 0.15 }); }`);
  check("nor after a search that stopped", halted.verdict.startsWith(`At ¥${last.budget}B the search stopped after 40 plans`) && /There may be a better one\. .* at least 85\.0% of what the best one does\.$/.test(halted.verdict) && !optimal.test(halted.verdict) && halted.search.at(-1).join() === "≤ 15.0%,search stopped: bound", JSON.stringify(halted));
  const partial = await given(`(report) => { for (const part of [report.plan, report.annual]) Object.assign(part.sample, { events: 30, covered_strata: 28, coverage: 0.63444, size: 30, floor: 0, by_kind: { earthquake: 12, snow: 6, typhoon: 12 } }); }`);
  const samples = [own.sample, partial.sample, await annual()];
  await load("annual");
  samples.push(await annual());
  const whole = /in every stratum, so rare places and strong earthquakes are represented/;
  const part = /Only 28 of the strata have any: they stand for 63\.4% of the events that the generator draws\. .* the sample has no flood\./;
  check("a sample that leaves strata out is not said to stand for all of them", samples.map((x) => [whole.test(x), part.test(x)].join()).join(" ") === "true,false false,true false,true true,false", JSON.stringify(samples));
  const levels = await returns();
  check("the chart of the annual losses draws those of the table", levels.map((x) => x.period).join() === Object.keys(report.annual.before.return_levels).join() && levels.every((x) => x.told.join() === x.drawn.join() && x.told[0] > x.told[1]), JSON.stringify(levels));
  // A sample in which no event costs anything, or none with the plan, and a single simulated year.
  const quiet = [];
  for (const sides of [["after"], ["before", "after"]]) {
    await given(`({ annual, replay }) => { for (const side of ${JSON.stringify(sides)}) Object.assign(annual[side], { eal: 0, eal_se: 0, curve: [] }); replay.simulated.years = 1; }`);
    await press("#tab-annual");
    quiet.push(await evaluate(`({ curves: document.querySelectorAll("#panel path.line").length, text: document.getElementById("panel").textContent })`));
  }
  check("a sample without losses has no curve", quiet.map((x) => x.curves).join() === "1,0" && quiet[0].text.includes("−100%") && quiet[1].text.includes("±0%") && quiet[1].text.includes("No event of the sample costs a delivery."), JSON.stringify(quiet).slice(0, 900));
  // The main sample can be as quiet, or miss a single pallet on one day, which rounds to nothing in the
  // figures per event. Nothing divides by a loss that is not there, in any view.
  const VIEWS = ["replay", "events", "risk", "annual", "history", "plan", "families", "engine"];
  const views = async () => {
    const seen = { odd: [] };
    for (const tab of VIEWS) {
      await press(`#tab-${tab}`);
      seen[tab] = (await text("#panel")).replace(/\s+/g, " ");
      const odd = await evaluate(`[document.querySelector("#panel").textContent, ...[...document.querySelectorAll("#panel *, #map *, #strip *")].flatMap((e) => [...e.attributes].map((a) => a.name + "=" + a.value))].filter((x) => /NaN|Infinity|undefined/.test(x)).map((x) => x.slice(0, 60))`);
      seen.odd.push(...odd.map((x) => `${tab}: ${x}`));
      if (tab === "plan") seen.chart = await evaluate(`(() => { const svg = document.querySelector('svg[aria-label="Loss exceedance curve"]'); return svg && { texts: [...svg.querySelectorAll("text")].slice(0, -1).map((e) => e.textContent), lines: [...svg.querySelectorAll("path")].map((e) => e.getAttribute("d")) }; })()`);
    }
    return seen;
  };
  const costing = (before, after) => `({ events, geo, risk }) => {
    const at = Object.fromEntries(events.columns.map((name, i) => [name, i]));
    events.rows.forEach((row, i) => {
      for (const name of ["unserved", "unserved_after", "isolated", "lost", "lost_after", "short_days"]) row[at[name]] = 0;
      if (!i) for (const [name, n] of [["unserved", ${before}], ["lost", ${before}], ["unserved_after", ${after}], ["lost_after", ${after}]]) row[at[name]] = n;
    });
    geo.lanes.forEach((lane, i) => (lane.critical = [i ? 0 : ${before}, 0]));
    Object.assign(risk, { max_unserved: ${before}, isolation_by_pref: ${before} ? { Okinawa: 0 } : {} });
    Object.assign(risk.criticality, { shortfall_events: ${before}, unique: ${before}, unattributed: 0 });
  }`;
  const [nothing, today, always] = [[0, 0], [1, 0], [1, 1]].map(([before, after]) => costing(before, after));
  await given(nothing);
  const without = await views();
  check("a main sample without losses has no curve, and every view says what there is not", !without.odd.length && !without.chart && without.plan.includes("No event of the main sample costs a delivery.") && !without.plan.includes("share of events whose loss exceeds") && ["No event of the main sample leaves capacity short.", "No event of the main sample cuts a customer off."].every((x) => without.risk.includes(x)) && !/Expected shortfall|Click a lane/.test(without.risk), JSON.stringify([without.odd, without.chart, without.risk]));
  const least = [];
  for (const change of [today, always]) {
    await given(change);
    least.push(await views());
  }
  check("one pallet in one event is a curve with numbers", least.every((x) => !x.odd.length && x.risk.includes("The minimum cut was unique in the only event with a shortfall.")) && least.map((x) => x.chart?.lines.length).join() === "1,2" && least[0].chart.texts.join() === "1,10,0%,0.025%,0.050%", JSON.stringify(least.map((x) => [x.odd, x.chart])));
  await given(`({ annual, replay }) => { for (const side of ["before", "after"]) Object.assign(annual[side], { eal: 0, eal_se: 0, curve: [] }); replay.simulated.years = 1; }`);
  await press("#tab-replay");
  await press(`[data-scenario="disaster"]`);
  const alone = (await text("#panel")).replace(/\s+/g, " ");
  // Years are ranked by what their events lose one by one. Damage that overlaps loses another amount in the
  // replay, and the rank, like the place in the chart, belongs to the former.
  await given(`({ replay }) => {
    const y = replay.years.find((x) => x.id === "disaster"), place = replay.simulated.percentiles.find(([q]) => q === y.percentile);
    y.added_up = [150_000, 25_000];
    place[1] = 150_000;
  }`);
  await press("#tab-replay");
  await press(`[data-scenario="disaster"]`);
  await evaluate(`window.lab.player.seek(1e9)`);
  const placed = (await text("#panel .muted.small")).replace(/\s+/g, " ");
  const bins = await evaluate(`(() => {
    const chart = document.querySelector('svg[aria-label^="Simulated years by"]'), middle = (e) => Number(e.getAttribute("x")) + Number(e.getAttribute("width")) / 2;
    const bars = [...chart.querySelectorAll("rect:not(.after)")].map((e) => [middle(e), e.textContent.match(/years lose ([\\d,]+)/)[1]]);
    return Object.fromEntries([...chart.querySelectorAll("text.val")].map((e) => [e.textContent, bars.find(([x]) => Math.abs(x - Number(e.getAttribute("x"))) < 3)?.[1]]));
  })()`);
  check("a year is ranked by the sum of its events, beside what they lose together", placed.includes(`Counted one by one, its events lose 150,000 pallet-days on today's network. At most one in 100 of the ${fmt(report.replay.simulated.years)} simulated years loses more.`) && placed.includes(`Until the last repair it costs ${fmt(year.lost[0])} pallet-days on today's network and ${fmt(year.lost[1])} with the plan`) && (await live("now.lost")) === fmt(year.lost[0]) && bins.Disaster === "100,000", JSON.stringify([placed, bins]));
  check("a single year is not compared with others", alone.includes("It is the only year that was simulated.") && alone.includes("1 simulated year: ") && !/simulated years lose|Half of the years/.test(alone), alone.slice(0, 900));

  // The engine's counters are of the whole run, those of the diagram of the greedy planner alone.
  await press("#tab-engine");
  const { steps } = report.plan, ended = (result) => steps.filter((s) => s.result === result).length;
  const counters = await evaluate(`[...document.querySelectorAll("#panel .stat, .vgraph text")].map((e) => e.textContent).filter((x) => x.includes("three-way merge"))`);
  check("merges are counted for the run or for the planner, not mixed", counters.join("; ") === `${fmt(report.engine.merges)}successful three-way merges · ${fmt(report.engine.conflicts)} conflicts; greedy planner: ${fmt(report.plan.greedy_trials + ended("conflict") + ended("over budget"))} three-way merges tried, ${ended("merged")} kept, ${ended("conflict")} conflicts`, JSON.stringify(counters));

  // Evaluations that reused an outcome are recomputed as well, but only the others have an incremental time.
  const recomputed = () => evaluate(`[[...document.querySelectorAll("#panel .stat")].find((e) => e.textContent.includes("recomputed and equal")).textContent, document.getElementById("panel").textContent.match(/the paired columns are (.*?) also recomputed/)?.[1]]`);
  const { checked, checked_reused: reused } = report.engine, matched = [await recomputed()];
  for (const counts of [{ checked: 7, checked_reused: 0 }, { checked: 1, checked_reused: 1 }]) {
    await given(`({ engine }) => Object.assign(engine, ${JSON.stringify(counts)})`);
    await press("#tab-engine");
    matched.push(await recomputed());
  }
  check("every evaluation that was recomputed is counted, and those with a time on their own", JSON.stringify(matched) === JSON.stringify([
    [`${fmt(checked + reused)} / ${fmt(checked + reused)}recomputed and equal · ${fmt(reused)} cache hits among them`, `the ${fmt(checked)} of them that were`],
    ["7 / 7recomputed and equal", "the 7 of them that were"],
    ["2 / 2recomputed and equal · 1 cache hit among them", "the one of them that was"],
  ]), JSON.stringify(matched));

  // Medians of the solver's work can lie halfway between two counts.
  const work = async () => {
    await press("#tab-families");
    return (await text("#panel")).replace(/\s+/g, " ").match(/s max\), (.*?) in the master problem|, ([\d.,]+ pricing rounds?, .*?) in the master problem/)?.slice(1).find(Boolean);
  };
  const { solver } = report.families, medians = [await work()];
  await given(`({ families }) => Object.assign(families.solver, { rounds_median: 1.5, columns_median: 5964.5, rows_median: 1513.5 })`);
  medians.push(await work());
  const decimal = (n) => n.toLocaleString("en-US", { minimumFractionDigits: n % 1 ? 1 : 0, maximumFractionDigits: 1 });
  check("a median between two counts keeps its half", medians.join("; ") === `${decimal(solver.rounds_median)} pricing ${solver.rounds_median === 1 ? "round" : "rounds"}, ${decimal(solver.columns_median)} paths and ${decimal(solver.rows_median)} rows; 1.5 pricing rounds, 5,964.5 paths and 1,513.5 rows`, JSON.stringify(medians));

  // One of something is not called several.
  const trunk = (i) => ["road", "fixed", "sea"].includes(report.geo.lanes[i].kind);
  const single = report.events.rows.find((row) => row[column.failed].filter(trunk).length === 1);
  await press("#tab-events");
  await press(`[data-event="${single[column.id]}"]`);
  check("a single lane that fails is one lane", /\b1 trunk lane failed: /.test(await text("#event-detail")), (await text("#event-detail")).match(/\S+ trunk lanes? failed/)?.[0]);

  // Views without a time axis have no transport and an empty canvas.
  for (const tab of ["risk", "annual", "families", "engine"]) {
    await press(`#tab-${tab}`);
    const state = await evaluate(`({ bar: document.getElementById("transport").hidden, caption: document.getElementById("caption").hidden, heading: document.querySelector("#panel h2")?.textContent ?? "" })`);
    check(`${tab} has no playback`, state.bar && state.caption && state.heading.length > 0 && (await canvas()).ink === 0, JSON.stringify(state));
  }
  await evaluate(`document.getElementById("tab-engine").focus()`);
  await key("ArrowRight");
  check("the tabs move with the arrow keys", (await evaluate("document.activeElement.id")) === "tab-replay" && (await evaluate(`[...document.querySelectorAll("#tabs [role=tab]")].filter((b) => b.tabIndex === 0).length`)) === 1);
  for (const tab of ["replay", "events", "risk", "annual", "history", "plan", "families", "engine"]) {
    await press(`#tab-${tab}`);
    await t.audit(`accessible names in ${tab}`);
  }

  // Someone who asked for less motion decides alone when anything moves.
  await load("replay/flood", { features: { "prefers-reduced-motion": "reduce" } });
  await t.sleep(500);
  check("with reduced motion nothing plays by itself", !(await player("playing")) && (await player("clock")) === 0);
  await press("#play");
  await until("window.lab.player.clock > 0.2", "playback on request");
  const still = (await canvas()).hash;
  await t.sleep(200);
  check("and the goods stand still even while time passes", (await player("playing")) && (await canvas()).hash === still);

  // A small screen: whatever a view shows, the page does not scroll sideways, but wide tables do; the
  // labels of the time axis have room.
  const wide = [], crowded = [];
  for (const hash of [`replay/${report.replay.years.at(-1).id}`, `events/${typhoon}`, "risk", "annual", "history", "plan", `plan/${report.plan.projects[0].id}`, "families", "engine"]) {
    await load(hash, { size: [360, 740], features: { "prefers-reduced-motion": "reduce" } });
    if (hash === "risk") await press("#panel a[data-lane]");
    for (const width of [320, 360, 390]) {
      await t.emulate({ size: [width, 740], features: { "prefers-reduced-motion": "reduce" } });
      await t.sleep(100);
      const { page, out } = await evaluate(OVERFLOW);
      if (page > 0 || out.length) wide.push(`${hash} at ${width}: ${page} pixels, ${out.join(", ")}`);
      const touching = await evaluate(`(() => { const boxes = [...document.querySelectorAll("#strip text")].map((e) => [e.textContent, e.getBoundingClientRect()]).filter(([, r]) => r.width); return boxes.flatMap(([a, p], i) => boxes.slice(i + 1).filter(([, q]) => p.left < q.right && q.left < p.right && p.top < q.bottom && q.top < p.bottom).map(([b]) => a + " and " + b)); })()`);
      if (touching.length) crowded.push(`${hash} at ${width}: ${touching.join(", ")}`);
    }
  }
  check("no view is wider than a phone", wide.length === 0, wide.join("; "));
  check("the labels of the time axis do not touch", crowded.length === 0, crowded.join("; "));
  await t.emulate({ size: [360, 740], features: { "prefers-reduced-motion": "reduce" } });
  await press("#tab-families");
  await t.sleep(100);
  await evaluate(`document.querySelector("#panel .wide[tabindex]")?.focus()`);
  const stop = await evaluate(`({ role: document.activeElement.getAttribute("role"), name: document.activeElement.getAttribute("aria-label") })`);
  await key("ArrowRight");
  await until(`document.activeElement.scrollLeft > 0`, "the table to scroll", 5000);
  check("a table wider than the screen is a stop for Tab that the arrow keys scroll", stop.role === "region" && stop.name.length > 5, JSON.stringify(stop));

  // The replay waits until the map is in view.
  await load("replay/typhoon", { size: [390, 600] });
  await evaluate("scrollTo(0, 0)");
  await t.sleep(400);
  const waiting = { clock: await player("clock"), playing: await player("playing") };
  check("the replay waits for the map to be seen", !waiting.playing && waiting.clock === 0, JSON.stringify(waiting));
  await evaluate(`document.getElementById("stage").scrollIntoView({ block: "center" })`);
  await until("window.lab.player.playing", "the replay to start in view", 5000);
  check("and starts there", await player("playing"));
  await evaluate(`window.lab.player.pause(); document.getElementById("strip").scrollIntoView({ block: "center" })`);
  const axis = await evaluate(`(() => { const r = document.getElementById("strip").getBoundingClientRect(); return { x: r.x, y: r.y + r.height / 2, w: r.width, top: scrollY }; })()`);
  await t.touch("touchStart", [axis.x + axis.w * 0.2, axis.y]);
  await t.touch("touchMove", [axis.x + axis.w * 0.6, axis.y + 30]);
  await t.touch("touchMove", [axis.x + axis.w * 0.75, axis.y + 60]);
  await t.sleep(100); // moves are delivered with the next frame
  const touched = (await player("clock")) / (await player("timeline.seconds"));
  await t.touch("touchEnd");
  check("a finger drags the playhead without scrolling the page", Math.abs(touched - 0.76) < 0.03 && (await evaluate("scrollY")) === axis.top && !(await player("playing")), String(touched));

  // Reports with other parameters: whatever the network and its events are, every view has numbers, the
  // years begin with everything delivered, and the counters end with the losses of the report.
  for (const file of process.argv.slice(3)) {
    const raw = readFileSync(file, "utf8"), other = JSON.parse(raw);
    const undo = await t.before(`const get = window.fetch; window.fetch = (...request) => (String(request[0]).endsWith("data.json") ? Promise.resolve(new Response(${JSON.stringify(raw)})) : get(...request));`);
    await load("replay");
    const { odd } = await views(), wrong = [];
    await press("#tab-replay");
    for (const y of other.replay.years) {
      await press(`[data-scenario="${y.id}"]`);
      const shown = [];
      for (const clock of ["0", "1e9"]) {
        await evaluate(`window.lab.player.seek(${clock})`);
        for (const name of ["unserved", "lost"]) shown.push(await live(`now.${name}`), await live(`plan.${name}`));
      }
      const expected = ["0", "0", "0", "0", "0", "0", ...y.lost.map((n) => fmt(n))];
      const cost = `it costs ${fmt(y.lost[0])} pallet-days on today's network and ${fmt(y.lost[1])} with the plan`;
      if (shown.join() !== expected.join() || !(await text("#panel p")).includes(cost)) wrong.push(`${y.id}: ${shown.join(" ")}`);
    }
    // The names of the years stand apart from each other, each above the bar that counts its year.
    const names = await evaluate(`(() => {
      const chart = document.querySelector('svg[aria-label^="Simulated years by"]'), box = (e) => { const { left, top, right, bottom } = e.getBoundingClientRect(); return { left, top, right, bottom }; };
      const bars = [...chart.querySelectorAll("rect:not(.after)")].map(box), frame = box(chart);
      return [...chart.querySelectorAll("text.val")].map((e) => { const r = box(e), middle = (r.left + r.right) / 2, bin = bars.findIndex((b) => b.left < middle && middle < b.right); return { ...r, name: e.textContent, bin, above: r.bottom <= bars[bin]?.top && r.top >= frame.top }; });
    })()`);
    const { edges } = other.replay.simulated, bins = other.replay.years.map((y) => edges.findLastIndex((e) => e <= y.added_up[0]));
    const touching = names.flatMap((a, i) => names.slice(i + 1).filter((b) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom).map((b) => `${a.name} and ${b.name}`));
    if (touching.length || names.map((x) => `${x.name} ${x.bin} ${x.above}`).join() !== ["Typical", "Bad", "Disaster"].map((name, i) => `${name} ${bins[i]} true`).join()) wrong.push(`${touching.join(", ")}; ${JSON.stringify(names)}`);
    // Every quarter has the network of its time on the map, with a lane for all goods.
    wrong.push(...(await quarterMaps(other)));
    // The replay of an event tells of goods and of regions that go short if the report has the goods, and says that it
    // does not know them otherwise, as the Events view does.
    for (const id of other.replay.featured) {
      const row = other.events.rows.find((r) => r[column.id] === id), routed = Boolean(other.replay.events[id]);
      await press("#tab-replay");
      await press(`[data-scenario="${row[column.kind]}"]`);
      await evaluate(`window.lab.player.seek(window.lab.player.timeline.segments[2].start)`);
      const [legend, panel] = [await text("#legend"), (await text("#panel")).replace(/\s+/g, " ")];
      await load(`events/${id}`);
      const goods = [legend.includes("goods on their way"), /Dots are goods/.test(panel), /miss part of what they ordered/.test(panel), /min_cost_flow/.test(panel), !/No goods are on this map/.test(panel), !/no goods and not which regions go short/.test(await text("#event-detail"))];
      if (goods.some((x) => x !== routed) || !panel.includes(`pallets a day${fmt(row[column.unserved])}${fmt(row[column.unserved_after])}`)) wrong.push(`event ${id}: ${goods}`);
    }
    // An estimate has a standard error if the sample tells it, and the page says why if not.
    await press("#tab-annual");
    const { before: annual, sample } = other.annual, [now] = await evaluate(`[...document.querySelectorAll("#panel .stat")].map((e) => e.textContent)`);
    const error = annual.eal_se == null ? `${fmt(annual.eal)}EAL now · pallet-days per year, standard error unknown` : `${fmt(annual.eal)} ± ${fmt(annual.eal_se)}EAL now · pallet-days per year ± standard error`;
    if (now !== error || (await text("#panel p")).includes("standard errors are unknown") !== sample.single_strata > 0) wrong.push(now);
    // The chart draws the losses of the table at every return period.
    wrong.push(...(await returns()).filter((x) => x.told.join() !== x.drawn.join()).map((x) => JSON.stringify(x)));
    // Whoever takes the command from the page gets the same report: it has every parameter with all its digits,
    // as they are in the file.
    const given = raw.match(/"params":\{(.*?)\}/)[1].split(",").map((pair) => pair.split(":"));
    const { seed, budget } = Object.fromEntries(given.map(([name, digits]) => [JSON.parse(name), digits]));
    const told = [await text("#provenance"), (await press("#tab-engine"), await text("#panel pre")), (await press("#tab-plan"), await text("#panel h2"))];
    const options = given.map(([name, digits]) => `--${JSON.parse(name).replaceAll("_", "-")} ${digits}`);
    if (!told[0].includes(`(seed ${seed}, `) || !options.every((option) => `${told[1].replace(/\s+/g, " ")} `.includes(` ${option} `)) || told[2] !== `Where should ¥${BigInt(budget).toLocaleString("en-US")} billion go?`) wrong.push(`${options}: ${told}`);
    await undo();
    check(`${file}: numbers in every view, and the losses of the report`, odd.length + wrong.length === 0, JSON.stringify([odd.slice(0, 5), wrong]));
  }
});
