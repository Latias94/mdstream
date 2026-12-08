import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
const scratch = mkdtempSync(join(tmpdir(), "mdstream-package-"));

function runNpm(args, options) {
  const execPath = process.env.npm_execpath;
  if (execPath && /\.(?:c|m)?js$/i.test(execPath) && existsSync(execPath)) {
    return execFileSync(process.execPath, [execPath, ...args], options);
  }
  const bundledCli = join(dirname(process.execPath), "node_modules", "npm", "bin", "npm-cli.js");
  if (existsSync(bundledCli)) {
    return execFileSync(process.execPath, [bundledCli, ...args], options);
  }
  if (process.platform === "win32") {
    return execFileSync("npm.cmd", args, { ...options, shell: true });
  }
  return execFileSync("npm", args, options);
}

try {
  // The build calls this smoke test, so packing here must skip prepack.
  const [packInfo] = JSON.parse(runNpm([
    "pack", "--ignore-scripts", "--json", "--pack-destination", scratch,
  ], { cwd, encoding: "utf8" }));
  const { filename, files = [] } = packInfo;
  const packedPaths = new Set(files.map((entry) => entry.path));
  for (const required of [
    "package.json",
    "README.md",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "dist/index.js",
    "dist/index.d.ts",
    "wasm/mdstream_wasm.js",
    "wasm/mdstream_wasm_bg.wasm",
  ]) {
    assert.ok(packedPaths.has(required), `packed tarball missing required file: ${required}`);
  }
  for (const forbiddenLegacy of [
    "dist/engine.js",
    "dist/store.js",
    "dist/processors.js",
    "dist/views.js",
  ]) {
    assert.ok(!packedPaths.has(forbiddenLegacy), `packed tarball contains stale legacy file: ${forbiddenLegacy}`);
  }

  const installed = join(scratch, "node_modules", "@mdstream", "core");
  mkdirSync(installed, { recursive: true });
  execFileSync("tar", ["-xzf", join(scratch, filename), "-C", installed, "--strip-components", "1"]);

  // Scan every packed file (including the WASM binary) for leaked host paths.
  const forbiddenPaths = ["/Users/", "C:\\Users\\", "._agent-scratch", homedir()].filter(Boolean);
  for (const relPath of packedPaths) {
    const content = readFileSync(join(installed, relPath)).toString("latin1");
    for (const needle of forbiddenPaths) {
      assert.ok(
        !content.includes(needle),
        `packed file ${relPath} contains leaked host path fragment ${JSON.stringify(needle)}`,
      );
    }
  }

  // Verify consumer TypeScript compilation under common ES2022 + DOM settings without skipLibCheck.
  const tscBin = join(cwd, "node_modules", "typescript", "bin", "tsc");
  if (existsSync(tscBin)) {
    const consumerFile = join(scratch, "consumer.ts");
    writeFileSync(consumerFile, `
      import { createStream, initMdstream, mergeUpdates } from "@mdstream/core";
      export async function check(): Promise<string> {
        const runtime = await initMdstream();
        const stream = await createStream({ tailRepair: true });
        const u1 = stream.push("hello ");
        const u2 = stream.push("world");
        const merged = mergeUpdates(u1, u2);
        stream.dispose();
        return runtime.version + String(merged.newlyStabilizedRoots.length);
      }
    `);
    execFileSync(process.execPath, [
      tscBin, "--noEmit", "--strict", "--target", "ES2022", "--module", "NodeNext",
      "--moduleResolution", "NodeNext", "--lib", "ES2022,DOM", consumerFile,
    ], { cwd: scratch, stdio: "inherit" });
  }

  execFileSync(process.execPath, ["--input-type=module", "--eval", `
    import assert from "node:assert/strict";
    import { createStream, initMdstream, MdStreamError } from "@mdstream/core";

    const { version } = await initMdstream();
    assert.match(version, /^\\d+\\.\\d+\\.\\d+/);
    const stream = await createStream({ tailRepair: true });
    function* walk(ids) {
      for (const id of ids) {
        const node = stream.getNode(id);
        yield node;
        yield* walk(node.children);
      }
    }
    const nodes = () => [...walk(stream.roots())];
    stream.push("- one:\\n\\n  \u0060\u0060\u0060cpp\\n  x\\n  \u0060\u0060\u0060\\n");
    const code = nodes().find(({ kind }) => kind.kind === "codeBlock");
    assert.equal(stream.isFinished(), false);
    assert.equal(code.closed, true);
    assert.equal(code.displayText, "x\\n");
    const key = stream.freshnessKey(code.id, "9007199254740993", "18446744073709551615");
    assert.equal(key.processorConfigVersion, "9007199254740993");
    assert.equal(key.requestGeneration, "18446744073709551615");
    assert.equal(stream.isFreshnessKeyCurrent(key, key.processorConfigVersion), true);

    stream.reset();
    assert.equal(stream.isFreshnessKeyCurrent(key, key.processorConfigVersion), false);

    // Split UTF-16 surrogate pair across two push() calls must preserve exact emoji bytes.
    const crab = "🦀";
    stream.push(crab[0]);
    stream.push(crab[1]);
    assert.equal(stream.source(), crab);
    assert.equal(stream.projectionCursor(), 4);

    stream.reset();
    const raw = "A &amp; B [guide](https://ex";
    stream.push(raw);
    assert.equal(nodes().find(({ kind }) => kind.kind === "text").displayText, "A & B ");
    assert.equal(nodes().find(({ kind }) => kind.kind === "link").kind.pending, true);
    assert.equal(stream.source(), raw);
    const finish = stream.finish();
    assert.deepEqual(finish.newlyStabilizedRoots, stream.roots());
    assert.equal(nodes().some(({ kind }) => kind.kind === "link"), false);
    stream.dispose();
    assert.throws(() => stream.roots(), (error) => error instanceof MdStreamError && error.code === "disposed");
  `], { cwd: scratch, stdio: "inherit" });

  // Verify custom WASM source works with BOTH URL object and file:// string in Node.
  execFileSync(process.execPath, ["--input-type=module", "--eval", `
    import assert from "node:assert/strict";
    import { initMdstream } from "@mdstream/core";

    await assert.rejects(initMdstream(new Uint8Array()), { code: "initialization_failed" });
    const wasm = new URL("./node_modules/@mdstream/core/wasm/mdstream_wasm_bg.wasm", import.meta.url);
    const init = initMdstream(wasm.href);
    assert.equal(init, initMdstream());
    const stream = (await init).createStream();
    stream.push("# Custom file URL string");
    assert.equal(stream.getPlainText(stream.roots()[0]), "Custom file URL string");
    stream.dispose();
  `], { cwd: scratch, stdio: "inherit" });
  console.log(`Package smoke test passed (${filename}).`);
} finally {
  rmSync(scratch, { recursive: true, force: true });
}
