import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const vitePackage = import.meta.resolve("vite/package.json");
const vite = fileURLToPath(new URL("./bin/vite.js", vitePackage));
// pnpm can forward its argument separator as a literal argument to the script.
const args = process.argv.slice(2).filter((argument) => argument !== "--");
execFileSync(process.execPath, [vite, "build", ...args], { stdio: "inherit" });
