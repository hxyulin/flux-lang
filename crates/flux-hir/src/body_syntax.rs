//! Sparse syntax indices used to skip subtrees during body collection.

use flux_syntax::{NodeId, SyntaxKind, SyntaxNode};

#[derive(Debug)]
pub(crate) struct BodySyntax {
    collection: Box<[NodeId]>,
    serial: Box<[NodeId]>,
}

impl BodySyntax {
    pub(crate) fn new(root: SyntaxNode<'_>) -> Self {
        let mut collection = Vec::new();
        let mut serial = Vec::new();
        for node in root.descendants() {
            let kind = node.kind();
            if needs_collection(kind) {
                collection.push(node.id());
            }
            if needs_serial_lowering(kind) {
                serial.push(node.id());
            }
        }
        Self {
            collection: collection.into_boxed_slice(),
            serial: serial.into_boxed_slice(),
        }
    }

    pub(crate) fn collects(&self, node: SyntaxNode<'_>) -> bool {
        contains(&self.collection, node)
    }

    pub(crate) fn needs_walk(&self, node: SyntaxNode<'_>) -> bool {
        // Keep ancestors of conditional attributes in the walk so profile
        // observations still take place in source order.
        self.collects(node) || self.lowers_serially(node)
    }

    pub(crate) fn lowers_serially(&self, node: SyntaxNode<'_>) -> bool {
        contains(&self.serial, node)
    }
}

fn contains(ids: &[NodeId], node: SyntaxNode<'_>) -> bool {
    let start = node.id();
    ids.get(ids.partition_point(|&id| id < start))
        .is_some_and(|id| id.index() - start.index() < node.descendants().len())
}

pub(crate) fn needs_collection(kind: SyntaxKind) -> bool {
    crate::item_tree::is_item_kind(kind)
        || matches!(
            kind,
            SyntaxKind::MACRO_EXPR | SyntaxKind::MACRO_TYPE | SyntaxKind::CALL_EXPR
        )
}

pub(crate) fn needs_serial_lowering(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ATTR
            | SyntaxKind::MACRO_CALL
            | SyntaxKind::MACRO_EXPR
            | SyntaxKind::MACRO_PAT
            | SyntaxKind::MACRO_TYPE
    )
}

#[test]
fn indexed_subtrees_match_the_syntax_walk() {
    let parse = flux_syntax::parse_source_file(
        "fn first() { 0; }\n\
         fn second() { #[cfg(unix)] let _ = 1; f(g()); { const X: u32 = 2; m!(X); } }\n\
         fn last() -> ty!() { 0 }",
    );
    let index = BodySyntax::new(parse.root());
    for node in parse.root().descendants() {
        assert_eq!(
            index.collects(node),
            node.descendants().any(|n| needs_collection(n.kind()))
        );
        assert_eq!(
            index.lowers_serially(node),
            node.descendants().any(|n| needs_serial_lowering(n.kind()))
        );
    }
}
