import type { Messages } from "../i18n/messages";

/** The Configs page's engine filter on the self-built engine, whatever its line; in the address, so that a template's page leads back to it. */
export const SELF_BUILT = "pbtb";

/** True for a config on a line of the self-built engine (`pbtb1`). */
export function isPbtbEngine(engine: string | null | undefined): boolean {
  return engine?.startsWith("pbtb") ?? false;
}

// The program that trades for a bot, in the reader's words. A config on the
// self-built engine launches on its own line and the bot's `runtime` (py/rs)
// is never read for it; a passivbot config shows its major line (`v9`) where
// it is known, and which build runs it.
export function runtimeLabel(names: Messages["bots"]["engine"], rt: "py" | "rs", engine?: string | null): string {
  if (engine && isPbtbEngine(engine)) return names.own(engine);
  return names.passivbot(engine ?? null, names.builds[rt]);
}
