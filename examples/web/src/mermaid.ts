interface Flowchart {
  direction: "horizontal" | "vertical";
  steps: string[];
}

// The showcase renders simple Mermaid flowchart chains using native DOM elements.
export function parseFlowchart(source: string): Flowchart | null {
  const [header, ...links] = source.trim().split("\n").map((line) => line.trim()).filter(Boolean);
  const direction = /^flowchart\s+(LR|TD|TB)$/.exec(header ?? "")?.[1];
  if (!direction || links.length === 0) return null;

  const labels = new Map<string, string>();
  const steps: string[] = [];
  for (const line of links) {
    const edge = /^(\w+)(?:\[([^\]]+)\])?\s*-->\s*(\w+)(?:\[([^\]]+)\])?$/.exec(line);
    if (!edge) return null;
    const [, from, fromLabel, to, toLabel] = edge;
    if (!from || !to || (steps.length && steps.at(-1) !== from) || from === to || steps.includes(to)) return null;
    if (steps.length === 0) steps.push(from);
    steps.push(to);
    if (fromLabel) labels.set(from, fromLabel);
    if (toLabel) labels.set(to, toLabel);
  }
  return { direction: direction === "LR" ? "horizontal" : "vertical", steps: steps.map((id) => labels.get(id) ?? id) };
}

export async function buildMermaidPreview(source: string): Promise<HTMLElement | null> {
  await new Promise((resolve) => setTimeout(resolve, 280));
  const chart = parseFlowchart(source);
  if (!chart) return null;
  const diagram = document.createElement("ol");
  diagram.className = `flowchart ${chart.direction}`;
  for (const label of chart.steps) {
    const step = document.createElement("li");
    step.textContent = label;
    diagram.append(step);
  }
  return diagram;
}
