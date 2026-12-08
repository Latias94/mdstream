//! Single-instance WebAssembly bindings for [`mdstream::MdStream`].

mod dto;

use std::{fmt, marker::PhantomData};

use mdstream::{
    CustomBlockSpec, Limits, LinkRepairMode, MdStream, NodeId, ResourceId, StreamError, Update,
};
use serde::{Deserialize, Deserializer, Serialize, de};
use wasm_bindgen::prelude::*;

use dto::{Key, Metrics, NodeViewDto, ResourceViewDto, UpdateDto, decimal, decimal_ids};

#[derive(Default)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an options object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }

        // Enumerate JS keys so Serde can reject unknown ones. Accept only map-shaped objects.
        deserializer.deserialize_any(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WasmStreamOptions {
    #[serde(default)]
    limits: Object<LimitsOption>,
    #[serde(default)]
    custom_blocks: Vec<CustomBlockSpec>,
    tail_repair: Option<TailRepairOption>,
}

#[derive(Default, Deserialize)]
#[serde(transparent)]
struct LimitsOption(#[serde(with = "PartialLimits")] Limits);

#[derive(Deserialize)]
#[serde(
    remote = "Limits",
    rename_all = "camelCase",
    default = "Limits::default",
    deny_unknown_fields
)]
struct PartialLimits {
    max_source_bytes: usize,
    max_nodes: usize,
    max_depth: usize,
    immediate_compile_bytes: usize,
    max_definitions: usize,
    max_definition_edges: usize,
    max_custom_attributes: usize,
    max_metadata_bytes: usize,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TailRepairOption {
    Enabled(bool),
    Options(Object<TailRepairConfig>),
}

#[derive(Deserialize)]
#[serde(transparent)]
struct TailRepairConfig(#[serde(with = "PartialTailRepairOptions")] mdstream::TailRepairOptions);

#[derive(Deserialize)]
#[serde(
    remote = "mdstream::TailRepairOptions",
    rename_all = "camelCase",
    default = "mdstream::TailRepairOptions::default",
    deny_unknown_fields
)]
struct PartialTailRepairOptions {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    inline_code: bool,
    block_math: bool,
    links: bool,
    #[serde(with = "LinkRepairModeDto")]
    link_mode: LinkRepairMode,
    images: bool,
    setext_headings: bool,
    incomplete_html_tags: bool,
}

#[derive(Deserialize)]
#[serde(remote = "LinkRepairMode", rename_all = "camelCase")]
enum LinkRepairModeDto {
    PendingNode,
    TextOnly,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorDto {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual: Option<usize>,
}

impl ErrorDto {
    fn new(code: &'static str, message: impl ToString) -> Self {
        Self {
            code,
            message: message.to_string(),
            limit_kind: None,
            limit: None,
            actual: None,
        }
    }

    fn into_js(self) -> JsValue {
        serde_wasm_bindgen::to_value(&self).unwrap_or_else(|_| JsValue::from_str(&self.message))
    }
}

impl From<StreamError> for ErrorDto {
    fn from(error: StreamError) -> Self {
        match error {
            StreamError::Finished => Self::new("finished", error),
            StreamError::InvalidCustomBlock(_) => Self::new("invalid_custom_block", error),
            StreamError::LimitExceeded {
                kind,
                limit,
                actual,
            } => Self {
                limit_kind: Some(kind.as_str()),
                limit: Some(limit),
                actual: Some(actual),
                ..Self::new("limit_exceeded", error)
            },
        }
    }
}

fn serialize(value: impl Serialize) -> Result<JsValue, JsValue> {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .map_err(|error| ErrorDto::new("serialization_failed", error).into_js())
}

fn parse_decimal(value: &str) -> Result<u64, JsValue> {
    decimal::parse(value).map_err(|error| ErrorDto::new("invalid_decimal", error).into_js())
}

fn update_result(update: Result<Update, StreamError>) -> Result<JsValue, JsValue> {
    serialize(UpdateDto::from(
        update.map_err(|error| ErrorDto::from(error).into_js())?,
    ))
}

#[wasm_bindgen]
pub struct WasmMdStream(MdStream);

#[wasm_bindgen]
impl WasmMdStream {
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Result<WasmMdStream, JsValue> {
        if options.is_undefined() || options.is_null() {
            return Ok(Self(MdStream::new()));
        }
        let Object(options): Object<WasmStreamOptions> = serde_wasm_bindgen::from_value(options)
            .map_err(|error| ErrorDto::new("invalid_options", error).into_js())?;
        let Object(LimitsOption(limits)) = options.limits;
        let mut builder = MdStream::builder().limits(limits);
        for spec in options.custom_blocks {
            builder = builder.custom_block(spec);
        }
        match options.tail_repair {
            Some(TailRepairOption::Enabled(true)) => {
                builder = builder.tail_repair(Default::default())
            }
            Some(TailRepairOption::Options(Object(TailRepairConfig(options)))) => {
                builder = builder.tail_repair(options);
            }
            _ => {}
        }
        builder
            .build()
            .map(Self)
            .map_err(|error| ErrorDto::from(error).into_js())
    }

    pub fn push(&mut self, chunk: &str) -> Result<JsValue, JsValue> {
        update_result(self.0.push(chunk))
    }
    pub fn flush(&mut self) -> Result<JsValue, JsValue> {
        update_result(self.0.flush())
    }
    pub fn finish(&mut self) -> Result<JsValue, JsValue> {
        update_result(self.0.finish())
    }
    pub fn reset(&mut self) -> Result<JsValue, JsValue> {
        update_result(Ok(self.0.reset()))
    }
    pub fn roots(&self) -> Result<JsValue, JsValue> {
        serialize(decimal_ids(self.0.document().roots()))
    }
    pub fn source(&self) -> String {
        self.0.document().source().to_owned()
    }

    #[wasm_bindgen(js_name = pendingSource)]
    pub fn pending_source(&self) -> String {
        self.0.document().pending_source().to_owned()
    }
    #[wasm_bindgen(js_name = pendingRange)]
    pub fn pending_range(&self) -> Result<JsValue, JsValue> {
        serialize(self.0.document().pending_range())
    }
    #[wasm_bindgen(js_name = projectionCursor)]
    pub fn projection_cursor(&self) -> usize {
        self.0.document().projection_cursor()
    }
    #[wasm_bindgen(js_name = isFinished)]
    pub fn is_finished(&self) -> bool {
        self.0.document().is_finished()
    }
    #[wasm_bindgen(js_name = sessionGeneration)]
    pub fn session_generation(&self) -> String {
        self.0.document().session_generation().to_string()
    }

    #[wasm_bindgen(js_name = getNode)]
    pub fn get_node(&self, id: &str) -> Result<JsValue, JsValue> {
        let doc = self.0.document();
        serialize(
            doc.node(NodeId::new(parse_decimal(id)?))
                .map(|node| NodeViewDto::new(doc, node)),
        )
    }

    #[wasm_bindgen(js_name = getPlainText)]
    pub fn get_plain_text(&self, id: &str) -> Result<Option<String>, JsValue> {
        let doc = self.0.document();
        let id = NodeId::new(parse_decimal(id)?);
        Ok(doc.node(id).map(|_| doc.collect_plain_text(id)))
    }

    #[wasm_bindgen(js_name = getResource)]
    pub fn get_resource(&self, id: &str) -> Result<JsValue, JsValue> {
        serialize(
            self.0
                .document()
                .resource(ResourceId::new(parse_decimal(id)?))
                .map(|resource| ResourceViewDto {
                    id: resource.id.get().to_string(),
                    version: resource.version.to_string(),
                    kind: &resource.kind,
                }),
        )
    }

    #[wasm_bindgen(js_name = freshnessKey)]
    pub fn freshness_key(
        &self,
        node_id: &str,
        processor_config_version: &str,
        request_generation: &str,
    ) -> Result<JsValue, JsValue> {
        serialize(
            self.0
                .document()
                .freshness_key(
                    NodeId::new(parse_decimal(node_id)?),
                    parse_decimal(processor_config_version)?,
                    parse_decimal(request_generation)?,
                )
                .map(Key),
        )
    }

    #[wasm_bindgen(js_name = isFreshnessKeyCurrent)]
    pub fn is_freshness_key_current(
        &self,
        key: JsValue,
        processor_config_version: &str,
    ) -> Result<bool, JsValue> {
        let Key(key) = serde_wasm_bindgen::from_value(key)
            .map_err(|error| ErrorDto::new("invalid_freshness_key", error).into_js())?;
        Ok(key.is_current(self.0.document(), parse_decimal(processor_config_version)?))
    }

    pub fn metrics(&self) -> Result<JsValue, JsValue> {
        serialize(Metrics(self.0.metrics()))
    }
}

#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdstream::{LimitKind, NodeKind, TextAppend};

    #[test]
    fn decimal_values_preserve_the_full_u64_range() {
        assert_eq!(decimal::parse("18446744073709551615"), Ok(u64::MAX));
        for bad in [
            "18446744073709551616",
            "",
            "+1",
            "-1",
            " 1",
            "n1",
            "１",
            "1e2",
        ] {
            assert!(decimal::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn update_dto_keeps_large_ids_and_byte_ranges() {
        let id = NodeId::new(u64::MAX);
        let dto = UpdateDto::from(Update {
            changed_nodes: vec![id],
            newly_stabilized_roots: vec![id],
            text_appends: vec![TextAppend {
                node_id: id,
                range: 1..5,
            }],
            ..Update::default()
        });
        assert_eq!(dto.changed_nodes, ["18446744073709551615"]);
        assert_eq!(dto.newly_stabilized_roots, dto.changed_nodes);
        assert_eq!(dto.text_appends[0].node_id, dto.changed_nodes[0]);
        assert_eq!(dto.text_appends[0].range, 1..5);
    }

    #[test]
    fn node_dto_uses_decoded_display_text() {
        let mut stream = MdStream::new();
        stream.push("A &amp; B").unwrap();
        let doc = stream.document();
        let text = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::Text { .. }))
            .unwrap();
        let dto = NodeViewDto::new(doc, text);
        assert_eq!(dto.display_text, "A & B");
        assert_eq!(dto.id, text.id.get().to_string());
    }

    #[test]
    fn limit_error_has_structured_details() {
        let dto = ErrorDto::from(StreamError::LimitExceeded {
            kind: LimitKind::SourceBytes,
            limit: 4,
            actual: 5,
        });
        assert_eq!(dto.code, "limit_exceeded");
        assert_eq!(
            dto.message,
            "stream limit `max_source_bytes` exceeded: actual 5 > limit 4"
        );
        assert_eq!(dto.limit_kind, Some("max_source_bytes"));
        assert_eq!((dto.limit, dto.actual), (Some(4), Some(5)));
    }
}
