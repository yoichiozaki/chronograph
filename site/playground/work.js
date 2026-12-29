import { $, describe, setStatus } from "./dom.js";
import { StoppedError } from "./engine.js";

/** How long an action may take before the page says so, in milliseconds. */
const MOMENT = 250;

/** What the user has asked for and the engine has to do: one action after the other, in the order of the clicks.
 * If one takes longer than a moment, a bar says what is running and offers to stop it. What was asked before the
 * bar came waits; after that the page refuses, for nobody can know what a click would be about by then. */
export function createWork(page) {
  const waiting = [];
  let current = null;

  function tell() {
    const { restarting } = page.engine;
    const text = restarting ? "Restoring the history" : current.what;
    if ($("work-name").textContent !== `${text}…`) $("work-name").textContent = `${text}…`;
    $("work-progress").textContent = restarting?.total ? `${restarting.done} of ${restarting.total}` : "";
    const more = waiting.filter((action) => !action.quiet).length;
    $("work-more").textContent = more ? `${more} more waiting.` : "";
    $("stop").setAttribute("aria-disabled", String(Boolean(restarting)));
  }

  function show() {
    current.shown = true;
    tell();
    $("work").hidden = false;
    $("main").setAttribute("aria-busy", "true");
    // The button that started this has nothing to do now. Whoever is in a field or in a list goes on there.
    const { from } = current;
    if (from === document.activeElement && from.matches("button")) $("stop").focus({ preventScroll: true });
  }

  function hide() {
    clearTimeout(current.timer);
    if (!current.shown) return;
    const back = $("stop") === document.activeElement;
    const { from } = current;
    $("work").hidden = true;
    $("main").removeAttribute("aria-busy");
    if (!back) return;
    if (from !== document.body) from.focus({ preventScroll: true });
    if (document.activeElement !== from || from === document.body) $("view-title").focus({ preventScroll: true });
  }

  async function work() {
    if (current) return;
    while ((current = waiting.shift())) {
      const { what, run, undo, done, from } = current;
      $("main").dataset.busy = what;
      current.from = from?.isConnected ? from : document.activeElement;
      current.timer = setTimeout(show, MOMENT);
      try {
        await run();
      } catch (e) {
        undo?.();
        if (!(e instanceof StoppedError)) setStatus(describe(e), true);
        else if (e.wanted) setStatus(`Stopped: ${what}. Nothing of it is left, and the history is as it was.`);
        else setStatus(`${e.message} That was: ${what}. The history is as it was.`, true);
      }
      hide();
      done();
    }
    current = null;
    delete $("main").dataset.busy;
  }

  /** Whether the bar is shown. If so, the page says that it does not do `what`. */
  function refuses(what) {
    if (!current?.shown) return false;
    setStatus(`Not done: ${what}. This is still going on: ${current.what}. Wait for it, or stop it.`, true);
    return true;
  }

  /** Does something that needs the engine when it is the turn of it, at once if nothing else runs. `what` names it
   * for the user. `undo` takes back what a control shows if nothing comes of it. A `patient` action is never
   * refused, and one that is `quiet` too is the page's own. Of two in a row for one `goal` only the later is done. */
  function act(what, run, { undo, goal, patient = false, quiet = false } = {}) {
    if (!patient && refuses(what)) {
      undo?.();
      return Promise.resolve();
    }
    return new Promise((done) => {
      if (goal && waiting.at(-1)?.goal === goal) waiting.pop().done();
      waiting.push({ what, run, undo, goal, quiet, done, from: document.activeElement });
      if (current?.shown) tell();
      work();
    });
  }

  /** Whether the user is still where they were when they started this action. */
  const attends = () => !current || [current.from, $("stop"), document.body].includes(document.activeElement);

  function setupWork() {
    $("stop").addEventListener("click", () => page.engine.stop());
    page.engine.onrestart = () => current?.shown && tell();
  }

  return { act, refuses, attends, setupWork };
}
