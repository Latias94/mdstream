# Streaming Markdown showcase

From the repository root, run the following commands.

```sh
pnpm install
pnpm --filter @mdstream/core build
pnpm --filter @mdstream/example-web dev
```

Select a scenario to replay it. Pause and step through chunks to inspect changes,
then toggle **Tail repair** to compare provisional formatting at the same input
position. The Issue #3 scenario exposes a closed fence while its list is open.

The preview walks the stream's node tree, using `displayText` for leaf nodes.
The Mermaid panel renders simple flowchart chains and checks a `FreshnessKey`
before publishing each async result.

To build and exercise the production app under `/subpath/`, run this command.

```sh
pnpm --filter @mdstream/example-web test:e2e
```
