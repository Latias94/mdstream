import { expect, it } from "vitest";
import { parseFlowchart } from "../src/mermaid.js";
import { safeUrl } from "../src/renderer.js";
import { scenarios } from "../src/scenarios.js";

it("only enables finished links to approved schemes", () => {
  expect(safeUrl("HTTPS://example.com", false)).toBe("https://example.com/");
  expect(safeUrl("http://example.com/path", false)).toBe("http://example.com/path");
  expect(safeUrl("mailto:hi@example.com", false)).toBe("mailto:hi@example.com");
  expect(safeUrl("https://example.com", true)).toBeNull();
  for (const url of [null, "", "//example.com", "javascript:alert(1)", "java\tscript:alert(1)", "data:text/html,hello"]) {
    expect(safeUrl(url, false)).toBeNull();
  }
});

it("parses the Mermaid showcase as a labeled flowchart", () => {
  const source = scenarios[0].chunks.join("").split("```mermaid\n")[1]!.split("```")[0]!;
  expect(parseFlowchart(source)).toEqual({ direction: "horizontal", steps: ["Chunks", "Parse", "Render"] });
  expect(parseFlowchart("flowchart TD\nA --> B[Finished]")).toEqual({ direction: "vertical", steps: ["A", "Finished"] });
  expect(parseFlowchart("flowchart LR\n")).toBeNull();
  expect(parseFlowchart("flowchart LR\nA-->B\nB-->A")).toBeNull();
});
