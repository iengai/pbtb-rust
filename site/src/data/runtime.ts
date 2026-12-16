/** True for a config on a line of the self-built engine (`pbtb1`). */
export function isPbtbEngine(engine: string | null | undefined): boolean {
  return engine?.startsWith("pbtb") ?? false;
}

// A config on the self-built engine launches on its own line and the bot's
// `runtime` (py/rs) is never read for it, so the config's engine names the
// image instead.
export function runtimeLabel(rt: string, engine?: string | null): string {
  if (engine && isPbtbEngine(engine)) return `${engine} · pbtb-engine`;
  return rt === "rs" ? "rs · pb-runner" : "py · passivbot";
}
