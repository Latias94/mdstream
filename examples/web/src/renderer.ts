import type { MdStream, NodeId, NodeView, TableAlignment } from "@mdstream/core";

export function safeUrl(value: string | null, pending: boolean): string | null {
  if (pending || !value) return null;
  try {
    const url = new URL(value);
    return ["https:", "http:", "mailto:"].includes(url.protocol) ? url.href : null;
  } catch {
    return null;
  }
}

export function renderDocument(stream: MdStream, target: HTMLElement): NodeView | undefined {
  let mermaid: NodeView | undefined;
  const fragment = document.createDocumentFragment();
  fragment.append(...stream.roots().map((id) => render(id)));
  target.replaceChildren(fragment);
  return mermaid;

  function render(id: NodeId, table: readonly TableAlignment[] = [], inHead = false, tight = false): Node {
    const node = stream.getNode(id);
    if (!node) return document.createDocumentFragment();
    const { kind, displayText } = node;
    const children = () => node.children.map((child) => render(
      child, kind.kind === "table" ? kind.alignments : table, inHead || kind.kind === "tableHead",
      kind.kind === "list" ? kind.tight : kind.kind === "listItem" && tight,
    ));
    const wrap = <T extends HTMLElement>(tag: string, content: (Node | string)[] = children()): T => {
      const element = document.createElement(tag);
      element.append(...content);
      return element as T;
    };

    switch (kind.kind) {
      case "text": return document.createTextNode(displayText);
      case "paragraph": return tight ? wrap("span") : wrap("p");
      case "heading": return wrap(`h${kind.level}`);
      case "emphasis": return wrap("em");
      case "strong": return wrap("strong");
      case "strikethrough": return wrap("del");
      case "inlineCode": return wrap("code", [displayText]);
      case "codeBlock": {
        if (node.isMermaid) mermaid ??= node;
        const block = wrap("div", []);
        block.className = "code-block";
        block.dataset.closed = String(node.closed);
        const label = wrap("div", [node.codeLanguage ?? "text"]);
        label.className = "code-label";
        block.append(label, wrap("pre", [wrap("code", [displayText])]));
        return block;
      }
      case "link": {
        const url = safeUrl(kind.destination, kind.pending);
        if (!url) {
          const label = wrap("span");
          if (kind.pending) label.className = "pending-link";
          return label;
        }
        const link = wrap<HTMLAnchorElement>("a");
        link.href = url;
        if (kind.title) link.title = kind.title;
        return link;
      }
      case "image": {
        const url = safeUrl(kind.destination, kind.pending);
        if (!url) return wrap("span", [displayText]);
        const image = document.createElement("img");
        image.loading = "lazy";
        image.src = url;
        image.alt = displayText;
        if (kind.title) image.title = kind.title;
        return image;
      }
      case "list": {
        if (!kind.ordered) return wrap("ul");
        const list = wrap<HTMLOListElement>("ol");
        if (kind.start !== null) list.start = kind.start;
        return list;
      }
      case "listItem": {
        const item = wrap("li");
        if (kind.checked !== null) {
          const checkbox = document.createElement("input");
          checkbox.type = "checkbox";
          checkbox.disabled = true;
          checkbox.checked = kind.checked;
          item.prepend(checkbox, " ");
        }
        return item;
      }
      case "blockQuote": {
        const quote = wrap("blockquote");
        if (kind.style !== "plain") {
          quote.className = "alert";
          quote.prepend(wrap("strong", [kind.style[0]!.toUpperCase() + kind.style.slice(1)]));
        }
        return quote;
      }
      case "table": return wrap("div", [wrap("table")]);
      case "tableHead": return wrap("thead");
      case "tableBody": return wrap("tbody");
      case "tableRow": return wrap("tr");
      case "tableCell": {
        const cell = wrap(inHead ? "th" : "td");
        const align = table[kind.column];
        if (align && align !== "none") cell.style.textAlign = align;
        return cell;
      }
      case "thematicBreak": return document.createElement("hr");
      case "hardBreak": return document.createElement("br");
      case "softBreak": return document.createTextNode("\n");
      case "html": return wrap(kind.block ? "pre" : "code", [displayText]);
      case "math": return wrap(kind.display ? "pre" : "code", [displayText]);
      case "footnoteReference": return wrap("sup", [`[${kind.label}]`]);
      case "citationReference": return wrap("span", [`[${kind.key}]`]);
      case "footnoteDefinition": case "citationDefinition": return wrap("aside");
      case "custom": return wrap("section", kind.opaque ? [displayText] : children());
    }
  }
}
