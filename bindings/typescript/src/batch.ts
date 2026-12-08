import type { NodeId, Update } from "./types.js";

function compareIds(left: NodeId, right: NodeId): number {
  return left.length - right.length || (left < right ? -1 : Number(left > right));
}

/** Combine consecutive updates from one stream, with the same precedence as Rust's Update::merge. */
export function mergeUpdates(base: Update, next: Update): Update {
  if (next.fullReset) return next;

  const removed = new Set(base.removedNodes);
  const changed = new Set(base.changedNodes);
  const roots = new Set(base.changedRoots);
  const nextChanged = new Set(next.changedNodes);
  for (const id of nextChanged) {
    removed.delete(id);
    changed.add(id);
  }
  for (const id of next.removedNodes) {
    changed.delete(id);
    roots.delete(id);
    removed.add(id);
  }
  for (const id of next.changedRoots) {
    if (!removed.has(id)) roots.add(id);
  }
  const stabilized = new Set([...base.newlyStabilizedRoots, ...next.newlyStabilizedRoots]);
  for (const id of removed) stabilized.delete(id);

  const nextAppended = new Set(next.textAppends.map(({ nodeId }) => nodeId));
  const retained = base.textAppends.filter(({ nodeId }) =>
    !removed.has(nodeId) && (!nextChanged.has(nodeId) || nextAppended.has(nodeId)));
  const textAppends = retained.concat(next.textAppends.filter(({ nodeId }) => !removed.has(nodeId)));

  return {
    changedNodes: [...changed].sort(compareIds),
    removedNodes: [...removed].sort(compareIds),
    changedRoots: [...roots].sort(compareIds),
    newlyStabilizedRoots: [...stabilized].sort(compareIds),
    rootsChanged: base.rootsChanged || next.rootsChanged,
    resourcesChanged: base.resourcesChanged || next.resourcesChanged,
    textAppends,
    pendingRange: next.pendingRange,
    isFinished: base.isFinished || next.isFinished,
    fullReset: base.fullReset,
  };
}
