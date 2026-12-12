#![cfg(feature = "lean")]
#![allow(clippy::expect_used)] // A missing parse result or node fails the fixture.

use ix_trace_rs::trace;
use quire_code_parse::{parse_file, Language};

#[trace("TC-196", "FR-013-AC-16")]
#[test]
fn lean_tree_exposes_namespace_theorem_and_comments() {
    let source = r#"module
namespace Example.Nested
/- outer /- nested -/ comment -/
-- The following theorem has a quoted name.
@[simp] public theorem «α proof» : True := True.intro
end Example.Nested
"#;
    let parsed = parse_file(Language::Lean, "Example.lean", source).expect("produces a tree");
    let root = parsed.root_node();
    assert!(parsed.syntax_error().is_none(), "{}", root.to_sexp());
    assert!(parsed.diagnostic().is_none());

    let mut cursor = root.walk();
    let top_level: Vec<_> = root.named_children(&mut cursor).collect();
    let namespace = top_level
        .iter()
        .find(|node| node.kind() == "namespace")
        .expect("namespace command");
    let name = namespace
        .child_by_field_name("name")
        .expect("namespace name");
    assert_eq!(&source[name.byte_range()], "Example.Nested");

    let comment = top_level
        .iter()
        .find(|node| node.kind() == "block_comment")
        .expect("block comment");
    assert_eq!(
        &source[comment.byte_range()],
        "/- outer /- nested -/ comment -/"
    );
    assert!(top_level.iter().any(|node| node.kind() == "line_comment"));

    let declaration = top_level
        .iter()
        .find(|node| node.kind() == "declaration")
        .expect("theorem declaration");
    let mut cursor = declaration.walk();
    let children: Vec<_> = declaration.named_children(&mut cursor).collect();
    assert!(children.iter().any(|node| node.kind() == "attributes"));
    assert!(children.iter().any(|node| node.kind() == "public"));
    let theorem = children
        .iter()
        .find(|node| node.kind() == "theorem")
        .expect("theorem node");
    let name = theorem.child_by_field_name("name").expect("theorem name");
    assert_eq!(&source[name.byte_range()], "«α proof»");
}

#[trace("TC-197", "FR-013-AC-3", "FR-013-AC-16")]
#[test]
fn lean_malformed_theorem_signature_or_pattern_is_structural() {
    for source in [
        "namespace Example\ntheorem broken (h : ) : True := True.intro\nend Example\n",
        "theorem broken : Nat → True\n  | (n + ) => True.intro\n  | _ => True.intro\n",
    ] {
        let parsed = parse_file(Language::Lean, "Broken.lean", source).expect("retains the tree");
        let diagnostic = parsed
            .diagnostic()
            .expect("malformed signature or equation pattern is structural");
        assert_eq!(diagnostic.file(), "Broken.lean");
        assert_eq!(diagnostic.line(), 2);
        assert!(parsed.syntax_error().is_some());
        assert!(parsed.root_node().has_error());
    }
}

#[trace("TC-198", "FR-013-AC-10", "FR-013-AC-13", "FR-013-AC-16")]
#[test]
fn lean_error_in_a_retained_proof_term_is_body_local() {
    for source in [
        "theorem broken : True := by\n  exact (True.intro + )\n",
        "theorem broken : Nat → True\n  | 0 => (True.intro + )\n  | _ => True.intro\n",
    ] {
        let parsed = parse_file(Language::Lean, "Proof.lean", source).expect("retains the tree");
        let syntax = parsed.syntax_error().expect("malformed proof is reported");
        assert_eq!(syntax.file(), "Proof.lean");
        assert_eq!(syntax.line(), 2);
        assert!(
            parsed.diagnostic().is_none(),
            "{}",
            parsed.root_node().to_sexp()
        );
    }
}
