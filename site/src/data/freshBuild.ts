import { writing } from "../api/client";
import { renewalSettled } from "../auth/oauth";

// A phone keeps a tab for days, and a client-side router never loads the page
// again by itself, so without this a tab goes on running the build it opened with.

const CHECK_EVERY_MS = 60_000;

/** The entry script and stylesheet a built index.html names; their file names change with their contents. */
export const buildOf = (html: string) =>
  [...new Set(html.match(/\/assets\/index-[\w-]+\.(?:js|css)/g))].sort().join(" ") || null;

/** Whether a reload might cost the reader something: an open dialog, a text field with a value, or an earlier step's answer (`.input.ro`). */
export const inUse = (doc: Pick<Document, "querySelector" | "querySelectorAll">) =>
  doc.querySelector('[role="dialog"], .input.ro') != null ||
  [...doc.querySelectorAll<HTMLInputElement>("input:not([type=checkbox]):not([type=radio]), textarea")].some((f) => f.value !== "");

/** On the way back to the tab, loads the page again if a newer build is published. */
export function keepBuildFresh() {
  const running = buildOf(document.documentElement.outerHTML);
  if (!running) return;
  let checked = Date.now();
  let touched = false;
  // A press while the check is under way may have started a request to a bot; the next return checks again.
  for (const press of ["pointerdown", "keydown"]) addEventListener(press, () => (touched = true), { capture: true });
  document.addEventListener("visibilitychange", async () => {
    if (document.visibilityState !== "visible" || Date.now() - checked < CHECK_EVERY_MS) return;
    checked = Date.now();
    touched = false;
    try {
      const r = await fetch(import.meta.env.BASE_URL, { cache: "no-store" });
      const published = r.ok ? buildOf(await r.text()) : null;
      if (published && published !== running) {
        await renewalSettled();
        if (!touched && !writing() && !inUse(document)) location.reload();
      }
    } catch {
      // Offline, as a phone often is just as it wakes: the next return checks again.
    }
  });
}
