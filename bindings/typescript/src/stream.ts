/// <reference lib="esnext.disposable" />

import type { WasmMdStream } from "../wasm/mdstream_wasm.js";
import { mergeUpdates } from "./batch.js";
import { MdStreamError } from "./types.js";
import type {
  ByteRange, FreshnessKey, NodeId, NodeView, ResourceId, ResourceView, StreamMetrics, Update,
} from "./types.js";

function isHighSurrogate(codeUnit: number): boolean {
  return codeUnit >= 0xd800 && codeUnit <= 0xdbff;
}

export class MdStream implements Disposable {
  #stream: WasmMdStream | undefined;
  #pendingSurrogate = "";

  /** Create streams via the initialized runtime. */
  constructor(stream: WasmMdStream) {
    this.#stream = stream;
  }

  #call<T>(operation: (stream: WasmMdStream) => T): T {
    if (!this.#stream) throw new MdStreamError("disposed", "MdStream has been disposed");
    try {
      return operation(this.#stream);
    } catch (error) {
      throw MdStreamError.from(error);
    }
  }

  dispose(): void {
    this.#pendingSurrogate = "";
    this.#stream?.free();
    this.#stream = undefined;
  }

  [Symbol.dispose](): void { this.dispose(); }

  push(chunk: string): Update {
    return this.#call((stream) => {
      const combined = this.#pendingSurrogate.length > 0 ? this.#pendingSurrogate + chunk : chunk;
      if (combined.length === 0) {
        return stream.push("");
      }
      const lastCodeUnit = combined.charCodeAt(combined.length - 1);
      if (isHighSurrogate(lastCodeUnit)) {
        const prefix = combined.slice(0, -1);
        const held = combined.slice(-1);
        if (prefix.length === 0) {
          if (stream.isFinished()) {
            // Preserve finished rejection semantics immediately.
            return stream.push(held);
          }
          this.#pendingSurrogate = held;
          return {
            changedNodes: [],
            removedNodes: [],
            changedRoots: [],
            newlyStabilizedRoots: [],
            rootsChanged: false,
            resourcesChanged: false,
            textAppends: [],
            pendingRange: stream.pendingRange(),
            isFinished: false,
            fullReset: false,
          };
        }
        const update = stream.push(prefix);
        this.#pendingSurrogate = held;
        return update;
      }
      const update = stream.push(combined);
      this.#pendingSurrogate = "";
      return update;
    });
  }

  flush(): Update { return this.#call((stream) => stream.flush()); }

  finish(): Update {
    return this.#call((stream) => {
      if (this.#pendingSurrogate.length > 0) {
        const prefixUpdate = stream.push(this.#pendingSurrogate);
        this.#pendingSurrogate = "";
        return mergeUpdates(prefixUpdate, stream.finish());
      }
      return stream.finish();
    });
  }

  reset(): Update {
    return this.#call((stream) => {
      this.#pendingSurrogate = "";
      return stream.reset();
    });
  }

  roots(): NodeId[] { return this.#call((stream) => stream.roots()); }
  source(): string { return this.#call((stream) => stream.source()); }
  pendingSource(): string { return this.#call((stream) => stream.pendingSource()); }
  pendingRange(): ByteRange { return this.#call((stream) => stream.pendingRange()); }
  projectionCursor(): number { return this.#call((stream) => stream.projectionCursor()); }
  isFinished(): boolean { return this.#call((stream) => stream.isFinished()); }
  sessionGeneration(): string { return this.#call((stream) => stream.sessionGeneration()); }
  getNode(id: NodeId): NodeView | null { return this.#call((stream) => stream.getNode(id)); }
  getPlainText(id: NodeId): string | undefined { return this.#call((stream) => stream.getPlainText(id)); }
  getResource(id: ResourceId): ResourceView | null { return this.#call((stream) => stream.getResource(id)); }
  metrics(): StreamMetrics { return this.#call((stream) => stream.metrics()); }

  freshnessKey(nodeId: NodeId, processorConfigVersion: string, requestGeneration: string): FreshnessKey | null {
    return this.#call((stream) => stream.freshnessKey(nodeId, processorConfigVersion, requestGeneration));
  }

  isFreshnessKeyCurrent(key: FreshnessKey, processorConfigVersion: string): boolean {
    return this.#call((stream) => stream.isFreshnessKeyCurrent(key, processorConfigVersion));
  }
}
