import { expect, it } from "vitest";
import { mergeUpdates } from "../src/batch.js";
import type { Update } from "../src/types.js";

function update(fields: Partial<Update> = {}): Update {
  return {
    changedNodes: [], removedNodes: [], changedRoots: [], textAppends: [], rootsChanged: false,
    newlyStabilizedRoots: [],
    resourcesChanged: false, fullReset: false, isFinished: false, pendingRange: { start: 0, end: 0 },
    ...fields,
  };
}

it("preserves cumulative flags, uses the latest range, and sorts unique IDs numerically", () => {
  const large = "18446744073709551615";
  const base = update({ rootsChanged: true, changedNodes: [large, "10", "10"], changedRoots: ["10"],
    newlyStabilizedRoots: [large, "10", "10"] });
  const next = update({ changedNodes: ["2", "10"], resourcesChanged: true, changedRoots: ["2", "2"],
    newlyStabilizedRoots: ["10", "2", "2"],
    pendingRange: { start: 3, end: 5 }, isFinished: true });
  const merged = mergeUpdates(mergeUpdates(base, next), update());
  expect(merged).toEqual(update({
    changedNodes: ["2", "10", large], changedRoots: ["2", "10"], rootsChanged: true,
    newlyStabilizedRoots: ["2", "10", large],
    resourcesChanged: true, isFinished: true,
  }));
  expect(mergeUpdates(base, next).pendingRange).toEqual({ start: 3, end: 5 });
  expect(base.changedNodes).toEqual([large, "10", "10"]);
});

it("drops superseded appends while retaining consecutive and unrelated appends", () => {
  const append = (nodeId: string, start: number) => ({ nodeId, range: { start, end: start + 1 } });
  const base = update({ changedNodes: ["1", "2", "3", "4"], changedRoots: ["1", "3"],
    newlyStabilizedRoots: ["1", "3"],
    textAppends: [append("1", 0), append("2", 1), append("3", 2), append("4", 3)] });
  const next = update({ changedNodes: ["1", "2"], removedNodes: ["3", "3"], changedRoots: ["3"],
    newlyStabilizedRoots: ["3"],
    textAppends: [append("2", 4), append("3", 5)] });
  expect(mergeUpdates(base, next)).toMatchObject({
    changedNodes: ["1", "2", "4"], removedNodes: ["3"], changedRoots: ["1"],
    newlyStabilizedRoots: ["1"],
    textAppends: [append("2", 1), append("4", 3), append("2", 4)],
  });
});

it("replaces a batch on reset, then retains the reset flag and permits revived IDs", () => {
  const reset = update({ fullReset: true, changedRoots: ["1"], removedNodes: ["2"] });
  const base = update({ changedNodes: ["9"], newlyStabilizedRoots: ["9"], resourcesChanged: true,
    isFinished: true });
  expect(mergeUpdates(base, reset)).toEqual(reset);
  const nextSession = mergeUpdates(reset, update({ changedNodes: ["2"], newlyStabilizedRoots: ["2"] }));
  expect(nextSession).toEqual(update({
    fullReset: true, changedRoots: ["1"], changedNodes: ["2"],
    newlyStabilizedRoots: ["2"],
  }));
  expect(mergeUpdates(base, nextSession)).toEqual(nextSession);
});
