use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use pulldown_cmark::{Event, LinkType, RefDefs, Tag};
use unicase::UniCase;

use crate::{
    Document, LinkStyle, NodeId, NodeKind, Resource, ResourceId, ResourceKind, SemanticText,
    frontier::is_commonmark_blank_line,
};

use super::advance;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LinkDefinition {
    pub(super) source: Range<usize>,
    pub(super) destination: String,
    pub(super) title: Option<String>,
}

impl LinkDefinition {
    pub(super) fn target(&self) -> (&str, Option<&str>) {
        (&self.destination, self.title.as_deref())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DefinitionIndex {
    pub(super) links: BTreeMap<String, LinkDefinition>,
    pub(super) footnotes: BTreeMap<String, Range<usize>>,
}

impl DefinitionIndex {
    pub(super) fn freeze_before(&mut self, base: usize, frozen: &mut Self) -> usize {
        let mut bytes = 0;
        self.links.retain(|label, def| {
            if def.source.start >= base {
                return true;
            }
            bytes += label.len() + def.destination.len() + string_bytes(&def.title);
            frozen.links.insert(label.clone(), def.clone());
            false
        });
        self.footnotes.retain(|label, range| {
            if range.start >= base {
                return true;
            }
            bytes += label.len();
            frozen.footnotes.insert(label.clone(), range.clone());
            false
        });
        bytes
    }

    fn insert_link(&mut self, label: String, definition: LinkDefinition) {
        let entry = self
            .links
            .entry(label)
            .or_insert_with(|| definition.clone());
        if definition.source.start < entry.source.start {
            *entry = definition;
        }
    }

    fn insert_footnote(&mut self, label: String, definition: Range<usize>) {
        let entry = self
            .footnotes
            .entry(label)
            .or_insert_with(|| definition.clone());
        if definition.start < entry.start {
            *entry = definition;
        }
    }

    pub(super) fn len(&self) -> usize {
        self.links.len() + self.footnotes.len()
    }

    pub(super) fn metadata_bytes(&self) -> usize {
        self.links
            .iter()
            .map(|(label, def)| label.len() + def.destination.len() + string_bytes(&def.title))
            .chain(self.footnotes.keys().map(String::len))
            .sum()
    }
}

pub(super) struct Definitions<'a> {
    frozen: &'a DefinitionIndex,
    pub(super) frontier: DefinitionIndex,
}

impl<'a> Definitions<'a> {
    pub(super) fn new(frozen: &'a DefinitionIndex) -> Self {
        Self {
            frozen,
            frontier: DefinitionIndex::default(),
        }
    }

    pub(super) fn link(&self, label: &str) -> Option<&LinkDefinition> {
        self.frozen
            .links
            .get(label)
            .or_else(|| self.frontier.links.get(label))
    }

    fn footnote(&self, label: &str) -> Option<&Range<usize>> {
        self.frozen
            .footnotes
            .get(label)
            .or_else(|| self.frontier.footnotes.get(label))
    }

    pub(super) fn insert_link(&mut self, label: String, definition: LinkDefinition) {
        if !self.frozen.links.contains_key(&label) {
            self.frontier.insert_link(label, definition);
        }
    }

    pub(super) fn insert_footnote(&mut self, label: String, definition: Range<usize>) {
        if !self.frozen.footnotes.contains_key(&label) {
            self.frontier.insert_footnote(label, definition);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Dependency {
    Link(String),
    Footnote(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DependencyIndex {
    by_root: BTreeMap<NodeId, BTreeSet<Dependency>>,
    pub(super) reverse: BTreeMap<Dependency, BTreeSet<NodeId>>,
    count: usize,
}

impl DependencyIndex {
    pub(super) fn count_after(&self, changes: &BTreeMap<NodeId, BTreeSet<Dependency>>) -> usize {
        changes.iter().fold(self.count, |count, (id, labels)| {
            count - self.by_root.get(id).map_or(0, BTreeSet::len) + labels.len()
        })
    }

    pub(super) fn apply(&mut self, changes: BTreeMap<NodeId, BTreeSet<Dependency>>, count: usize) {
        for (id, labels) in changes {
            if let Some(old) = self.by_root.remove(&id) {
                for label in old.difference(&labels) {
                    let roots = self.reverse.get_mut(label).expect("reverse dependency");
                    roots.remove(&id);
                    if roots.is_empty() {
                        self.reverse.remove(label);
                    }
                }
            }
            for label in &labels {
                self.reverse.entry(label.clone()).or_default().insert(id);
            }
            if !labels.is_empty() {
                self.by_root.insert(id, labels);
            }
        }
        self.count = count;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ResourceKey {
    Definition(Dependency),
    Inline(usize),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ResourceIndex {
    ids: BTreeMap<ResourceKey, ResourceId>,
    users: BTreeMap<ResourceId, (ResourceKey, usize)>,
    next_id: u64,
}

impl ResourceIndex {
    pub(super) fn drafts(&self) -> ResourceDrafts {
        ResourceDrafts {
            next_id: self.next_id,
            ..ResourceDrafts::default()
        }
    }
}

#[derive(Default)]
pub(super) struct ResourceDrafts {
    ids: BTreeMap<ResourceKey, ResourceId>,
    updated: BTreeMap<ResourceId, Resource>,
    next_id: u64,
}

impl ResourceDrafts {
    pub(super) fn updates(&self) -> &BTreeMap<ResourceId, Resource> {
        &self.updated
    }

    pub(super) fn intern(
        &mut self,
        key: ResourceKey,
        kind: ResourceKind,
        doc: &Document,
        index: &ResourceIndex,
    ) -> ResourceId {
        let id = index
            .ids
            .get(&key)
            .or_else(|| self.ids.get(&key))
            .copied()
            .unwrap_or_else(|| {
                let id = ResourceId::new(advance(&mut self.next_id));
                self.ids.insert(key, id);
                id
            });
        let old = doc.resources.get(&id);
        if old.is_some_and(|resource| resource.kind == kind) {
            self.updated.remove(&id);
        } else if self
            .updated
            .get(&id)
            .is_none_or(|resource| resource.kind != kind)
        {
            let version = old.map_or(1, |resource| resource.version + 1);
            self.updated.insert(id, Resource { id, version, kind });
        }
        id
    }

    pub(super) fn reconcile(
        self,
        doc: &Document,
        index: &ResourceIndex,
        deltas: BTreeMap<ResourceId, isize>,
    ) -> ResourcePatch {
        let Self {
            mut updated,
            ids,
            next_id,
        } = self;
        let mut users = BTreeMap::new();
        let mut removed = Vec::new();
        let mut metadata_removed = 0;
        for (id, delta) in deltas {
            let previous = index.users.get(&id).map_or(0, |(_, count)| *count);
            let count = previous
                .checked_add_signed(delta)
                .expect("resource user count");
            users.insert(id, count);
            if count == 0 {
                updated.remove(&id);
                if let Some(old) = doc.resources.get(&id) {
                    metadata_removed += resource_metadata(&old.kind);
                    removed.push(id);
                }
            }
        }
        // A draft can be superseded during reconciliation. Keep resources with live users.
        updated.retain(|id, _| {
            users
                .get(id)
                .copied()
                .unwrap_or_else(|| index.users.get(id).map_or(0, |(_, count)| *count))
                > 0
        });
        let mut metadata_added = 0;
        for (id, resource) in &updated {
            metadata_removed += doc
                .resources
                .get(id)
                .map_or(0, |old| resource_metadata(&old.kind));
            metadata_added += resource_metadata(&resource.kind);
        }
        ResourcePatch {
            updated,
            removed,
            ids,
            users,
            next_id,
            metadata_removed,
            metadata_added,
        }
    }
}

pub(super) struct ResourcePatch {
    updated: BTreeMap<ResourceId, Resource>,
    removed: Vec<ResourceId>,
    ids: BTreeMap<ResourceKey, ResourceId>,
    users: BTreeMap<ResourceId, usize>,
    next_id: u64,
    pub(super) metadata_removed: usize,
    pub(super) metadata_added: usize,
}

impl ResourcePatch {
    pub(super) fn apply(mut self, doc: &mut Document, index: &mut ResourceIndex) -> bool {
        let changed = !self.updated.is_empty() || !self.removed.is_empty();
        for id in self.removed {
            doc.resources.remove(&id);
            let (key, _) = index.users.remove(&id).expect("registered resource");
            index.ids.remove(&key);
        }
        for (key, id) in self.ids {
            if let Some(count) = self.users.remove(&id).filter(|&count| count != 0) {
                index.ids.insert(key.clone(), id);
                index.users.insert(id, (key, count));
            }
        }
        for (id, count) in self.users {
            if let Some((_, current)) = index.users.get_mut(&id) {
                *current = count;
            }
        }
        index.next_id = self.next_id;
        doc.resources.extend(self.updated);
        changed
    }
}

fn string_bytes(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

fn resource_metadata(kind: &ResourceKind) -> usize {
    match kind {
        ResourceKind::Link { destination, title } => destination.len() + string_bytes(title),
        ResourceKind::Footnote { label } => label.len(),
        ResourceKind::Citation {
            key,
            destination,
            title,
        } => key.len() + destination.len() + string_bytes(title),
    }
}

pub(super) fn node_metadata(kind: &NodeKind) -> usize {
    let text = match kind.semantic_text() {
        Some(SemanticText::Normalized(text)) => text.len(),
        _ => 0,
    };
    text + match kind {
        NodeKind::CodeBlock { info, .. } => string_bytes(info),
        NodeKind::Link {
            destination,
            title,
            reference_label,
            ..
        }
        | NodeKind::Image {
            destination,
            title,
            reference_label,
            ..
        } => string_bytes(destination) + string_bytes(title) + string_bytes(reference_label),
        NodeKind::FootnoteDefinition { label, .. } | NodeKind::FootnoteReference { label, .. } => {
            label.len()
        }
        NodeKind::CitationDefinition { key, .. } | NodeKind::CitationReference { key, .. } => {
            key.len()
        }
        NodeKind::Custom {
            name, attributes, ..
        } => {
            name.len()
                + attributes
                    .iter()
                    .map(|(key, value)| key.len() + value.len())
                    .sum::<usize>()
        }
        _ => 0,
    }
}

pub(super) fn normalize_label(label: &str) -> String {
    let label = label
        .split([' ', '\t', '\n', '\r'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    UniCase::new(label).to_folded_case()
}

pub(super) fn parse_citation_key(normalized_label: &str) -> Option<&str> {
    let key = normalized_label.strip_prefix('@')?;
    if key.is_empty() || key.starts_with('@') || key.chars().any(char::is_whitespace) {
        return None;
    }
    Some(key)
}

pub(super) fn extract_links(
    definitions: &RefDefs<'_>,
    map: impl Fn(Range<usize>) -> Range<usize>,
) -> Vec<(String, LinkDefinition)> {
    definitions
        .iter()
        .map(|(label, def)| {
            (
                normalize_label(label),
                LinkDefinition {
                    source: map(def.span.clone()),
                    destination: def.dest.to_string(),
                    title: def
                        .title
                        .as_ref()
                        .and_then(|title| non_empty(title.as_ref())),
                },
            )
        })
        .collect()
}

pub(super) fn earliest_unclaimed_definition(
    source: &str,
    tail: Range<usize>,
    definitions: &DefinitionIndex,
) -> Option<usize> {
    let mut trailing_run = tail.end;
    for line in source[tail.clone()].split_inclusive('\n').rev() {
        if line.ends_with('\n') && is_commonmark_blank_line(line) {
            break;
        }
        trailing_run -= line.len();
    }
    // An unfinished destination or title may not have an entry in RefDefs yet.
    let mut offset = trailing_run;
    let potential = source[trailing_run..tail.end]
        .split_inclusive("]:")
        .find_map(|candidate| {
            let start = offset;
            offset += candidate.len();
            candidate
                .strip_suffix("]:")?
                .rfind('[')
                .map(|bracket| start + bracket)
        });
    definitions
        .links
        .values()
        .filter(|def| def.source.start >= tail.start && def.source.end >= trailing_run)
        .map(|def| def.source.start)
        .chain(potential)
        .min()
}

pub(super) fn footnote_mentions(raw: &str) -> impl Iterator<Item = (usize, &str)> {
    raw.match_indices("[^").filter_map(|(start, _)| {
        let escaped = raw.as_bytes()[..start]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count()
            % 2
            != 0;
        if escaped {
            return None;
        }
        let rest = &raw[start + 2..];
        let mut bytes = rest.bytes().enumerate().peekable();
        while let Some((index, byte)) = bytes.next() {
            // Pulldown's reference label limit is 999 code points, at most four bytes each.
            if index >= 4 * 1000 {
                break;
            }
            match byte {
                b'\\'
                    if bytes
                        .peek()
                        .is_some_and(|(_, next)| next.is_ascii_punctuation()) =>
                {
                    bytes.next();
                }
                b'[' | b'\n' | b'\r' => break,
                b']' if index != 0 => return Some((start, &rest[..index])),
                b']' => break,
                _ => {}
            }
        }
        None
    })
}

pub(super) fn normalize_table_footnote(label: &str) -> String {
    if label.contains("\\|") {
        normalize_label(&label.replace("\\|", "|"))
    } else {
        normalize_label(label)
    }
}

pub(super) fn footnote_preamble(
    markdown: &str,
    range: &Range<usize>,
    definitions: &Definitions<'_>,
) -> String {
    let mut prefix = String::new();
    let mut included = BTreeSet::new();
    if !definitions.frozen.footnotes.is_empty() || !definitions.frontier.footnotes.is_empty() {
        for (_, raw_label) in footnote_mentions(markdown) {
            let label = normalize_label(raw_label);
            let pipe_label = raw_label
                .contains("\\|")
                .then(|| normalize_table_footnote(raw_label));
            // Before parsing, a mention may belong to prose or to a table cell. Make either
            // matching definition available and let pulldown choose using the inline context.
            let ordinary = std::iter::once((label.as_str(), raw_label));
            let table = pipe_label.as_deref().map(|label| (label, label));
            for (key, spelling) in ordinary.chain(table) {
                if definitions
                    .footnote(key)
                    .is_some_and(|def| !range.contains(&def.start))
                    && included.insert(key.to_owned())
                {
                    prefix.push_str("[^");
                    prefix.push_str(spelling);
                    prefix.push_str("]:\n\n");
                }
            }
        }
    }
    if !prefix.is_empty() {
        // A block boundary keeps an indented first line from joining the synthetic footnote.
        prefix.push_str("---\n\n");
    } else if range.start > 0 && markdown.starts_with('\u{feff}') {
        prefix.push('\n');
    }
    prefix
}

pub(super) fn event_dependency(event: &Event<'_>) -> Option<Dependency> {
    match event {
        Event::Start(Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. }) => {
            reference_label(*link_type, id).map(Dependency::Link)
        }
        Event::FootnoteReference(label) => Some(Dependency::Footnote(normalize_label(label))),
        _ => None,
    }
}

pub(super) fn is_reference_link(link_type: LinkType) -> bool {
    matches!(
        link_style(link_type),
        LinkStyle::Reference | LinkStyle::Collapsed | LinkStyle::Shortcut
    )
}

pub(super) fn reference_label(link_type: LinkType, label: &str) -> Option<String> {
    is_reference_link(link_type).then(|| normalize_label(label))
}

pub(super) fn link_style(link_type: LinkType) -> LinkStyle {
    match link_type {
        LinkType::Inline | LinkType::WikiLink { .. } => LinkStyle::Inline,
        LinkType::Reference | LinkType::ReferenceUnknown => LinkStyle::Reference,
        LinkType::Collapsed | LinkType::CollapsedUnknown => LinkStyle::Collapsed,
        LinkType::Shortcut | LinkType::ShortcutUnknown => LinkStyle::Shortcut,
        LinkType::Autolink => LinkStyle::Autolink,
        LinkType::Email => LinkStyle::Email,
    }
}

pub(super) fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}
