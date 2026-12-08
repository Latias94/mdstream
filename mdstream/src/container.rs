//! Shared CommonMark container prefixes and block delimiters.

use crate::CodeFenceMarker;

pub(super) const HORIZONTAL_SPACE: [char; 2] = [' ', '\t'];

#[derive(Clone, Copy)]
pub(super) struct Fence {
    pub(super) marker: CodeFenceMarker,
    pub(super) length: usize,
    pub(super) indent: usize,
}

pub(crate) fn is_commonmark_blank_line(line: &str) -> bool {
    let content = line.strip_suffix('\n').unwrap_or(line);
    content.bytes().all(horizontal_space)
}

pub(super) fn horizontal_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

pub(super) fn physical_line_start(source: &str, offset: usize) -> usize {
    let newline = if let Some(prefix) = source.get(..offset) {
        prefix.rfind('\n')
    } else {
        source.as_bytes()[..offset]
            .iter()
            .rposition(|&b| b == b'\n')
    };
    newline.map_or(0, |index| index + 1)
}

pub(super) fn next_tab_stop(column: usize) -> usize {
    column + (4 - column % 4)
}

fn marker_byte(marker: CodeFenceMarker) -> u8 {
    match marker {
        CodeFenceMarker::Backtick => b'`',
        CodeFenceMarker::Tilde => b'~',
    }
}

pub(super) fn run_len(bytes: &[u8], marker: u8) -> usize {
    bytes.iter().take_while(|&&byte| byte == marker).count()
}

pub(super) fn block_line_content(line: &str) -> Option<&str> {
    LinePrefix::new(line).indented().map(LinePrefix::rest)
}

/// Byte and column cursor for the prefix of one physical line. A container may consume only
/// part of a tab stop. The remaining columns then act as indentation for the next prefix.
#[derive(Clone, Copy)]
pub(super) struct LinePrefix<'a> {
    rest: &'a str,
    column: usize,
    virtual_spaces: usize,
}

impl<'a> LinePrefix<'a> {
    pub(super) fn new(rest: &'a str) -> Self {
        Self {
            rest,
            column: 0,
            virtual_spaces: 0,
        }
    }

    pub(super) fn rest(self) -> &'a str {
        self.rest
    }

    pub(super) fn spaces(&mut self, limit: usize) -> usize {
        let start = self.column;
        while self.column - start < limit {
            if self.virtual_spaces == 0 {
                self.virtual_spaces = match self.rest.as_bytes().first() {
                    Some(b' ') => 1,
                    Some(b'\t') => next_tab_stop(self.column) - self.column,
                    _ => break,
                };
                self.rest = &self.rest[1..];
            }
            let consumed = self.virtual_spaces.min(limit - (self.column - start));
            self.virtual_spaces -= consumed;
            self.column += consumed;
        }
        self.column - start
    }

    pub(super) fn indented(mut self) -> Option<Self> {
        (self.spaces(4) < 4).then_some(self)
    }

    fn advance(&mut self, bytes: usize) {
        self.rest = &self.rest[bytes..];
        self.column += bytes;
    }

    pub(super) fn quote(self) -> Option<Self> {
        let mut prefix = self.indented()?;
        if !prefix.rest().starts_with('>') {
            return None;
        }
        prefix.advance(1);
        prefix.spaces(1);
        Some(prefix)
    }

    pub(super) fn list(self, allow_thematic_break: bool) -> Option<ListPrefix<'a>> {
        let mut prefix = self.indented()?;
        let marker = prefix.rest().as_bytes();
        let (length, can_interrupt) = match *marker.first()? {
            b'-' | b'+' | b'*' if allow_thematic_break || !is_thematic_break(prefix.rest()) => {
                (1, true)
            }
            b'0'..=b'9' => {
                let digits = marker
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .take(10)
                    .count();
                if digits > 9 || !matches!(marker.get(digits), Some(b'.' | b')')) {
                    return None;
                }
                let starts_at_one = marker[..digits].ends_with(b"1")
                    && marker[..digits - 1].iter().all(|&byte| byte == b'0');
                (digits + 1, starts_at_one)
            }
            _ => return None,
        };
        prefix.advance(length);
        let tail = prefix.rest().trim_start_matches(HORIZONTAL_SPACE);
        let blank = tail.is_empty() || tail.starts_with('\n');
        let marker_end = prefix;
        let spaces = prefix.spaces(5);
        if spaces == 0 && !blank {
            return None;
        }
        let indent = if blank || spaces == 5 {
            prefix = marker_end;
            prefix.spaces(1);
            marker_end.column + 1 - self.column
        } else {
            prefix.column - self.column
        };
        Some(ListPrefix {
            content: prefix,
            indent,
            interrupts: can_interrupt && !blank,
        })
    }

    pub(super) fn footnote_opener(self, mode: ScanMode) -> Option<Self> {
        let prefix = self.indented()?;
        let length = footnote_marker_len(prefix.rest(), mode)?;
        // GFM starts a fresh line prefix after the definition marker and its padding.
        Some(Self::new(
            prefix.rest()[length..].trim_start_matches(HORIZONTAL_SPACE),
        ))
    }

    pub(super) fn fence(self) -> Option<Fence> {
        let prefix = self.indented()?;
        let text = prefix.rest();
        let (byte, marker) = match *text.as_bytes().first()? {
            byte @ b'`' => (byte, CodeFenceMarker::Backtick),
            byte @ b'~' => (byte, CodeFenceMarker::Tilde),
            _ => return None,
        };
        let length = run_len(text.as_bytes(), byte);
        if length < 3 || (marker == CodeFenceMarker::Backtick && text[length..].contains('`')) {
            return None;
        }
        Some(Fence {
            marker,
            length,
            indent: prefix.column - self.column,
        })
    }

    pub(super) fn starts_with_marker(self, marker: CodeFenceMarker) -> bool {
        self.indented()
            .is_some_and(|prefix| prefix.rest().as_bytes().first() == Some(&marker_byte(marker)))
    }

    pub(super) fn closes(self, marker: CodeFenceMarker, length: usize) -> bool {
        self.indented().is_some_and(|prefix| {
            looks_like_fence_close(prefix.rest(), marker_byte(marker), length)
        })
    }
}

pub(super) struct ListPrefix<'a> {
    pub(super) content: LinePrefix<'a>,
    pub(super) indent: usize,
    interrupts: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Container {
    Quote,
    List(usize),
    Footnote(usize),
}

pub(super) fn continue_containers<'a>(
    containers: &[Container],
    line: &'a str,
) -> (LinePrefix<'a>, usize) {
    let mut prefix = LinePrefix::new(line);
    for (index, container) in containers.iter().enumerate() {
        let next = match *container {
            Container::Quote => prefix.quote(),
            Container::List(indent) | Container::Footnote(indent) => {
                continue_indented(prefix, indent)
            }
        };
        let Some(next) = next else {
            return (prefix, index);
        };
        prefix = next;
    }
    (prefix, containers.len())
}

fn continue_indented(mut prefix: LinePrefix<'_>, indent: usize) -> Option<LinePrefix<'_>> {
    (prefix.spaces(indent) == indent || prefix.rest().is_empty()).then_some(prefix)
}

pub(super) fn looks_like_fence_close(line: &str, marker: u8, minimum: usize) -> bool {
    let length = run_len(line.as_bytes(), marker);
    length >= minimum && is_commonmark_blank_line(&line[length..])
}

pub(super) fn atx_heading_content(line: &str) -> Option<&str> {
    let run = run_len(line.as_bytes(), b'#');
    let tail = &line[run..];
    ((1..=6).contains(&run) && tail.bytes().next().is_none_or(horizontal_space)).then_some(tail)
}

pub(super) fn is_thematic_break(line: &str) -> bool {
    let Some(marker @ (b'-' | b'*' | b'_')) = line.bytes().next() else {
        return false;
    };
    let mut count = 0;
    for byte in line.bytes() {
        if byte == marker {
            count += 1;
        } else if !horizontal_space(byte) {
            return false;
        }
    }
    count >= 3
}

pub(super) fn is_setext_underline(line: &str) -> bool {
    let Some(marker @ (b'=' | b'-')) = line.bytes().next() else {
        return false;
    };
    is_commonmark_blank_line(&line[run_len(line.as_bytes(), marker)..])
}

pub(super) fn definition_marker_len(line: &str) -> Option<usize> {
    let label = line.strip_prefix('[')?;
    let mut bytes = label.bytes().enumerate().peekable();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'\\'
                if bytes
                    .peek()
                    .is_some_and(|(_, byte)| byte.is_ascii_punctuation()) =>
            {
                bytes.next();
            }
            b'[' => return None,
            b']' => {
                return (index > 0 && label.as_bytes().get(index + 1) == Some(&b':'))
                    .then_some(index + 3);
            }
            _ => {}
        }
    }
    None
}

fn footnote_marker_len(line: &str, mode: ScanMode) -> Option<usize> {
    let label = line.strip_prefix("[^")?;
    let length = definition_marker_len(line)?;
    // Tail repair requires a nonblank label before inserting synthetic delimiters.
    (mode == ScanMode::Markdown || !label[..length - 4].bytes().all(|b| b.is_ascii_whitespace()))
        .then_some(length)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScanMode {
    Markdown,
    Repair,
}

pub(super) fn interrupts_paragraph(
    prefix: LinePrefix<'_>,
    same_container: bool,
    in_math: bool,
    mode: ScanMode,
) -> bool {
    let Some(content) = prefix.indented() else {
        return false;
    };
    let text = content.rest();
    text.starts_with('>')
        || atx_heading_content(text).is_some()
        || (!in_math && is_thematic_break(text))
        || prefix.fence().is_some()
        || (mode == ScanMode::Markdown && html_literal_end(text, mode).is_some())
        || footnote_marker_len(text, mode).is_some()
        || prefix
            .list(true)
            .is_some_and(|list| list.interrupts || !same_container)
}

/// Tracks the Markdown containers and fence through successive physical lines. Containers stay
/// in source order, so interleaved lists and quotes use the same tab stops on every line.
#[derive(Clone, Default)]
pub(super) struct ContainerScanner {
    containers: Vec<Container>,
    fence: Option<Fence>,
}

impl ContainerScanner {
    pub(super) fn container_depth(&self) -> usize {
        self.containers.len()
    }

    pub(super) fn begin_line<'a>(
        &mut self,
        line: &'a str,
        complete: bool,
    ) -> Option<(LinePrefix<'a>, usize)> {
        let continued = continue_containers(&self.containers, line);
        if let Some(fence) = self.fence.take() {
            let (prefix, matched) = continued;
            if matched == self.container_depth() {
                if !complete || !prefix.closes(fence.marker, fence.length) {
                    self.fence = Some(fence);
                }
                return None;
            }
        }
        Some(continued)
    }

    pub(super) fn open_containers<'a>(
        &mut self,
        mut prefix: LinePrefix<'a>,
        matched: usize,
        mode: ScanMode,
    ) -> LinePrefix<'a> {
        self.containers.truncate(matched);
        loop {
            let (container, next) = if let Some(quote) = prefix.quote() {
                (Container::Quote, quote)
            } else if let Some(list) = prefix.list(false) {
                (Container::List(list.indent), list.content)
            } else if let Some(footnote) = prefix.footnote_opener(mode) {
                if self.containers.last() == Some(&Container::Footnote(4)) {
                    self.containers.pop();
                }
                (Container::Footnote(4), footnote)
            } else {
                break;
            };
            self.containers.push(container);
            prefix = next;
        }

        prefix
    }

    pub(super) fn open_fence(&mut self, prefix: LinePrefix<'_>) -> bool {
        self.fence = prefix.fence();
        self.fence.is_some()
    }

    pub(super) fn has_open_fence(&self) -> bool {
        self.fence.is_some()
    }

    pub(super) fn containers(&self) -> &[Container] {
        &self.containers
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HtmlBlockEnd {
    BlankLine,
    Token(&'static str),
}

impl HtmlBlockEnd {
    pub(super) fn closes(self, line: &str) -> bool {
        let Self::Token(closer) = self else {
            return is_commonmark_blank_line(line);
        };
        line.as_bytes()
            .windows(closer.len())
            .any(|bytes| bytes.eq_ignore_ascii_case(closer.as_bytes()))
    }
}

pub(super) fn html_literal_end(line: &str, mode: ScanMode) -> Option<HtmlBlockEnd> {
    let closer = if line.starts_with("<!--") {
        "-->"
    } else {
        html_block_type1_open(line, mode)?
    };
    Some(HtmlBlockEnd::Token(closer))
}

fn html_block_type1_open(line: &str, mode: ScanMode) -> Option<&'static str> {
    let opening = line.strip_prefix('<')?.as_bytes();
    [
        ("pre", "</pre>"),
        ("script", "</script>"),
        ("style", "</style>"),
        ("textarea", "</textarea>"),
    ]
    .into_iter()
    .find_map(|(tag, closer)| {
        let (name, tail) = opening.split_at_checked(tag.len())?;
        let boundary = tail.first().is_none_or(|&byte| {
            byte == b'>'
                || horizontal_space(byte)
                || (mode == ScanMode::Markdown && matches!(byte, b'\n'..=b'\r'))
        });
        (boundary && name.eq_ignore_ascii_case(tag.as_bytes())).then_some(closer)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_leave_virtual_columns_for_the_next_prefix() {
        assert_eq!([0, 1, 3, 4, 7, 8].map(next_tab_stop), [4, 4, 4, 8, 8, 12]);
        let mut prefix = LinePrefix::new(" \t\ttext");
        assert_eq!(prefix.spaces(2), 2);
        assert_eq!(prefix.rest(), "\ttext");
        assert_eq!(prefix.spaces(3), 3);
        assert_eq!(prefix.rest(), "text");
        assert_eq!(prefix.spaces(4), 3);
        assert!(LinePrefix::new("\ttext").indented().is_none());
    }

    #[test]
    fn quote_list_and_footnote_share_continuation_columns() {
        let mut scanner = ContainerScanner::default();
        let opener = LinePrefix::new("> 1.\t[^a\\]]:\ttext");
        let body = scanner.open_containers(opener, 0, ScanMode::Markdown);
        assert_eq!(body.rest(), "text");
        assert!(matches!(
            scanner.containers(),
            [Container::Quote, Container::List(6), Container::Footnote(4)]
        ));

        let (prefix, matched) = continue_containers(scanner.containers(), "> \t\t\tbody");
        assert_eq!((prefix.rest(), matched), ("body", 3));
        let (prefix, matched) = continue_containers(scanner.containers(), "> \t\tbody");
        assert_eq!((prefix.rest(), matched), ("body", 2));
        assert_eq!(continue_containers(scanner.containers(), "body").1, 0);
        assert_eq!(continue_containers(scanner.containers(), "> ").1, 3);
    }

    #[test]
    fn fences_validate_the_marker_length_and_trailing_space() {
        let fence = LinePrefix::new("  ````rust").fence().unwrap();
        assert_eq!(fence.marker, CodeFenceMarker::Backtick);
        assert_eq!(fence.length, 4);
        assert_eq!(fence.indent, 2);
        for invalid in ["``", "```lang`", "\t```lang"] {
            assert!(LinePrefix::new(invalid).fence().is_none(), "{invalid:?}");
        }
        assert!(LinePrefix::new("~~~lang`").fence().is_some());

        let closes = |line| LinePrefix::new(line).closes(fence.marker, fence.length);
        assert!(closes("   ````` \t\n"));
        for invalid in ["```", "~~~~", "```` suffix", "\t````"] {
            assert!(!closes(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn fence_state_requires_a_complete_closer_or_container_exit() {
        let mut scanner = ContainerScanner::default();
        let opener = scanner.open_containers(LinePrefix::new("> ```"), 0, ScanMode::Markdown);
        assert!(scanner.open_fence(opener));
        assert!(scanner.begin_line("> ```", false).is_none());
        assert!(scanner.has_open_fence());
        assert!(scanner.begin_line("> ```", true).is_none());
        assert!(!scanner.has_open_fence());

        let opener = scanner.open_containers(LinePrefix::new("> ~~~"), 0, ScanMode::Markdown);
        assert!(scanner.open_fence(opener));
        let (prefix, matched) = scanner.begin_line("outside", true).unwrap();
        assert_eq!((prefix.rest(), matched), ("outside", 0));
        assert!(!scanner.has_open_fence());
    }
}
