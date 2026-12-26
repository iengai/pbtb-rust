import { describe, expect, it, vi } from "vitest";
vi.mock("../auth/oauth", () => ({}));
import { buildOf, inUse } from "./freshBuild";

const page = (dialog: boolean, values: string[]) =>
  ({
    querySelector: () => (dialog ? {} : null),
    querySelectorAll: () => values.map((value) => ({ value })),
  }) as unknown as Document;

describe("buildOf", () => {
  const html = (js: string, css: string) =>
    `<script type="module" crossorigin src="/pbtb-rust/assets/index-${js}.js"></script>
    <link rel="stylesheet" crossorigin href="/pbtb-rust/assets/index-${css}.css">`;
  it("tells builds apart by script or stylesheet", () => {
    expect(buildOf(html("BH2-_k8", "DMi7"))).toBe("/assets/index-BH2-_k8.js /assets/index-DMi7.css");
    expect(buildOf(html("a", "b"))).not.toBe(buildOf(html("a", "c")));
  });
  it("finds none in the dev server's page or an error page", () => {
    expect(buildOf('<script type="module" src="/src/main.tsx"></script>')).toBeNull();
    expect(buildOf("<h1>502</h1>")).toBeNull();
  });
});

describe("inUse", () => {
  it("holds with a dialog open or a field filled", () => {
    expect(inUse(page(true, []))).toBe(true);
    expect(inUse(page(false, ["", "abc"]))).toBe(true);
    expect(inUse(page(false, [""]))).toBe(false);
  });
});
