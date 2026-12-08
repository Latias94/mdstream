import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const pkgRoot = fileURLToPath(new URL("../", import.meta.url));
const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));
const crate = join(repoRoot, "mdstream-wasm");
const output = join(pkgRoot, "wasm");
const dist = join(pkgRoot, "dist");
const wasm = join(output, "mdstream_wasm_bg.wasm");

function remapFlags() {
  const home = homedir();
  const cargoHome = process.env.CARGO_HOME ?? join(home, ".cargo");
  const rustupHome = process.env.RUSTUP_HOME ?? join(home, ".rustup");
  const candidates = [
    [repoRoot, "/mdstream"],
    [cargoHome, "/cargo"],
    [rustupHome, "/rustup"],
    [home, "/home"],
  ];
  const seen = new Set();
  const flags = [];
  for (const [source, target] of candidates) {
    if (!source) continue;
    const variants = [source];
    if (existsSync(source)) {
      try {
        variants.push(realpathSync(source));
      } catch {
        // Ignore broken symlink edge cases.
      }
    }
    for (const variant of variants) {
      if (!seen.has(variant)) {
        seen.add(variant);
        flags.push(`--remap-path-prefix=${variant}=${target}`);
      }
    }
  }
  return flags;
}

const env = { ...process.env };
env.RUSTFLAGS = [env.RUSTFLAGS, ...remapFlags()].filter(Boolean).join(" ");

// Clean generated dist/ so incremental builds never retain removed files.
rmSync(dist, { recursive: true, force: true });

// Keep root license texts synchronized into the publishable package directory.
for (const license of ["LICENSE-MIT", "LICENSE-APACHE"]) {
  copyFileSync(join(repoRoot, license), join(pkgRoot, license));
}

execFileSync("wasm-pack", [
  "build", relative(dirname(crate), crate), "--target", "web", "--profile", "wasm-size",
  "--no-pack", "--no-opt", "--out-name", "mdstream_wasm", "--out-dir", relative(crate, output),
], { cwd: dirname(crate), env, stdio: "inherit" });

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

rmSync(join(output, ".gitignore"), { force: true });
const dts = join(output, "mdstream_wasm.d.ts");
const dtsRef = '/// <reference lib="esnext.disposable" />\n';
const dtsContent = readFileSync(dts, "utf8");
if (!dtsContent.startsWith(dtsRef)) {
  writeFileSync(dts, dtsRef + dtsContent);
}
const bytes = readFileSync(wasm);
const text = bytes.toString("latin1");
const forbidden = ["/Users/", "C:\\Users\\", "._agent-scratch", homedir()];
for (const needle of forbidden) {
  if (needle && text.includes(needle)) {
    throw new Error(`Refusing WASM artifact containing host path fragment: ${JSON.stringify(needle)}`);
  }
}

const gzip = gzipSync(bytes, { level: 9 });
const brotli = brotliCompressSync(bytes, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } });
console.log(`${basename(wasm)}: raw ${bytes.length} B, gzip ${gzip.length} B, brotli ${brotli.length} B`);
