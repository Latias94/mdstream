import initialize, { WasmMdStream, version } from "../wasm/mdstream_wasm.js";
import type { InitInput } from "../wasm/mdstream_wasm.js";

import { MdStream } from "./stream.js";
import { MdStreamError } from "./types.js";
import type { MdStreamOptions } from "./types.js";

export type WasmSource = InitInput | Promise<InitInput>;

export interface MdStreamRuntime {
  readonly version: string;
  createStream(options?: MdStreamOptions): MdStream;
}

let runtime: Promise<MdStreamRuntime> | undefined;

/** Initialize the shared WASM module. The first call may supply an alternate module source. */
export function initMdstream(wasmSource?: WasmSource): Promise<MdStreamRuntime> {
  runtime ??= loadRuntime(wasmSource).catch((error: unknown) => {
    runtime = undefined;
    throw MdStreamError.from(error, "initialization_failed");
  });
  return runtime;
}

async function loadRuntime(wasmSource?: WasmSource): Promise<MdStreamRuntime> {
  const wasmUrl = new URL("../wasm/mdstream_wasm_bg.wasm", import.meta.url);
  let moduleSource = wasmSource === undefined ? wasmUrl : await wasmSource;
  if (typeof process !== "undefined" && process.versions?.node &&
      moduleSource instanceof URL && moduleSource.protocol === "file:") {
    const nodeFs = "node:fs/promises";
    const { readFile } = await import(/* @vite-ignore */ nodeFs) as typeof import("node:fs/promises");
    moduleSource = await readFile(moduleSource);
  }
  await initialize({ module_or_path: moduleSource });
  return {
    version: version(),
    createStream(options) {
      try {
        return new MdStream(new WasmMdStream(options));
      } catch (error) {
        throw MdStreamError.from(error);
      }
    },
  };
}

export async function createStream(options?: MdStreamOptions): Promise<MdStream> {
  return (await initMdstream()).createStream(options);
}
