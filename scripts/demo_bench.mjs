// What the benchmarks of the demos (bench_constellation.mjs, bench_ontology_studio.mjs) share: the
// command line, the median, and a report that exists only once every repetition has measured something.

import { realpathSync } from "node:fs";
import { mkdir, rename, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";

/** A command line that does not say what to measure. */
export class UsageError extends Error {}

/** The kinds of options: what the text of one must be, and its value, `undefined` for another text. */
export const COUNT = {
  what: "a whole number of at least 1",
  read: (text) => (/^[0-9]+$/.test(text) && Number.isSafeInteger(Number(text)) && Number(text) > 0 ? Number(text) : undefined),
};
export const SECONDS = {
  what: "a number of seconds above 0",
  read: (text) => (/^[0-9]*\.?[0-9]+$/.test(text) && Number.isFinite(Number(text)) && Number(text) > 0 ? Number(text) : undefined),
};
export const PATH = { what: "a path", read: (text) => (text && !text.startsWith("--") ? text : undefined) };

/** The values of the options that `known` names, `{name: [kind, default]}`, in `argv`. */
export function readOptions(argv, known) {
  const values = {};
  for (let i = 0; i < argv.length; i += 2) {
    const [option, text] = [argv[i], argv[i + 1]];
    const name = Object.keys(known).find((n) => option === `--${n}`);
    if (name === undefined) throw new UsageError(`unknown argument ${JSON.stringify(option)}`);
    if (name in values) throw new UsageError(`${option} is given twice`);
    const [{ what, read }] = known[name];
    values[name] = text === undefined ? undefined : read(text);
    if (values[name] === undefined) throw new UsageError(`${option} needs ${what}${text === undefined ? "" : `, not ${JSON.stringify(text)}`}`);
  }
  return Object.fromEntries(Object.entries(known).map(([name, [, fallback]]) => [name, values[name] ?? fallback]));
}

/** The figures of a repetition, `{name: number}`, all of them finite and above 0: a phase that had
 * nothing to do has no time and no speed. */
export function measured(figures) {
  for (const [name, value] of Object.entries(figures)) {
    if (!Number.isFinite(value) || value <= 0) throw new Error(`nothing was measured for "${name}" (${value})`);
  }
  return figures;
}

/** The median of some numbers: the middle one, or the mean of the two in the middle. */
export function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const middle = sorted.length / 2;
  return (sorted[Math.ceil(middle) - 1] + sorted[Math.floor(middle)]) / 2;
}

/** Writes a report as a whole, and returns its path: whoever stops the script keeps an earlier one. */
export async function writeReport(directory, name, report) {
  await mkdir(directory, { recursive: true });
  const file = join(directory, name);
  await writeFile(`${file}.part`, report);
  await rename(`${file}.part`, file);
  return file;
}

/** Runs `main` with the arguments of the command line if Node.js was started with the script at `url`:
 * the tests import it. */
export async function runScript(url, main) {
  const script = process.argv[1];
  if (script === undefined || realpathSync.native(script) !== realpathSync.native(fileURLToPath(url))) return;
  try {
    await main(process.argv.slice(2));
  } catch (error) {
    if (!(error instanceof UsageError)) throw error;
    console.error(`${basename(script)}: ${error.message}; the options are at the top of the script`);
    process.exitCode = 2;
  }
}
