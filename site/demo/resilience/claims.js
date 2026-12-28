// What a report of the Resilience Lab proves, in words. A report can come from any parameters: its sample
// can leave strata out, its search can have stopped or never have run, it can have simulated a single
// year, and it has the goods of a few events only. The page says no more than that. No DOM here, so
// tests/site/resilience_lab.mjs checks the sentences under Node.js. They are HTML; the names of projects
// are given escaped.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { plural } from "./timeline.js";

const number = (x, digits = 0) => x.toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits });
const percent = (x) => `${(100 * x).toFixed(1)}%`;
/** A bound in tenths of a percent: rounded up, or it would not be one. */
const above = (x) => Math.ceil(1000 * x - 1e-9) / 1000;
const HAZARDS = { earthquake: "earthquake", typhoon: "typhoon", snow: "snowfall", flood: "flood" };

/** Whether every stratum has events in a sample, so that its weighted figures stand for all hazards. */
export const isComplete = ({ strata, covered_strata: covered }) => covered === strata;

/** The options that make a report again on the command line: one for each of its parameters. */
export const optionsText = (params) => Object.entries(params).map(([name, value]) => `--${name.replaceAll("_", "-")} ${value}`);

/** An estimate with its standard error, or alone if the sample does not tell that. */
export const estimate = (value, error) => (error == null ? number(value) : `${number(value)} ± ${number(error)}`);

/** Why the estimates of a sample have no standard error, if they have none. */
function spreadText({ single_strata: single }) {
  if (!single) return "";
  return ` ${number(single)} of the strata ${single === 1 ? "has" : "have"} a single event, which says nothing about how others would differ, so <b>the standard errors are unknown</b>; they take 2 events or more in every stratum (<code>--plan-floor 2</code>).`;
}

/** What a stratified sample consists of, and what it stands for. */
export function sampleText(sample) {
  const { events, strata, covered_strata: covered, coverage, size, floor, by_kind: kinds } = sample;
  const generator = `in proportion to the ${number(strata)} strata of the event generator`;
  if (isComplete(sample)) {
    const all = floor ? `: ${number(size)} ${generator}, plus enough for at least ${number(floor)} in every stratum` : ` ${generator}, none of which is empty`;
    return `${plural(events, "event")}${all}, so rare places and strong earthquakes are represented and weighted by how often they happen.${spreadText(sample)}`;
  }
  const absent = Object.keys(HAZARDS).filter((kind) => !kinds[kind]).map((kind) => `no ${HAZARDS[kind]}`);
  const [have, stand] = covered === 1 ? ["has", "it stands"] : ["have", "they stand"];
  return `${plural(events, "event")} ${generator}. <b>Only ${number(covered)} of the strata ${have} any</b>: ${stand} for ${percent(coverage)} of the events that the generator draws. The EAL leaves out what the others cost, which are the rarest ones${absent.length ? `; the sample has ${absent.join(" and ")}` : ""}.${spreadText(sample)}`;
}

/** Where a replayed year stands among the simulated ones. They are ranked by what their events lose one by
 * one, `added_up`. In the replay damage overlaps, and what they lose together, `lost`, can be more or less. */
export function yearText({ percentile, added_up: [alone], lost: [together] }, { years }) {
  const part = Math.round(1 / (1 - percentile));
  const more = part === 2 ? ["half", "lose"] : [`one in ${number(part)}`, "loses"];
  const place = years === 1 ? "It is the only year that was simulated." : `At most ${more[0]} of the ${number(years)} simulated years ${more[1]} more.`;
  if (alone === together) return place;
  return `Counted one by one, its events lose ${number(alone)} pallet-days on today's network. ${place} In the replay they strike on their days and their damage overlaps, so together they lose another amount.`;
}

/** What the simulated years say about an average one, whose events are counted one by one, beside the
 * expected annual losses that the sample gives for the two networks, `eal`. */
export function yearsText({ years, events_per_year: rate, mean, percentiles }, eal) {
  const [, median] = percentiles.find(([q]) => q === 0.5);
  const average = `${plural(years, "simulated year")}: events arrive at the annual rates (${number(rate, 1)} a year), and their losses add up. The average year loses ${number(mean[0])} pallet-days, ${number(mean[1])} with the plan, an estimate of the expected annual loss (${number(eal[0])} and ${number(eal[1])}).`;
  return years === 1 ? average : `${average} Half of the years lose at most ${number(median)}${mean[0] > median ? "; the worst ones raise the average" : ""}.`;
}

/** Which single events have their goods in a report, `count` of them: `worst` of all and `each` of every
 * hazard at most, for an event without a loss is none of them. */
export function goodsText(count, { top_events: worst, replay_per_kind: each }) {
  if (!count) return "the goods of single events were not computed";
  const chosen = [[worst, "of all"], [each, "of each hazard"]].filter(([n]) => n).map(([n, of]) => `the ${n === 1 ? "" : `${number(n)} `}worst ${of}`);
  return `the goods were computed for ${plural(count, "event")} only: those with a loss among ${chosen.join(" and ")}, by the demand that is unserved on the day`;
}

/** What the replay of a single event leaves out if the report does not have its goods. */
export const coarseText = (count, params) => `its replay shows lanes, sites and cut-off customers, but no goods and not which regions go short: ${goodsText(count, params)}`;

/** What the map of a replay shows, an entry for each thing. `goods` tells whether the report has those of the
 * timeline, `count` for how many single events it does. */
export function mapText({ goods, kind }, count, params) {
  const plan = `<b>With the plan</b> shows the same ${kind === "year" ? "year" : "disaster"} on the network after the investments (<a href="#plan">how they were chosen</a>); green regions`;
  if (goods) {
    return [
      "<b>Dots are goods</b> on their way from the plants (blue) over trunk and depot lanes: the more and the bigger, the more pallets. They show direction and volume, not a time scale.",
      "<b>Red regions</b> miss part of what they ordered, with the pallets a day that do not arrive. When goods run short the quickest deliveries go first.",
      `${plan} get what they would miss today.`,
    ];
  }
  return [
    `<b>No goods</b> are on this map: ${goodsText(count, params)}. It shows the lanes and sites that are damaged, until they are repaired.`,
    "<b>Red regions</b> have customers whom no plant reaches, with the pallets a day that these ordered. Which regions go short because the remaining lanes are full, only the goods would tell: <i>Not arriving</i> counts that demand, but it is not on the map.",
    `${plan} would be cut off today.`,
  ];
}

/** How a replay was computed. `states` is the number of states of all replays with goods. */
export function replayText({ goods }, { states }) {
  const page = "The page only plays the result back; within a strike it draws the order in which lanes break from the event's path, while the model applies the event at once.";
  if (goods) {
    return `Every day on which something breaks or is repaired is a commit of the network with the day as its timestamp, so moving along the time axis is <code>as_of(day)</code>.
          The flow and path indexes followed ${number(states)} such states with <code>at()</code>. The goods are a second computation, from scratch: the quickest way to deliver as much as possible (<code>min_cost_flow</code>).
          On every state both leave exactly the same demand undelivered. ${page}`;
  }
  return `The report has the course of this event: the day on which every lane and site comes back, the demand that does not arrive until then, and the day on which a plant reaches the customers again that were cut off.
          The flow and path indexes followed the repairs with <code>at()</code>. The goods of its states were not routed. ${page}`;
}

/** Whether the minimum cuts of the main sample's events that leave capacity short are unique, and what no
 * lane explains. */
export function cutsText({ shortfall_events: short, unique, unattributed }) {
  if (!short) return "No event of the main sample leaves capacity short.";
  const all = short === 1 ? "the only event" : `all ${number(short)} events`;
  const rest = unattributed ? ` ${number(unattributed, 2)} pallets/day per event stay unattributed: no lane lies in every minimum cut of those events (production rather than lane capacity was short, or bottlenecks lay in series).` : "";
  return `The minimum cut was unique in ${unique === short ? all : `${number(unique)} of ${number(short)} events`} with a shortfall.${rest}`;
}

/** What the exact search says about the greedy portfolio at one budget (a row of `plan.exact`): `gap`, the
 * part of the best portfolio's savings that it misses, or a bound of that, and how the search ended. */
export function searchResult({ gap, nodes, proved }) {
  if (proved) return { gap: percent(gap), end: "optimal" };
  return { gap: `≤ ${percent(above(gap))}`, end: nodes ? "search stopped: bound" : "no search: bound" };
}

/** How the best portfolios of a report were looked for. */
export function searchText(rows) {
  if (rows.every(({ proved, nodes }) => !proved && !nodes)) {
    return "A branch-and-bound search over every portfolio within the budget can find the lowest EAL on the planning sample. This report was made without it and has only a bound: no portfolio saves more than all projects together.";
  }
  const stops = rows.some(({ proved }) => !proved);
  return `A branch-and-bound search over every portfolio within the budget (conflicting pairs excluded by their merges) finds the lowest EAL on the planning sample${stops ? ", if it comes to its end. Where it stopped at its limit, the table has the best plan that it saw, and a bound" : ""}.
    Its bound adds the capacity each project brings across the plan's minimum cuts, capped by what all projects together save: a cut's capacity bounds the flow, whatever else is built.`;
}

/** The merges that the greedy planner asked for. It merges every remaining project into the plan in every
 * round; then it evaluates the version, unless the merge conflicts or the project no longer fits the budget. */
export function mergesText({ greedy_trials: evaluated, steps }) {
  const [kept, conflicts, costly] = ["merged", "conflict", "over budget"].map((result) => steps.filter((s) => s.result === result).length);
  return `greedy planner: ${plural(evaluated + conflicts + costly, "three-way merge")} tried, ${number(kept)} kept, ${plural(conflicts, "conflict")}`;
}

/** What the lazy greedy spared and found, beside the greedy planner. Both start from the projects on their
 * own, and `trials` counts the merged plans that each evaluated from there on. */
export function lazyText({ trials: { standalone, greedy, lazy }, lazy: { same, portfolio, eal } }, names) {
  const found = same ? "chose the same portfolio" : `chose ${names(portfolio)} (EAL ${number(eal)})`;
  const work = greedy + lazy
    ? `From there the greedy one evaluated ${plural(greedy, "merged plan")}. The lazy greedy (CELF), which re-evaluates a project only when its gain from an earlier round could still lead, evaluated ${number(lazy)} and ${found}.`
    : `Neither the greedy one nor the lazy greedy (CELF) had a merged plan to evaluate after that; the latter ${found}.`;
  return `Both planners start from the ${plural(standalone, "project")} evaluated on their own. ${work}
    Its shortcut is exact only if a project never gains more once others are built, which projects that complement each other violate.`;
}

/** What a row of the search means for the greedy portfolio. `names` writes a list of project IDs. */
export function verdict({ budget, greedy, best, gap, nodes, proved }, names) {
  const at = `At ¥${number(budget)}B`;
  const plan = ({ portfolio, spent, eal }) => `<b>${names(portfolio)}</b> (¥${number(spent)}B, EAL ${number(eal)})`;
  const same = best.portfolio.length === greedy.portfolio.length && best.portfolio.every((id) => greedy.portfolio.includes(id));
  if (proved) return same ? `${at} the greedy portfolio is the best one.` : `${at} the best portfolio is ${plan(best)}, against the greedy ${plan(greedy)}.`;
  const share = `The greedy portfolio saves at least ${percent(1 - above(gap))} of what the best one does.`;
  if (!nodes) return `${at} nobody has looked for a better portfolio than the greedy one. ${share}`;
  const stopped = `${at} the search stopped after ${plural(nodes, "plan")}`;
  if (same) return `${stopped}, none of them better than the greedy portfolio. There may be a better one. ${share}`;
  return `${stopped}. The best that it saw is ${plan(best)}, against the greedy ${plan(greedy)}. There may be a better one. ${share}`;
}
