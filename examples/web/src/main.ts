import { initMdstream } from "@mdstream/core";
import type { FreshnessKey, MdStream, NodeView, StreamMetrics } from "@mdstream/core";
import { buildMermaidPreview } from "./mermaid.js";
import { renderDocument } from "./renderer.js";
import { scenarios } from "./scenarios.js";
import "./styles.css";

function element<T extends HTMLElement = HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}

const controls = element<HTMLFieldSetElement>("controls");
const scenario = element<HTMLSelectElement>("scenario");
const repair = element<HTMLInputElement>("repair");
const pause = element<HTMLButtonElement>("pause");
const step = element<HTMLButtonElement>("step");
const progress = element("progress");
const status = element("status");
const preview = element("preview");
const source = element("source");
const diagram = element("diagram");
const metricNames = ["pushCalls", "fastPathHits", "parsePasses", "stableRootCount", "liveNodeCount"] as const satisfies (keyof StreamMetrics)[];
const configVersion = "1";
const chunkDelay = 230;

for (const [index, { label }] of scenarios.entries()) scenario.add(new Option(label, String(index)));

async function start() {
  const runtime = await initMdstream();
  let stream = runtime.createStream({ tailRepair: repair.checked });
  let cursor = 0;
  let timer: number | undefined;
  let replaying = false;
  let activeKey: FreshnessKey | null = null;
  let requestGeneration = 0n;
  const chunks = () => scenarios[scenario.selectedIndex]!.chunks;

  function refreshDiagram(node: NodeView | undefined) {
    if (!node) {
      activeKey = null;
      diagram.textContent = "Waiting for a Mermaid block.";
      return;
    }
    if (activeKey?.nodeId === node.id && stream.isFreshnessKeyCurrent(activeKey, configVersion)) return;
    const current = stream;
    const key = current.freshnessKey(node.id, configVersion, String(++requestGeneration));
    if (!key) return;
    activeKey = key;
    diagram.textContent = "Rendering flowchart…";
    void buildMermaidPreview(node.displayText).then((result) => {
      if (stream !== current || activeKey?.requestGeneration !== key.requestGeneration ||
          !current.isFreshnessKeyCurrent(key, configVersion)) return;
      diagram.replaceChildren(result ?? (node.closed ? "Preview supports simple flowchart chains." : "Waiting for more diagram source."));
    });
  }

  function draw() {
    refreshDiagram(renderDocument(stream, preview));
    source.textContent = stream.source();
    const metrics = stream.metrics();
    for (const name of metricNames) element(name).textContent = metrics[name].toLocaleString("en");
    const finished = stream.isFinished();
    status.textContent = finished ? "Finished" : replaying ? "Streaming" : "Paused";
    status.dataset.state = finished ? "done" : replaying ? "active" : "idle";
    pause.textContent = replaying ? "Pause" : "Resume";
    pause.disabled = finished;
    step.disabled = finished;
    const percent = Math.round(cursor / chunks().length * 100);
    progress.setAttribute("aria-valuenow", String(percent));
    progress.style.setProperty("--progress", `${percent}%`);
  }

  function stop() {
    window.clearTimeout(timer);
    replaying = false;
  }

  function advance() {
    const chunk = chunks()[cursor];
    if (chunk === undefined) {
      stream.finish();
      stop();
    } else {
      stream.push(chunk);
      stream.flush();
      cursor += 1;
    }
    draw();
    if (replaying) timer = window.setTimeout(advance, chunkDelay);
  }

  function replay() {
    stop();
    activeKey = null;
    stream.reset();
    cursor = 0;
    replaying = true;
    advance();
  }

  element("version").textContent = `v${runtime.version}`;
  controls.disabled = false;
  element("replay").addEventListener("click", replay);
  scenario.addEventListener("change", replay);
  repair.addEventListener("change", () => {
    const replacement = runtime.createStream({ tailRepair: repair.checked });
    for (const chunk of chunks().slice(0, cursor)) {
      replacement.push(chunk);
      replacement.flush();
    }
    if (stream.isFinished()) replacement.finish();
    stream.dispose();
    stream = replacement;
    activeKey = null;
    draw();
  });
  pause.addEventListener("click", () => {
    if (replaying) {
      stop();
      draw();
    } else {
      replaying = true;
      advance();
    }
  });
  step.addEventListener("click", () => { stop(); advance(); });
  replay();
}

void start().catch((error: unknown) => {
  const message = element("error");
  message.textContent = error instanceof Error ? error.message : String(error);
  message.hidden = false;
  status.textContent = "Unavailable";
});
