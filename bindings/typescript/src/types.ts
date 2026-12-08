/** Decimal u64 strings scoped to the current stream session. */
export type NodeId = string;
export type ResourceId = string;

/** Offsets in the canonical UTF-8 source, measured in bytes. */
export interface ByteRange { start: number; end: number }
export type Stability = "provisional" | "stable";
export type TableAlignment = "none" | "left" | "center" | "right";
export type BlockQuoteStyle = "plain" | "note" | "tip" | "important" | "warning" | "caution";
export type LinkStyle = "inline" | "reference" | "collapsed" | "shortcut" | "autolink" | "email";
export type CodeBlockSyntax = { kind: "indented" } | {
  kind: "fenced";
  marker: "backtick" | "tilde";
  length: number;
};

type LinkFields = {
  destination: string | null;
  title: string | null;
  resource: ResourceId | null;
  referenceLabel: string | null;
  style: LinkStyle;
  pending: boolean;
};

export type NodeKind =
  | { kind: "paragraph" }
  | { kind: "text" }
  | { kind: "emphasis" }
  | { kind: "strong" }
  | { kind: "strikethrough" }
  | { kind: "inlineCode" }
  | { kind: "thematicBreak" }
  | { kind: "tableHead" }
  | { kind: "tableBody" }
  | { kind: "tableRow" }
  | { kind: "softBreak" }
  | { kind: "hardBreak" }
  | { kind: "heading"; level: number }
  | ({ kind: "link" } & LinkFields)
  | ({ kind: "image" } & LinkFields)
  | { kind: "codeBlock"; syntax: CodeBlockSyntax; info: string | null }
  | { kind: "list"; ordered: boolean; start: number | null; tight: boolean }
  | { kind: "listItem"; checked: boolean | null }
  | { kind: "blockQuote"; style: BlockQuoteStyle }
  | { kind: "table"; alignments: TableAlignment[] }
  | { kind: "tableCell"; column: number }
  | { kind: "html"; block: boolean }
  | { kind: "math"; display: boolean }
  | { kind: "footnoteDefinition"; label: string; resource: ResourceId }
  | { kind: "footnoteReference"; label: string; resource: ResourceId | null }
  | { kind: "citationDefinition"; key: string; resource: ResourceId }
  | { kind: "citationReference"; key: string; resource: ResourceId | null }
  | { kind: "custom"; name: string; opaque: boolean; attributes: Record<string, string> };

export interface NodeView {
  id: NodeId;
  version: string;
  childrenVersion: string;
  inputRevision: string;
  stability: Stability;
  closed: boolean;
  source: ByteRange;
  body: ByteRange;
  kind: NodeKind;
  children: NodeId[];
  /** Decoded leaf text or the body slice of a container. Walk children for formatted inline content. */
  displayText: string;
  codeLanguage: string | null;
  isMermaid: boolean;
}

export interface ResourceView {
  id: ResourceId;
  version: string;
  kind:
    | { kind: "link"; destination: string; title: string | null }
    | { kind: "footnote"; label: string }
    | { kind: "citation"; key: string; destination: string; title: string | null };
}

export interface TextAppend { nodeId: NodeId; range: ByteRange }

export interface Update {
  changedNodes: NodeId[];
  removedNodes: NodeId[];
  changedRoots: NodeId[];
  /** Top-level roots that became stable in this update. */
  readonly newlyStabilizedRoots: readonly NodeId[];
  rootsChanged: boolean;
  resourcesChanged: boolean;
  textAppends: TextAppend[];
  pendingRange: ByteRange;
  isFinished: boolean;
  fullReset: boolean;
}

export interface FreshnessKey {
  sessionGeneration: string;
  nodeId: NodeId;
  inputRevision: string;
  processorConfigVersion: string;
  requestGeneration: string;
}

export interface StreamMetrics {
  pushCalls: number;
  flushCalls: number;
  fastPathHits: number;
  parsePasses: number;
  parsedSourceBytes: number;
  customScanBytes: number;
  semanticCorrectionPasses: number;
  frontierBytes: number;
  pendingBytes: number;
  stableRootCount: number;
  liveNodeCount: number;
}

export interface LimitsOptions {
  maxSourceBytes?: number;
  maxNodes?: number;
  maxDepth?: number;
  immediateCompileBytes?: number;
  maxDefinitions?: number;
  maxDefinitionEdges?: number;
  maxCustomAttributes?: number;
  maxMetadataBytes?: number;
}

export interface CustomBlockSpec {
  name: string;
  kind: "tag" | "directive";
  opaque: boolean;
}

export interface TailRepairOptions {
  bold?: boolean;
  italic?: boolean;
  strikethrough?: boolean;
  inlineCode?: boolean;
  blockMath?: boolean;
  links?: boolean;
  linkMode?: "pendingNode" | "textOnly";
  images?: boolean;
  setextHeadings?: boolean;
  incompleteHtmlTags?: boolean;
}

export interface MdStreamOptions {
  limits?: LimitsOptions;
  customBlocks?: CustomBlockSpec[];
  tailRepair?: boolean | TailRepairOptions;
}

export type MdStreamErrorCode = "finished" | "limit_exceeded" | "invalid_custom_block"
  | "invalid_options" | "invalid_decimal" | "invalid_freshness_key" | "serialization_failed"
  | "disposed" | "initialization_failed" | "binding_error";

export type LimitKind = "max_source_bytes" | "max_nodes" | "max_depth" | "max_frontier_bytes"
  | "max_definitions" | "max_definition_edges" | "max_custom_attributes" | "max_metadata_bytes";

export class MdStreamError extends Error {
  override readonly name = "MdStreamError";
  readonly limitKind?: LimitKind;
  readonly limit?: number;
  readonly actual?: number;

  constructor(
    readonly code: MdStreamErrorCode,
    message: string,
    details: { limitKind?: LimitKind; limit?: number; actual?: number; cause?: unknown } = {},
  ) {
    super(message, details.cause === undefined ? undefined : { cause: details.cause });
    if (details.limitKind !== undefined) this.limitKind = details.limitKind;
    if (details.limit !== undefined) this.limit = details.limit;
    if (details.actual !== undefined) this.actual = details.actual;
  }

  /** @internal */
  static from(error: unknown, fallback: MdStreamErrorCode = "binding_error"): MdStreamError {
    if (error instanceof MdStreamError) return error;
    const details = error as Partial<MdStreamError> | null | undefined;
    if (typeof details?.code === "string" && typeof details.message === "string" && !(error instanceof Error)) {
      return new MdStreamError(details.code, details.message, details);
    }
    return new MdStreamError(fallback, error instanceof Error ? error.message : String(error), { cause: error });
  }
}
