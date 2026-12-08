import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
const scratch = mkdtempSync(join(tmpdir(), "mdstream-package-"));
try {
  // The build calls this smoke test, so packing here must skip prepack.
  const [{ filename }] = JSON.parse(execFileSync("npm", [
    "pack", "--ignore-scripts", "--json", "--pack-destination", scratch,
  ], { cwd, encoding: "utf8" }));
  const installed = join(scratch, "node_modules", "@mdstream", "core");
  mkdirSync(installed, { recursive: true });
  execFileSync("tar", ["-xzf", join(scratch, filename), "-C", installed, "--strip-components", "1"]);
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
    const raw = "A &amp; B [guide](https://ex";
    stream.push(raw);
    assert.equal(nodes().find(({ kind }) => kind.kind === "text").displayText, "A & B ");
    assert.equal(nodes().find(({ kind }) => kind.kind === "link").kind.pending, true);
    assert.equal(stream.source(), raw);
    stream.finish();
    assert.equal(nodes().some(({ kind }) => kind.kind === "link"), false);
    stream.dispose();
    assert.throws(() => stream.roots(), (error) => error instanceof MdStreamError && error.code === "disposed");
  `], { cwd: scratch, stdio: "inherit" });
  execFileSync(process.execPath, ["--input-type=module", "--eval", `
    import assert from "node:assert/strict";
    import { initMdstream } from "@mdstream/core";

    await assert.rejects(initMdstream(new Uint8Array()), { code: "initialization_failed" });
    const wasm = new URL("./node_modules/@mdstream/core/wasm/mdstream_wasm_bg.wasm", import.meta.url);
    const init = initMdstream(Promise.resolve(wasm));
    assert.equal(init, initMdstream());
    const stream = (await init).createStream();
    stream.push("# Custom WASM source");
    assert.equal(stream.getPlainText(stream.roots()[0]), "Custom WASM source");
    stream.dispose();
  `], { cwd: scratch, stdio: "inherit" });
  console.log(`Package smoke test passed (${filename}).`);
} finally {
  rmSync(scratch, { recursive: true, force: true });
}
