/** True for a config on a line of the self-built engine (`pbtb1`). */
export function isPbtbEngine(engine: string | null | undefined): boolean {
  return engine?.startsWith("pbtb") ?? false;
}

// The engine line and the image that runs it. A config on the self-built
// engine launches on its own line and the bot's `runtime` (py/rs) is never read
// for it, so the config's engine names the image instead; a passivbot config
// is prefixed with its major line (`v9`) where it is known.
export function runtimeLabel(rt: string, engine?: string | null): string {
  if (engine && isPbtbEngine(engine)) return `${engine} · pbtb-engine`;
  const image = rt === "rs" ? "rs · pb-runner" : "py · passivbot";
  return engine ? `${engine} · ${image}` : image;
}

/** `sha256:0123456789ab…` -> `0123456789ab`, the length a person compares by eye. */
export function shortDigest(digest: string | null | undefined): string | null {
  if (!digest) return null;
  const hex = digest.includes(":") ? digest.slice(digest.indexOf(":") + 1) : digest;
  return hex.slice(0, 12);
}
