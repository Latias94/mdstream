import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync, renameSync, rmSync } from "node:fs";
import { basename, dirname, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const crate = fileURLToPath(new URL("../../../mdstream-wasm", import.meta.url));
const output = fileURLToPath(new URL("../wasm", import.meta.url));
const wasm = `${output}/mdstream_wasm_bg.wasm`;
execFileSync("wasm-pack", [
  "build", relative(dirname(crate), crate), "--target", "web", "--profile", "wasm-size",
  "--no-pack", "--no-opt", "--out-name", "mdstream_wasm", "--out-dir", relative(crate, output),
], { cwd: dirname(crate), stdio: "inherit" });

const optimizer = spawnSync("wasm-opt", ["--version"]);
if (optimizer.error?.code === "ENOENT") {
  console.log("wasm-opt is unavailable; using the wasm-size build.");
} else {
  if (optimizer.error) throw optimizer.error;
  const optimized = `${wasm}.opt`;
  try {
    execFileSync("wasm-opt", [
      "-Oz", "--enable-bulk-memory", "--enable-nontrapping-float-to-int", wasm, "-o", optimized,
    ], { stdio: "inherit" });
    renameSync(optimized, wasm);
  } finally {
    rmSync(optimized, { force: true });
  }
}

rmSync(`${output}/.gitignore`, { force: true });
const bytes = readFileSync(wasm);
const gzip = gzipSync(bytes, { level: 9 });
const brotli = brotliCompressSync(bytes, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } });
console.log(`${basename(wasm)}: raw ${bytes.length} B, gzip ${gzip.length} B, brotli ${brotli.length} B`);
