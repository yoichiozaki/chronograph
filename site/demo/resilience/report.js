// Reads a report of the Resilience Lab. Its parameters are integers of any size, and a seed that has been
// rounded is another seed: it makes another network and other events. No DOM here, so
// tests/site/resilience_lab.mjs checks it under Node.js.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The form of the reports that the page can show (`REPORT_FORMAT` in examples/resilience_lab/lab.py). */
export const FORMAT = 2;

/** The report, if it has this form. Those of other versions of the lab have not. */
export function checkFormat(report) {
  const format = report?.meta?.format ?? 1;
  if (format !== FORMAT) throw new Error(`The report has format ${format}, and this page reads format ${FORMAT}: make it again with the lab that belongs to the page.`);
  return report;
}

/** A string or a whole number token of a JSON text. */
const TOKEN = /"(?:[^"\\]|\\.)*"|-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?/g;
const MARK = "\0";

/** The report in a JSON text. An integer that a number cannot hold exactly becomes a BigInt. */
export function readReport(text) {
  let marked = false;
  const mark = (token) => {
    if (!/^-?\d+$/.test(token) || Number.isSafeInteger(Number(token))) return token;
    marked = true;
    return JSON.stringify(MARK + token);
  };
  const exact = /\d{16}/.test(text) ? text.replace(TOKEN, mark) : text;
  const revive = (_, value) => (typeof value === "string" && value.startsWith(MARK) ? BigInt(value.slice(1)) : value);
  return JSON.parse(exact, marked ? revive : undefined);
}
