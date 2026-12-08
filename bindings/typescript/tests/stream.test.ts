import { afterEach, beforeAll, expect, it } from "vitest";
import { createStream, initMdstream, MdStreamError, mergeUpdates } from "../src/index.js";
import type { MdStream, MdStreamOptions, MdStreamRuntime, NodeId, NodeView } from "../src/index.js";

let runtime: MdStreamRuntime;
const streams: MdStream[] = [];

beforeAll(async () => { runtime = await initMdstream(); });
afterEach(() => { for (const stream of streams.splice(0)) stream.dispose(); });

function open(options?: MdStreamOptions): MdStream {
  const stream = runtime.createStream(options);
  streams.push(stream);
  return stream;
}

function nodes(stream: MdStream, ids: NodeId[] = stream.roots()): NodeView[] {
  return ids.flatMap((id) => {
    const node = stream.getNode(id)!;
    return [node, ...nodes(stream, node.children)];
  });
}

it("exposes Issue #3's closed nested code block before the stream finishes", () => {
  const stream = open();
  stream.push("- one:\n\n  ```cpp\n  x\n");
  const before = nodes(stream).find((node) => node.kind.kind === "codeBlock")!;
  expect(before.closed).toBe(false);
  const update = stream.push("  ```\n");
  const code = stream.getNode(before.id)!;
  expect(update.changedNodes).toContain(code.id);
  expect(stream.isFinished()).toBe(false);
  expect(code).toMatchObject({ closed: true, stability: "provisional", displayText: "x\n",
    codeLanguage: "cpp", isMermaid: false, kind: { kind: "codeBlock", info: "cpp",
      syntax: { kind: "fenced", marker: "backtick", length: 3 } } });
});

it("resolves entities and exposes formatted heading children for recursive rendering", () => {
  const stream = open();
  stream.push("# *hello*\n\nA &amp; B");
  const [heading, emphasis, headingText, paragraph, bodyText] = nodes(stream);
  expect(heading).toMatchObject({ kind: { kind: "heading", level: 1 }, children: [emphasis!.id] });
  expect(emphasis).toMatchObject({ kind: { kind: "emphasis" }, children: [headingText!.id] });
  expect(headingText?.displayText).toBe("hello");
  expect(bodyText?.displayText).toBe("A & B");
  expect(stream.getPlainText(paragraph!.id)).toBe("A & B");
  expect(stream.getNode("0")).toBeNull();
  expect(stream.getResource("0")).toBeNull();
  expect(stream.getPlainText("0")).toBeUndefined();
});

it.each([true, { linkMode: "pendingNode" }, { linkMode: "textOnly" }] as const)(
  "provisionally repairs an unfinished link with %j and clears the repair on finish", (tailRepair) => {
    const stream = open({ tailRepair });
    const raw = "Read [the guide](https://par";
    stream.push(raw);
    const link = nodes(stream).find((node) => node.kind.kind === "link");
    if (typeof tailRepair === "object" && tailRepair.linkMode === "textOnly") {
      expect(link).toBeUndefined();
    } else {
      expect(link).toMatchObject({ displayText: "the guide", kind: {
        pending: true, destination: null, resource: null, referenceLabel: null, title: null,
      } });
    }
    expect(stream.getPlainText(stream.roots()[0]!)).toBe("Read the guide");
    expect(stream.source()).toBe(raw);
    expect(stream.finish().isFinished).toBe(true);
    expect(nodes(stream).some((node) => node.kind.kind === "link")).toBe(false);
    expect(stream.getPlainText(stream.roots()[0]!)).toBe(raw);
    expect(stream.source()).toBe(raw);
  },
);

it("round-trips full-width freshness generations and rejects stale or numeric tokens", () => {
  const stream = open();
  stream.push("```mermaid\nflowchart LR\nA");
  const id = stream.roots()[0]!;
  const config = "9007199254740993";
  const request = "18446744073709551615";
  const key = stream.freshnessKey(id, config, request)!;
  expect(stream.getNode(id)).toMatchObject({ isMermaid: true, inputRevision: key.inputRevision });
  expect(key).toMatchObject({ nodeId: id, sessionGeneration: "1", processorConfigVersion: config,
    requestGeneration: request });
  expect(stream.isFreshnessKeyCurrent(key, config)).toBe(true);
  expect(stream.isFreshnessKeyCurrent(key, "9007199254740992")).toBe(false);
  expect(() => stream.isFreshnessKeyCurrent({ ...key, requestGeneration: 1 as never }, config))
    .toThrow(expect.objectContaining({ code: "invalid_freshness_key" }));
  stream.push(" --> B\n");
  expect(stream.isFreshnessKeyCurrent(key, config)).toBe(false);
  const next = stream.freshnessKey(id, config, request)!;
  expect(stream.isFreshnessKeyCurrent(next, config)).toBe(true);
  expect(stream.reset().fullReset).toBe(true);
  expect(stream.sessionGeneration()).toBe("2");
  expect(stream.isFreshnessKeyCurrent(next, config)).toBe(false);
  expect(stream.freshnessKey("0", config, request)).toBeNull();
});

it("handles custom blocks and follows string resource references", () => {
  const stream = open({ customBlocks: [{ name: "thinking", kind: "tag", opaque: false }] });
  stream.push('<thinking level="short">\n**Ideas**\n</thinking>\n\n[guide][docs]\n\n[docs]: https://example.com');
  stream.finish();
  const custom = stream.getNode(stream.roots()[0]!)!;
  expect(custom).toMatchObject({ closed: true, kind: {
    kind: "custom", name: "thinking", opaque: false, attributes: { level: "short" },
  } });
  expect(stream.getPlainText(custom.id)).toBe("Ideas");
  const link = nodes(stream).find((node) => node.kind.kind === "link")!;
  if (link.kind.kind !== "link" || link.kind.resource === null) throw new Error("Missing link resource");
  expect(link.kind.resource).toMatch(/^\d+$/);
  expect(stream.getResource(link.kind.resource)).toMatchObject({ id: link.kind.resource,
    version: expect.stringMatching(/^\d+$/), kind: { kind: "link", destination: "https://example.com", title: null } });
});

it("reports transactional limits and byte offsets with multi-byte text", () => {
  const stream = open({ limits: { maxSourceBytes: 5 } });
  stream.push("🦀");
  const node = nodes(stream).find((node) => node.kind.kind === "text")!;
  expect(node).toMatchObject({ source: { start: 0, end: 4 }, body: { start: 0, end: 4 }, displayText: "🦀" });
  const metrics = stream.metrics();
  expect(() => stream.push("é")).toThrow(expect.objectContaining({ code: "limit_exceeded",
    limitKind: "max_source_bytes", limit: 5, actual: 6 }));
  expect(stream.source()).toBe("🦀");
  expect(stream.metrics()).toEqual(metrics);
  expect(stream.getNode(node.id)).toEqual(node);
  stream.push("!");
  expect(stream.projectionCursor()).toBe(5);
  expect(stream.pendingRange()).toEqual({ start: 5, end: 5 });
  expect(stream.pendingSource()).toBe("");
  expect(stream.getPlainText(stream.roots()[0]!)).toBe("🦀!");
});

it("merges real source appends and drops them on a subsequent reprojection", () => {
  const stream = open();
  const first = stream.push("a");
  const second = stream.push("b");
  const batch = mergeUpdates(first, second);
  expect(batch.rootsChanged).toBe(true);
  expect(batch.textAppends).toEqual([{ nodeId: second.changedNodes[0], range: { start: 1, end: 2 } }]);
  expect(mergeUpdates(batch, stream.push(".")).textAppends).toEqual([]);
});

it("reports stable roots once even when a late definition changes them", () => {
  const stream = open();
  const first = stream.push("# Title\n\n[guide][docs]\n");
  const [title, guide] = stream.roots();
  expect(first.newlyStabilizedRoots).toEqual([title]);
  expect(stream.getNode(guide!)?.stability).toBe("provisional");

  const promotion = stream.push("\n# Witness\n");
  expect(promotion.newlyStabilizedRoots).toEqual([guide]);
  expect(stream.getNode(guide!)?.stability).toBe("stable");
  const correction = stream.push("\n[docs]: /guide\n");
  expect(correction.changedRoots).toContain(guide);
  expect(correction.changedNodes).toContain(guide);
  expect(correction.newlyStabilizedRoots).toEqual([]);

  const finish = stream.finish();
  expect(finish.newlyStabilizedRoots).toEqual(stream.roots().slice(2));
  const batch = [promotion, correction, finish].reduce(mergeUpdates, first);
  expect(batch.newlyStabilizedRoots).toEqual(stream.roots());
  expect(stream.finish().newlyStabilizedRoots).toEqual([]);
  const reset = stream.reset();
  expect(reset.newlyStabilizedRoots).toEqual([]);
  expect(mergeUpdates(batch, reset).newlyStabilizedRoots).toEqual([]);
});

it("guards disposed streams and keeps independent streams alive", async () => {
  expect(runtime.version).toBe("0.4.0");
  const first = await createStream();
  const second = open();
  first.push("foo");
  first[Symbol.dispose]();
  first.dispose();
  expect(() => first.roots()).toThrow(MdStreamError);
  expect(() => first.push("bar")).toThrow(expect.objectContaining({ code: "disposed" }));
  expect(second.source()).toBe("");
  second.finish();
  expect(() => second.push("later")).toThrow(expect.objectContaining({ code: "finished" }));
});

it("rejects invalid options and decimal IDs with structured errors", () => {
  for (const options of [{ limits: { maxDepth: -1 } }, { tailRepair: [] }, { limits: [] }, { unexpected: true }]) {
    expect(() => open(options as MdStreamOptions)).toThrow(expect.objectContaining({ code: "invalid_options" }));
  }
  expect(() => open({ customBlocks: [{ name: "3wrong", kind: "tag", opaque: true }] }))
    .toThrow(expect.objectContaining({ code: "invalid_custom_block" }));
  const stream = open();
  expect(() => stream.getNode("18446744073709551616")).toThrow(expect.objectContaining({ code: "invalid_decimal" }));
  expect(() => stream.getResource("+42")).toThrow(expect.objectContaining({ code: "invalid_decimal" }));
});

it("buffers split UTF-16 surrogate pairs across JS string pushes", () => {
  const stream = open();
  const crab = "🦀";
  expect(crab.length).toBe(2);
  stream.push("hi ");
  expect(stream.push(crab[0]!).newlyStabilizedRoots).toEqual([]);
  stream.push(`${crab[1]}!`);
  stream.finish();
  expect(stream.source()).toBe("hi 🦀!");
  expect(stream.projectionCursor()).toBe(8);
  expect(stream.getPlainText(stream.roots()[0]!)).toBe("hi 🦀!");
});
