import type { WasmMdStream } from "../wasm/mdstream_wasm.js";
import { MdStreamError } from "./types.js";
import type {
  ByteRange, FreshnessKey, NodeId, NodeView, ResourceId, ResourceView, StreamMetrics, Update,
} from "./types.js";

export class MdStream implements Disposable {
  #stream: WasmMdStream | undefined;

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
    this.#stream?.free();
    this.#stream = undefined;
  }

  [Symbol.dispose](): void { this.dispose(); }
  push(chunk: string): Update { return this.#call((stream) => stream.push(chunk)); }
  flush(): Update { return this.#call((stream) => stream.flush()); }
  finish(): Update { return this.#call((stream) => stream.finish()); }
  reset(): Update { return this.#call((stream) => stream.reset()); }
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
