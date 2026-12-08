# @mdstream/core

Stream Markdown into a typed document tree in browsers and Node.js 20+. Each
stream owns one document and runs the Rust `mdstream` parser in WebAssembly.

```sh
npm install @mdstream/core
```

```ts
import { createStream } from "@mdstream/core";

const stream = await createStream({ tailRepair: true });
try {
  stream.push("# *Hello*\n\nA &amp; B\n");
  stream.finish();
  for (const id of stream.roots()) {
    console.log(stream.getPlainText(id));
  }
} finally {
  stream.dispose();
}
```

- `push`, `flush`, `finish`, and `reset` return `Update` objects. Use
  `mergeUpdates` to combine consecutive updates before rendering.
- `update.newlyStabilizedRoots` lists roots that just became stable. Use it to
  append to scrollback, with `changedRoots` for later semantic corrections.
- Walk `roots()` and each node's `children`. Use `displayText` for decoded text
  and container-stripped code. Node and resource IDs and revisions are decimal
  strings, and ranges are UTF-8 byte offsets into `source()`.
- Tail repair affects provisional display and preserves canonical source. Keep
  links with `kind.pending` inert. `finish()` projects the final Markdown.
- Capture `freshnessKey()` before starting async work. Check
  `isFreshnessKeyCurrent()` and your latest request generation before publishing.
- Failures are `MdStreamError` instances. A limit error includes `limitKind`,
  `limit`, and `actual` and leaves the document intact.

Use `await initMdstream(wasmSource)` to initialize from packaged bytes, a compiled
`WebAssembly.Module`, or a custom URL. The runtime can create independent streams
synchronously once initialized.
