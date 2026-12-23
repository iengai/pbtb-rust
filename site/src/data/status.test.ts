import { describe, expect, it } from "vitest";
import { statusOf } from "./status";

describe("statusOf", () => {
  it("raises an alarm only for a stopped bot that was asked to run", () => {
    expect(statusOf({ enabled: true, phase: "stopped" })).toBe("alarm");
    expect(statusOf({ enabled: false, phase: "stopped" })).toBe("off");
  });

  it("follows the task's phase while there is one", () => {
    expect(statusOf({ enabled: true, phase: "starting" })).toBe("starting");
    expect(statusOf({ enabled: false, phase: "stopping" })).toBe("stopping");
    expect(statusOf({ enabled: true, phase: "running" })).toBe("running");
  });

  it("does not alarm for a bot whose task was never seen", () => {
    expect(statusOf({ enabled: true, phase: null })).toBe("unknown");
    expect(statusOf({ enabled: false, phase: null })).toBe("off");
  });
});
