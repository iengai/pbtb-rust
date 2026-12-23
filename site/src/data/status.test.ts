import { describe, expect, it } from "vitest";
import { byStatus, statusOf } from "./status";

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

  it("tells a running bot that is set to off from one that will be kept running", () => {
    expect(statusOf({ enabled: false, phase: "running" })).toBe("leaving");
  });

  it("does not alarm for a bot whose task was never seen", () => {
    expect(statusOf({ enabled: true, phase: null })).toBe("unknown");
    expect(statusOf({ enabled: false, phase: null })).toBe("off");
  });
});

describe("byStatus", () => {
  it("puts working bots first and switched-off ones last, keeping the order within each", () => {
    const bots = [
      { id: "off", enabled: false, phase: "stopped" as const },
      { id: "alarm", enabled: true, phase: "stopped" as const },
      { id: "run-a", enabled: true, phase: "running" as const },
      { id: "new-off", enabled: false, phase: null },
      { id: "run-b", enabled: false, phase: "running" as const },
    ];
    expect(byStatus(bots).map((b) => b.id)).toEqual(["run-a", "run-b", "alarm", "off", "new-off"]);
    expect(bots[0]!.id).toBe("off");
  });
});
