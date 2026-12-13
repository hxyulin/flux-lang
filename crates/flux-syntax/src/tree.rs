//! A flat, lossless syntax tree.
//!
//! A [`SyntaxTree`] shares the source text, tokens and nodes with other
//! views of the same parse. Tokens store their kind and start offset,
//! including trivia. Nodes are stored in preorder, so a subtree occupies
//! one contiguous slice of the node array.
//!
//! [`SyntaxNode`] and [`SyntaxToken`] are `Copy` handles: a reference to the
//! tree and a 32-bit index. [`SyntaxNode::parent`] builds the shared parent
//! table on first use.

use std::fmt;
use std::iter::FusedIterator;
use std::sync::Arc;

use crate::SyntaxKind;

/// A byte range in the source text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TextRange {
    start: u32,
    end: u32,
}

impl TextRange {
    /// The range from `start` to `end`. Ranges in a macro expansion's
    /// tree are where its tokens came from, so one made from two of its
    /// nodes' (from one's start to another's end) may end before it
    /// starts: it is empty, at `start`.
    pub fn new(start: u32, end: u32) -> TextRange {
        TextRange {
            start,
            end: end.max(start),
        }
    }

    pub fn empty(offset: u32) -> TextRange {
        TextRange::new(offset, offset)
    }

    pub fn start(self) -> u32 {
        self.start
    }

    pub fn end(self) -> u32 {
        self.end
    }

    pub fn len(self) -> u32 {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub fn contains(self, offset: u32) -> bool {
        self.start <= offset && offset < self.end
    }
}

impl fmt::Debug for TextRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

impl std::ops::Index<TextRange> for str {
    type Output = str;

    fn index(&self, range: TextRange) -> &str {
        &self[range.start as usize..range.end as usize]
    }
}

/// The index of a node in its [`SyntaxTree`]. The root is always 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(u32);

impl NodeId {
    pub const ROOT: NodeId = NodeId(0);

    /// Restores an artifact-local node index; source ownership is checked by the loader.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// One node: 16 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeData {
    pub(crate) kind: SyntaxKind,
    /// The first token inside the node, and the one after its last.
    pub(crate) first_token: u32,
    pub(crate) end_token: u32,
    /// How many nodes follow this one in its subtree.
    pub(crate) descendants: u32,
}

const _: () = assert!(size_of::<NodeData>() == 16);

/// Panic behavior selected for a compiled crate and its conditional compilation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanicStrategy {
    /// Panics terminate the process without local cleanup.
    #[default]
    Abort,
    /// Panics run cleanup and may propagate to a compatible caller.
    Unwind,
}
impl PanicStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Abort => "abort",
            Self::Unwind => "unwind",
        }
    }
}

/// Conditional-compilation inputs attached by the source layer. Parsing
/// preserves these inputs without interpreting or filtering the syntax.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CfgOptions {
    pub names: Box<[Box<str>]>,
    pub values: Box<[(Box<str>, Box<str>)]>,
    /// Whether `cfg(debug_assertions)` holds: rustc's `-C debug-assertions`.
    pub debug_assertions: bool,
    pub panic_strategy: PanicStrategy,
}

impl Default for CfgOptions {
    fn default() -> Self {
        Self {
            names: Box::default(),
            values: Box::default(),
            debug_assertions: true,
            panic_strategy: PanicStrategy::Abort,
        }
    }
}

/// A parsed file: its text, tokens and nodes.
#[derive(Clone, PartialEq, Eq)]
pub struct SyntaxTree {
    parsed: Arc<ParsedTree>,
    edition: crate::Edition,
    token_editions: Vec<(u32, crate::Edition)>,
    /// For a macro expansion, where its tokens and nodes came from.
    spans: Option<Arc<Spans>>,
    cfg: Option<Arc<CfgOptions>>,
    /// For a macro expansion, the call in the source that led to it.
    outermost_call: Option<TextRange>,
}

/// Source and topology shared by every configured view of this parse.
#[derive(PartialEq, Eq)]
struct ParsedTree {
    text: Box<str>,
    kinds: Vec<SyntaxKind>,
    /// Sparse lexical kinds of contextual keywords remapped by the parser.
    remapped: Vec<(u32, SyntaxKind)>,
    /// Start offset of each token, plus one final entry at `text.len()`.
    starts: Vec<u32>,
    nodes: Vec<NodeData>,
    parents: Parents,
}

/// Each node's parent id, built on the first [`SyntaxNode::parent`] call.
/// A cache only: it never affects equality.
#[derive(Default)]
struct Parents(std::sync::OnceLock<Box<[u32]>>);

impl PartialEq for Parents {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Parents {}

/// Where a token of a macro expansion came from, as the expander says:
/// its range in the file the expansion is part of, a *group* (tokens of
/// one group are in one stretch of that file, in order; see
/// [`TokenOrigin::SYNTHETIC`]), and a hygiene context, which only name
/// resolution interprets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenOrigin {
    pub range: TextRange,
    pub group: u32,
    pub ctxt: u32,
}

impl TokenOrigin {
    /// A token with no place of its own in the file: a node that has one
    /// is at the expansion's call site.
    pub const SYNTHETIC: u32 = 0;
    /// Flag on the synthetic opening delimiter of a substituted type.
    pub const TYPE_FRAGMENT: u32 = 1 << 31;
    const LEGACY_PATH_FRAGMENT: u32 = 1 << 30;
    const MODERN_PATH_FRAGMENT: u32 = 1 << 29;
    /// Flag on the synthetic delimiters of a substituted expression.
    pub const EXPR_FRAGMENT: u32 = 1 << 28;
    /// Tag on the synthetic delimiters of a substituted statement.
    pub const STMT_FRAGMENT: u32 = Self::TYPE_FRAGMENT | Self::EXPR_FRAGMENT;
    /// Largest representable source group before the reserved trivia group.
    pub const MAX_SOURCE_GROUP: u32 = Self::EXPR_FRAGMENT - 2;
    /// Trivia, which do not count for a node's range.
    const TRIVIA: u32 = u32::MAX;

    /// The group used for source ranges, without delimiter metadata.
    pub fn source_group(self) -> u32 {
        if self.group == Self::TRIVIA {
            self.group
        } else {
            self.group & (Self::MAX_SOURCE_GROUP + 1)
        }
    }

    /// Whether this origin marks the opening delimiter of a type fragment.
    pub fn is_type_fragment(self) -> bool {
        self.fragment_flags() & Self::STMT_FRAGMENT == Self::TYPE_FRAGMENT
    }

    /// Whether this origin marks a delimiter of an expression fragment.
    pub fn is_expr_fragment(self) -> bool {
        self.fragment_flags() & Self::STMT_FRAGMENT == Self::EXPR_FRAGMENT
    }

    /// Whether this origin marks a delimiter of a statement fragment.
    pub fn is_stmt_fragment(self) -> bool {
        self.fragment_flags() & Self::STMT_FRAGMENT == Self::STMT_FRAGMENT
    }

    /// The fragment metadata stored beside the source group.
    pub fn fragment_flags(self) -> u32 {
        self.group ^ self.source_group()
    }

    /// The edition of a path substitution controls its bare trait-object
    /// syntax. Keep the captured tokens' lexical editions for resolution.
    pub fn with_path_fragment(self, edition: crate::Edition) -> Self {
        let flag = match edition {
            crate::Edition::E2015 | crate::Edition::E2018 => Self::LEGACY_PATH_FRAGMENT,
            crate::Edition::E2021 | crate::Edition::E2024 => Self::MODERN_PATH_FRAGMENT,
        };
        Self {
            group: self.source_group() | flag,
            ..self
        }
    }

    /// Whether a path's substitution site permits bare trait objects, if any.
    pub fn path_allows_bare_trait(self) -> Option<bool> {
        match self.fragment_flags() {
            Self::LEGACY_PATH_FRAGMENT => Some(true),
            Self::MODERN_PATH_FRAGMENT => Some(false),
            _ => None,
        }
    }
}

/// Whether token `b`, after `a`, continues `a`'s stretch of the file.
fn in_order(a: TokenOrigin, b: TokenOrigin) -> bool {
    a.source_group() == b.source_group()
        && b.source_group() != TokenOrigin::SYNTHETIC
        && a.range.start <= b.range.start
        && a.range.end <= b.range.end
}

/// The ranges of a macro expansion's tokens and nodes in the file it is
/// part of, rather than in its own text, and its tokens' hygiene
/// contexts.
#[derive(PartialEq, Eq)]
struct Spans {
    tokens: Box<[TokenOrigin]>,
    nodes: Box<[TextRange]>,
    expansion: bool,
}

impl SyntaxTree {
    pub(crate) fn new(
        text: Box<str>,
        kinds: Vec<SyntaxKind>,
        starts: Vec<u32>,
        nodes: Vec<NodeData>,
        remapped: Vec<(u32, SyntaxKind)>,
        edition: crate::Edition,
    ) -> SyntaxTree {
        debug_assert_eq!(kinds.len() + 1, starts.len());
        debug_assert_eq!(starts.last().copied(), Some(text.len() as u32));
        debug_assert!(!nodes.is_empty());
        SyntaxTree {
            parsed: Arc::new(ParsedTree {
                text,
                kinds,
                remapped,
                starts,
                nodes,
                parents: Parents::default(),
            }),
            edition,
            token_editions: Vec::new(),
            spans: None,
            cfg: None,
            outermost_call: None,
        }
    }

    pub fn cfg_options(&self) -> Option<&Arc<CfgOptions>> {
        self.cfg.as_ref()
    }

    /// Whether these are equally configured views of the same physical parse.
    pub fn shares_physical_parse(&self, other: &Self) -> bool {
        self.spans.is_none()
            && other.spans.is_none()
            && self.outermost_call.is_none()
            && other.outermost_call.is_none()
            && self.edition == other.edition
            && self.token_editions == other.token_editions
            && self.cfg == other.cfg
            && Arc::ptr_eq(&self.parsed, &other.parsed)
    }

    pub(crate) fn set_cfg_options(&mut self, cfg: Option<Arc<CfgOptions>>) {
        self.cfg = cfg;
    }

    /// For a macro expansion, the call in the source that led to it.
    pub fn outermost_call(&self) -> Option<TextRange> {
        self.outermost_call
    }

    pub(crate) fn set_outermost_call(&mut self, call: Option<TextRange>) {
        self.outermost_call = call;
    }

    pub(crate) fn set_token_editions(&mut self, editions: &[(u32, crate::Edition)]) {
        let token_starts = &self.parsed.starts[..self.parsed.kinds.len()];
        self.token_editions = editions
            .iter()
            .filter_map(|&(start, edition)| {
                (edition != self.edition)
                    .then(|| {
                        token_starts
                            .binary_search(&start)
                            .ok()
                            .map(|i| (i as u32, edition))
                    })
                    .flatten()
            })
            .collect();
        self.token_editions.sort_by_key(|&(i, _)| i);
    }

    /// Makes this tree a macro expansion's: `origins` are the expander's
    /// tokens, by the offset in this tree's text each starts at, in
    /// order, with where each came from. A token's range becomes its
    /// origin's (a composite token's, its parts' together), and a node's
    /// the range from its first token's to its last's if all its tokens
    /// are of one group and in order there, and `call_site` otherwise.
    pub fn set_origins(&mut self, origins: &[(u32, TokenOrigin)], call_site: TextRange) {
        self.set_origins_with_kind(origins, call_site, true);
    }

    /// Assigns physical-file origins without marking the tree as a macro expansion.
    pub(crate) fn set_source_origins(&mut self, origins: &[(u32, TokenOrigin)], range: TextRange) {
        self.set_origins_with_kind(origins, range, false);
    }

    fn set_origins_with_kind(
        &mut self,
        origins: &[(u32, TokenOrigin)],
        call_site: TextRange,
        expansion: bool,
    ) {
        let synthetic = TokenOrigin {
            range: call_site,
            group: TokenOrigin::SYNTHETIC,
            ctxt: 0,
        };
        let n = self.parsed.kinds.len();
        let mut tokens = Vec::with_capacity(n);
        let mut next = 0;
        for i in 0..n {
            let (start, end) = (self.parsed.starts[i], self.parsed.starts[i + 1]);
            while next < origins.len() && origins[next].0 < start {
                next += 1;
            }
            if self.parsed.kinds[i].is_trivia() {
                tokens.push(TokenOrigin {
                    range: TextRange::empty(call_site.start()),
                    group: TokenOrigin::TRIVIA,
                    ctxt: 0,
                });
                continue;
            }
            let first = next;
            while next < origins.len() && origins[next].0 < end {
                next += 1;
            }
            let parts = &origins[first..next];
            let token = match parts {
                [] => synthetic,
                [(_, one)] => *one,
                [(_, a), .., (_, b)] => {
                    if parts.windows(2).all(|w| in_order(w[0].1, w[1].1)) {
                        let end = b.range.end.max(a.range.start);
                        TokenOrigin {
                            range: TextRange::new(a.range.start, end),
                            ..*a
                        }
                    } else {
                        TokenOrigin {
                            ctxt: a.ctxt,
                            ..synthetic
                        }
                    }
                }
            };
            tokens.push(token);
        }
        // Counts before each token of synthetic tokens and of significant
        // tokens out of order with the significant token before them, and
        // the last significant token before each token and the first at
        // or after it.
        let mut synthetic_before = Vec::with_capacity(n + 1);
        let mut unordered_before = Vec::with_capacity(n + 1);
        let mut prev_sig = Vec::with_capacity(n + 1);
        let (mut synth, mut unordered) = (0u32, 0u32);
        let mut last: Option<usize> = None;
        for (i, t) in tokens.iter().enumerate() {
            synthetic_before.push(synth);
            unordered_before.push(unordered);
            prev_sig.push(last.map_or(u32::MAX, |l| l as u32));
            if t.group == TokenOrigin::TRIVIA {
                continue;
            }
            if t.source_group() == TokenOrigin::SYNTHETIC {
                synth += 1;
            }
            if last.is_some_and(|l| !in_order(tokens[l], *t)) {
                unordered += 1;
            }
            last = Some(i);
        }
        synthetic_before.push(synth);
        unordered_before.push(unordered);
        prev_sig.push(last.map_or(u32::MAX, |l| l as u32));
        let mut next_sig = vec![u32::MAX; n + 1];
        for i in (0..n).rev() {
            next_sig[i] = if tokens[i].group == TokenOrigin::TRIVIA {
                next_sig[i + 1]
            } else {
                i as u32
            };
        }
        let nodes = self
            .parsed
            .nodes
            .iter()
            .map(|node| {
                let (a, b) = (node.first_token as usize, node.end_token as usize);
                let (first, last) = (next_sig[a], prev_sig[b]);
                if first == u32::MAX || first as usize >= b || last == u32::MAX {
                    return TextRange::empty(call_site.start());
                }
                let (first, last) = (first as usize, last as usize);
                let clean = synthetic_before[b] == synthetic_before[a]
                    && unordered_before[last + 1] == unordered_before[first + 1];
                if clean {
                    let (start, end) = (tokens[first].range.start, tokens[last].range.end);
                    TextRange::new(start, end.max(start))
                } else {
                    call_site
                }
            })
            .collect();
        self.spans = Some(Arc::new(Spans {
            tokens: tokens.into(),
            nodes,
            expansion,
        }));
    }

    /// The hygiene context of token `index`: 0 outside macro expansions.
    pub fn token_ctxt(&self, index: usize) -> u32 {
        self.spans.as_ref().map_or(0, |s| s.tokens[index].ctxt)
    }

    /// Where token `index` came from: `None` outside macro expansions.
    pub fn token_origin(&self, index: usize) -> Option<TokenOrigin> {
        self.spans.as_ref().map(|s| s.tokens[index])
    }

    /// Whether this tree is a macro expansion's.
    pub fn is_expansion(&self) -> bool {
        self.spans.as_ref().is_some_and(|s| s.expansion)
    }

    /// Where a syntax error at `range` of this tree's own text is in its
    /// file: the range of the significant token it is at, or the one
    /// before it, for an expansion.
    pub fn map_text_range(&self, range: TextRange) -> TextRange {
        let Some(spans) = &self.spans else {
            return range;
        };
        let i = self
            .parsed
            .starts
            .partition_point(|&s| s <= range.start())
            .max(1)
            - 1;
        let sig = (i..self.parsed.kinds.len())
            .find(|&j| !self.parsed.kinds[j].is_trivia())
            .or_else(|| (0..i).rev().find(|&j| !self.parsed.kinds[j].is_trivia()));
        match sig {
            Some(j) => spans.tokens[j].range,
            None => spans.nodes[0],
        }
    }

    pub fn root(&self) -> SyntaxNode<'_> {
        self.node(NodeId::ROOT)
    }

    pub fn node(&self, id: NodeId) -> SyntaxNode<'_> {
        assert!(
            id.index() < self.parsed.nodes.len(),
            "{id:?} is out of range"
        );
        SyntaxNode { tree: self, id }
    }

    pub fn text(&self) -> &str {
        &self.parsed.text
    }

    /// Number of tokens, trivia included.
    pub fn token_count(&self) -> usize {
        self.parsed.kinds.len()
    }

    pub fn node_count(&self) -> usize {
        self.parsed.nodes.len()
    }

    /// Bytes in the source text and primary syntax tables, which clones share.
    pub fn heap_size(&self) -> usize {
        self.parsed.text.len()
            + self.parsed.kinds.capacity() * size_of::<SyntaxKind>()
            + self.parsed.starts.capacity() * size_of::<u32>()
            + self.parsed.nodes.capacity() * size_of::<NodeData>()
    }

    fn data(&self, id: NodeId) -> &NodeData {
        &self.parsed.nodes[id.index()]
    }

    fn token_range(&self, index: u32) -> TextRange {
        if let Some(spans) = &self.spans {
            return spans.tokens[index as usize].range;
        }
        self.raw_token_range(index)
    }

    fn raw_token_range(&self, index: u32) -> TextRange {
        let i = index as usize;
        TextRange::new(self.parsed.starts[i], self.parsed.starts[i + 1])
    }

    fn range_of_tokens(&self, first: u32, end: u32) -> TextRange {
        TextRange::new(
            self.parsed.starts[first as usize],
            self.parsed.starts[end as usize],
        )
    }

    /// Checks the invariants that make the tree lossless: every token
    /// belongs to the root, every node lies inside its parent, and a
    /// node's children and tokens tile its range in order.
    pub fn validate(&self) -> Result<(), String> {
        if self.parsed.starts.first() != Some(&0)
            || self.parsed.starts.last() != Some(&(self.parsed.text.len() as u32))
            || self.parsed.starts.windows(2).any(|w| w[0] >= w[1])
        {
            return Err("tokens do not tile the text".into());
        }
        let root = &self.parsed.nodes[0];
        if root.first_token != 0 || root.end_token as usize != self.parsed.kinds.len() {
            return Err("root does not cover every token".into());
        }
        if root.descendants as usize != self.parsed.nodes.len() - 1 {
            return Err("root does not contain every node".into());
        }
        for (i, node) in self.parsed.nodes.iter().enumerate() {
            let id = NodeId(i as u32);
            if node.first_token > node.end_token {
                return Err(format!("{id:?} ends before it starts"));
            }
            if i + node.descendants as usize >= self.parsed.nodes.len() {
                return Err(format!("{id:?} has descendants past the end"));
            }
            let mut pos = node.first_token;
            let mut child = i + 1;
            let end_child = i + 1 + node.descendants as usize;
            while child < end_child {
                let c = &self.parsed.nodes[child];
                if c.first_token < pos || c.end_token > node.end_token {
                    return Err(format!(
                        "{:?} is out of order or outside {id:?}",
                        NodeId(child as u32)
                    ));
                }
                pos = c.end_token;
                child += 1 + c.descendants as usize;
            }
            if child != end_child {
                return Err(format!("{id:?} has a child crossing its end"));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for SyntaxTree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.root(), f)
    }
}

/// A node in a [`SyntaxTree`].
#[derive(Clone, Copy)]
pub struct SyntaxNode<'t> {
    tree: &'t SyntaxTree,
    id: NodeId,
}

impl<'t> SyntaxNode<'t> {
    pub fn id(self) -> NodeId {
        self.id
    }

    pub fn tree(self) -> &'t SyntaxTree {
        self.tree
    }

    pub fn kind(self) -> SyntaxKind {
        self.data().kind
    }

    /// The node's range in its file: in a macro expansion's tree, where
    /// its tokens came from (see [`SyntaxTree::set_origins`]).
    pub fn text_range(self) -> TextRange {
        if let Some(spans) = &self.tree.spans {
            return spans.nodes[self.id.index()];
        }
        self.raw_range()
    }

    /// The node's range in its tree's own text.
    pub fn raw_range(self) -> TextRange {
        let data = self.data();
        self.tree.range_of_tokens(data.first_token, data.end_token)
    }

    pub fn text(self) -> &'t str {
        &self.tree.parsed.text[self.raw_range()]
    }

    /// The hygiene context of the node's first significant token: 0 outside
    /// macro expansions.
    pub fn ctxt(self) -> u32 {
        let data = self.data();
        let Some(spans) = &self.tree.spans else {
            return 0;
        };
        let first = (data.first_token as usize..data.end_token as usize)
            .find(|&i| !self.tree.parsed.kinds[i].is_trivia());
        first.map_or(0, |i| spans.tokens[i].ctxt)
    }

    /// Child nodes, without tokens.
    pub fn children(self) -> Children<'t> {
        Children {
            tree: self.tree,
            next: self.id.0 + 1,
            end: self.id.0 + 1 + self.data().descendants,
        }
    }

    /// Child nodes and tokens, in source order.
    pub fn children_with_tokens(self) -> ChildrenWithTokens<'t> {
        let data = self.data();
        ChildrenWithTokens {
            tree: self.tree,
            next_token: data.first_token,
            end_token: data.end_token,
            next_child: self.id.0 + 1,
            end_child: self.id.0 + 1 + data.descendants,
        }
    }

    /// This node and every node below it, in preorder.
    pub fn descendants(self) -> impl ExactSizeIterator<Item = SyntaxNode<'t>> + 't {
        let tree = self.tree;
        let start = self.id.0;
        (start..start + 1 + self.data().descendants).map(move |i| SyntaxNode {
            tree,
            id: NodeId(i),
        })
    }

    /// The tokens of this node, trivia included.
    pub fn tokens(self) -> impl ExactSizeIterator<Item = SyntaxToken<'t>> + 't {
        let tree = self.tree;
        let data = self.data();
        (data.first_token..data.end_token).map(move |index| SyntaxToken { tree, index })
    }

    pub fn first_child(self) -> Option<SyntaxNode<'t>> {
        self.children().next()
    }

    /// The node directly containing this one. The first call builds a
    /// parent table for the whole tree.
    pub fn parent(self) -> Option<SyntaxNode<'t>> {
        let parents = self.tree.parsed.parents.0.get_or_init(|| {
            let nodes = &self.tree.parsed.nodes;
            let mut parents = vec![u32::MAX; nodes.len()].into_boxed_slice();
            for (id, node) in nodes.iter().enumerate() {
                let end = id + node.descendants as usize;
                let mut child = id + 1;
                while child <= end {
                    parents[child] = id as u32;
                    child += nodes[child].descendants as usize + 1;
                }
            }
            parents
        });
        let parent = parents[self.id.0 as usize];
        (parent != u32::MAX).then_some(SyntaxNode {
            id: NodeId(parent),
            ..self
        })
    }

    fn data(self) -> &'t NodeData {
        self.tree.data(self.id)
    }
}

impl PartialEq for SyntaxNode<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.id == other.id
    }
}

impl Eq for SyntaxNode<'_> {}

impl std::hash::Hash for SyntaxNode<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self.tree, state);
        self.id.hash(state);
    }
}

impl fmt::Display for SyntaxNode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

/// `KIND@start..end`; with `{:#?}`, the whole subtree, one element per line
/// and indented by depth.
impl fmt::Debug for SyntaxNode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}@{:?}", self.kind(), self.text_range())?;
        if !f.alternate() {
            return Ok(());
        }
        writeln!(f)?;
        let mut stack = vec![self.children_with_tokens()];
        while let Some(children) = stack.last_mut() {
            let Some(element) = children.next() else {
                stack.pop();
                continue;
            };
            let depth = stack.len();
            write!(f, "{:width$}", "", width = 2 * depth)?;
            match element {
                SyntaxElement::Node(node) => {
                    writeln!(f, "{node:?}")?;
                    stack.push(node.children_with_tokens());
                }
                SyntaxElement::Token(token) => writeln!(f, "{token:?}")?,
            }
        }
        Ok(())
    }
}

/// A token in a [`SyntaxTree`]. Composite punctuation (`::`, `>>=`) is one
/// token here, though the lexer produced one per character.
#[derive(Clone, Copy)]
pub struct SyntaxToken<'t> {
    tree: &'t SyntaxTree,
    index: u32,
}

impl<'t> SyntaxToken<'t> {
    pub fn edition(self) -> crate::Edition {
        self.tree
            .token_editions
            .binary_search_by_key(&self.index, |&(i, _)| i)
            .map_or(self.tree.edition, |i| self.tree.token_editions[i].1)
    }
    /// Before contextual-keyword classification, as macro token trees require.
    pub fn lexical_kind(self) -> SyntaxKind {
        self.tree
            .parsed
            .remapped
            .binary_search_by_key(&self.index, |&(index, _)| index)
            .map_or_else(|_| self.kind(), |i| self.tree.parsed.remapped[i].1)
    }
    pub fn index(self) -> usize {
        self.index as usize
    }

    pub fn kind(self) -> SyntaxKind {
        self.tree.parsed.kinds[self.index as usize]
    }

    pub fn text_range(self) -> TextRange {
        self.tree.token_range(self.index)
    }

    /// The token's range in its tree's own text.
    pub fn raw_range(self) -> TextRange {
        self.tree.raw_token_range(self.index)
    }

    pub fn text(self) -> &'t str {
        &self.tree.parsed.text[self.raw_range()]
    }

    /// The token's hygiene context: 0 outside macro expansions.
    pub fn ctxt(self) -> u32 {
        self.tree.token_ctxt(self.index as usize)
    }

    pub fn tree(self) -> &'t SyntaxTree {
        self.tree
    }
}

impl PartialEq for SyntaxToken<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.index == other.index
    }
}

impl Eq for SyntaxToken<'_> {}

impl fmt::Display for SyntaxToken<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

/// `KIND@start..end "text"`, with text past 21 bytes elided.
impl fmt::Debug for SyntaxToken<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}@{:?} ", self.kind(), self.text_range())?;
        let text = self.text();
        if text.len() < 25 {
            return write!(f, "{text:?}");
        }
        let cut = (21..25).find(|&i| text.is_char_boundary(i)).unwrap();
        write!(f, "{:?}", format!("{} ...", &text[..cut]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxElement<'t> {
    Node(SyntaxNode<'t>),
    Token(SyntaxToken<'t>),
}

impl<'t> SyntaxElement<'t> {
    pub fn kind(self) -> SyntaxKind {
        match self {
            SyntaxElement::Node(node) => node.kind(),
            SyntaxElement::Token(token) => token.kind(),
        }
    }

    pub fn text_range(self) -> TextRange {
        match self {
            SyntaxElement::Node(node) => node.text_range(),
            SyntaxElement::Token(token) => token.text_range(),
        }
    }

    /// The element's range in its tree's own text.
    pub fn raw_range(self) -> TextRange {
        match self {
            SyntaxElement::Node(node) => node.raw_range(),
            SyntaxElement::Token(token) => token.raw_range(),
        }
    }

    pub fn into_node(self) -> Option<SyntaxNode<'t>> {
        match self {
            SyntaxElement::Node(node) => Some(node),
            SyntaxElement::Token(_) => None,
        }
    }

    pub fn into_token(self) -> Option<SyntaxToken<'t>> {
        match self {
            SyntaxElement::Node(_) => None,
            SyntaxElement::Token(token) => Some(token),
        }
    }
}

/// See [`SyntaxNode::children`].
#[derive(Clone)]
pub struct Children<'t> {
    tree: &'t SyntaxTree,
    next: u32,
    end: u32,
}

impl<'t> Iterator for Children<'t> {
    type Item = SyntaxNode<'t>;

    fn next(&mut self) -> Option<SyntaxNode<'t>> {
        if self.next >= self.end {
            return None;
        }
        let id = NodeId(self.next);
        self.next += 1 + self.tree.data(id).descendants;
        Some(SyntaxNode {
            tree: self.tree,
            id,
        })
    }
}

impl FusedIterator for Children<'_> {}

/// See [`SyntaxNode::children_with_tokens`]. Walks the node's tokens and
/// its child nodes side by side; a child is yielded when the walk reaches
/// its first token, and the walk then resumes after the child's last.
#[derive(Clone)]
pub struct ChildrenWithTokens<'t> {
    tree: &'t SyntaxTree,
    next_token: u32,
    end_token: u32,
    next_child: u32,
    end_child: u32,
}

impl<'t> Iterator for ChildrenWithTokens<'t> {
    type Item = SyntaxElement<'t>;

    fn next(&mut self) -> Option<SyntaxElement<'t>> {
        if self.next_child < self.end_child {
            let id = NodeId(self.next_child);
            let child = self.tree.data(id);
            if child.first_token <= self.next_token {
                self.next_child += 1 + child.descendants;
                self.next_token = child.end_token;
                return Some(SyntaxElement::Node(SyntaxNode {
                    tree: self.tree,
                    id,
                }));
            }
        }
        if self.next_token < self.end_token {
            let index = self.next_token;
            self.next_token += 1;
            return Some(SyntaxElement::Token(SyntaxToken {
                tree: self.tree,
                index,
            }));
        }
        None
    }
}

impl FusedIterator for ChildrenWithTokens<'_> {}
