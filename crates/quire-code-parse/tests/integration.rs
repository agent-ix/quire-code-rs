//! External consumer tests.
//!
//! This file compiles as its own crate, linking only `quire_code_parse`'s
//! public API — the same position a real consumer (`quire-rs`,
//! `filament-ide-rs`, a daemon) is in. It never names `quire-code-rs`, the
//! fact model, the type environment, the call resolver or the record
//! emitter, so a passing run of this file is itself evidence for
//! FR-013-AC-1 and FR-013-CON-2, not just an assertion of them.
//!
//! The crate's `unwrap_used`/`expect_used`/`panic` denials apply to this
//! package's every target, including this one; a test asserting on failure
//! is what those macros are for, so they are allowed here explicitly rather
//! than the crate's production-code denial being relaxed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ix_trace_rs::trace;
use quire_code_parse::{parse_file, Language};

#[cfg(feature = "rust")]
// a consumer parses Rust source and walks the tree with
// tree-sitter's own Node/TreeCursor API.
#[trace("TC-135", "FR-013-AC-1")]
#[test]
fn consumer_parses_rust_and_walks_the_tree() {
    let source = "pub struct Store {\n    pub n: u32,\n}\n\nimpl Store {\n    pub fn n(&self) -> u32 { self.n }\n}\n";
    let parsed = parse_file(Language::Rust, "src/store.rs", source).expect("parses cleanly");

    let mut cursor = parsed.root_node().walk();
    let kinds: Vec<&str> = parsed
        .root_node()
        .children(&mut cursor)
        .map(|n| n.kind())
        .collect();
    assert_eq!(kinds, vec!["struct_item", "impl_item"]);
}

#[cfg(feature = "python")]
// the Python grammar parses and walks the same way.
#[trace("TC-146")]
#[test]
fn consumer_parses_python_and_walks_the_tree() {
    let source = "def helper(x):\n    return x + 1\n";
    let parsed = parse_file(Language::Python, "tool/main.py", source).expect("parses cleanly");
    assert_eq!(parsed.root_node().kind(), "module");
    let function = parsed
        .root_node()
        .named_child(0)
        .expect("one top-level statement");
    assert_eq!(function.kind(), "function_definition");
}

#[cfg(feature = "typescript")]
// the TypeScript and TSX grammars both parse and walk.
#[trace("TC-147")]
#[test]
fn consumer_parses_typescript_and_tsx_and_walks_the_tree() {
    let ts_source = "export function render(node: string): string { return node; }\n";
    let ts = parse_file(Language::TypeScript, "src/render.ts", ts_source).expect("parses cleanly");
    assert_eq!(ts.root_node().kind(), "program");

    let tsx_source = "export function App() { return <div />; }\n";
    let tsx = parse_file(Language::Tsx, "src/App.tsx", tsx_source).expect("parses cleanly");
    assert_eq!(tsx.root_node().kind(), "program");
}

#[cfg(feature = "rust")]
// a declaration-structure error returns `Ok` with a
// diagnostic naming the one-based line, never an empty or default result with
// no way to tell it apart from a clean parse.
#[trace("TC-136", "FR-013-AC-3")]
#[test]
fn syntax_error_file_returns_ok_with_a_named_diagnostic() {
    let source = "pub fn broken(x: u32) -> u32 {\n    x +\n";
    let parsed = parse_file(Language::Rust, "src/broken.rs", source).expect("tree still produced");
    let diagnostic = parsed
        .diagnostic()
        .expect("an unbalanced top-level item is a declaration-structure error");
    assert!(
        diagnostic.line() >= 1,
        "line is one-based and always present"
    );
}

#[cfg(feature = "rust")]
// a body-local syntax error — inside one declaration's
// own expression, a sibling declaration intact — returns `Ok`, not `Err`.
// This is the case `filament-ide-rs` needs: a file mid-edit almost always
// carries exactly this shape of error, and the API must still hand back a
// walkable tree, not a hard failure, or live editing gets `Err` on every
// keystroke.
#[trace("TC-151", "FR-013-AC-10")]
#[test]
fn body_local_syntax_error_still_returns_ok_with_a_walkable_tree() {
    let source = "pub fn broken() -> u32 { 1 + }\npub fn intact() -> u32 { 2 }\n";
    let parsed =
        parse_file(Language::Rust, "src/mid_edit.rs", source).expect("body-local error is Ok");
    assert!(
        parsed.root_node().has_error(),
        "the body-local error is still visible to a caller that looks"
    );
    let mut cursor = parsed.root_node().walk();
    let kinds: Vec<&str> = parsed
        .root_node()
        .children(&mut cursor)
        .map(|n| n.kind())
        .collect();
    assert_eq!(
        kinds,
        vec!["function_item", "function_item"],
        "both declarations keep their own recognizable, walkable kind"
    );
}

#[cfg(feature = "rust")]
// the tree tree-sitter produced is reachable through
// `Ok(ParsedFile)` even when `diagnostic()` is `Some` — a hard diagnostic is
// never the price of losing the tree, and it is never gated behind `Err`
// either (PLAT-841 PR #22 review finding FND-005).
#[trace("TC-154", "FR-013-AC-9")]
#[test]
fn syntax_error_still_carries_the_tree_it_names_a_diagnostic_against() {
    let source = "pub fn broken(x: u32) -> u32 {\n    x +\n";
    let parsed = parse_file(Language::Rust, "src/broken.rs", source).expect("tree still produced");
    assert!(parsed.diagnostic().is_some());
    assert_eq!(parsed.root_node().kind(), "source_file");
    assert_eq!(parsed.source(), source);
}

#[cfg(feature = "python")]
// the same hard-diagnostic rule holds for Python, not just Rust.
#[trace("TC-148")]
#[test]
fn syntax_error_file_returns_diagnostic_for_python_too() {
    let source = "def broken(\n    pass\n";
    let parsed =
        parse_file(Language::Python, "tool/broken.py", source).expect("tree still produced");
    assert!(
        parsed.diagnostic().is_some(),
        "an unclosed parameter list is a declaration-structure error"
    );
}

#[cfg(feature = "rust")]
// parsing the same bytes twice, independently, yields
// the same tree structure both times.
#[trace("TC-149", "FR-013-AC-5")]
#[test]
fn identical_input_yields_identical_tree_structure_across_independent_parses() {
    let source = "pub struct Store { pub n: u32 }\n\
                  impl Store {\n\
                 \x20   pub fn n(&self) -> u32 { self.n }\n\
                  }\n";

    let first = parse_file(Language::Rust, "fixtures/sample.rs", source).expect("parses cleanly");
    let second = parse_file(Language::Rust, "fixtures/sample.rs", source).expect("parses cleanly");

    assert_eq!(first.root_node().to_sexp(), second.root_node().to_sexp());
}

#[cfg(feature = "rust")]
// the returned value's source outlives the call and
// slices from it stay valid — proven by returning a slice from a helper and
// reading it after the helper's own locals are gone.
#[trace("TC-150", "FR-013-AC-2")]
#[test]
fn parsed_file_source_outlives_the_call_that_produced_it() {
    fn parse_and_return<'src>(source: &'src str) -> quire_code_parse::ParsedFile<'src> {
        parse_file(Language::Rust, "src/lib.rs", source).expect("parses cleanly")
    }

    let owned = String::from("pub fn kept() -> u32 { 7 }\n");
    let parsed = parse_and_return(&owned);
    assert_eq!(parsed.source(), owned.as_str());
}

#[cfg(feature = "rust")]
// the tree's rendered structure matches a golden
// s-expression committed to the repo, not just another tree produced by the
// same process in the same test run. TC-142/TC-149 only prove determinism
// within one process; a golden file is what would catch drift across a
// tree-sitter version bump or a different machine, since the committed
// fixture is graded against, not regenerated by, the test that reads it.
#[trace("TC-155", "FR-013-AC-5")]
#[test]
fn tree_structure_matches_a_golden_fixture_committed_across_process_boundaries() {
    let source = include_str!("fixtures/determinism.rs.txt");
    let golden = include_str!("fixtures/determinism.sexp");
    let parsed =
        parse_file(Language::Rust, "fixtures/determinism.rs.txt", source).expect("parses cleanly");
    assert_eq!(parsed.root_node().to_sexp(), golden.trim_end());
}

#[cfg(feature = "typescript")]
// a class method tree-sitter could not
// resolve at all, nested inside a `namespace` two levels deep from root
// (`namespace` > `class` > method), trips the structural check the same way
// a top-level item would — exercising `class_body`'s own unconditional
// container status from inside a `namespace`, not only at the top level.
#[trace("TC-168", "FR-013-AC-3")]
#[test]
fn unresolvable_class_method_in_a_namespace_counts_as_a_declaration_structure_error() {
    let source = "namespace NS {\n    class C {\n        m(: void { }\n    }\n}\n";
    let parsed =
        parse_file(Language::TypeScript, "src/ns_broken.ts", source).expect("tree still produced");
    assert!(
        parsed.diagnostic().is_some(),
        "a method with a malformed parameter list, nested inside a namespaced class, must still be caught"
    );
}

#[cfg(feature = "bash")]
const SHELL_SOURCE: &str = "#!/usr/bin/env bash\n# Deploys the thing.\n\ndeploy() {\n  local out\n  out=$(git rev-parse HEAD)\n  cat <<EOF\nrev $out\nEOF\n}\n";

#[cfg(feature = "bash")]
// the Bash grammar parses a script with a comment header, a function,
// a heredoc and a `$( )` substitution, and the tree walks.
#[trace("TC-189")]
#[test]
fn consumer_parses_shell_and_walks_the_tree() {
    let parsed =
        parse_file(Language::Bash, "scripts/deploy.sh", SHELL_SOURCE).expect("parses cleanly");
    assert!(parsed.diagnostic().is_none());
    assert!(parsed.syntax_error().is_none());
    let root = parsed.root_node();
    assert_eq!(root.kind(), "program");
    let mut cursor = root.walk();
    let kinds: Vec<_> = root.named_children(&mut cursor).map(|n| n.kind()).collect();
    assert_eq!(kinds, vec!["comment", "comment", "function_definition"]);
    let sexp = root.to_sexp();
    assert!(sexp.contains("command_substitution"), "{sexp}");
    assert!(sexp.contains("heredoc_redirect"), "{sexp}");
}

#[cfg(feature = "c")]
// The C feature exposes its grammar through the same borrowed parse API.
#[trace("TC-196", "FR-013-AC-1", "FR-013-CON-3")]
#[test]
fn consumer_parses_c_and_walks_the_tree() {
    let source = "struct Store { int value; };\nint get_value(struct Store *store) { return store->value; }\n";
    let parsed = parse_file(Language::C, "src/store.c", source).expect("parses cleanly");
    assert!(parsed.diagnostic().is_none());
    assert_eq!(parsed.root_node().kind(), "translation_unit");
    assert!(parsed.root_node().to_sexp().contains("function_definition"));
}

#[cfg(feature = "cpp")]
// The C++ feature exposes its grammar through the same borrowed parse API.
#[trace("TC-197", "FR-013-AC-1", "FR-013-CON-3")]
#[test]
fn consumer_parses_cpp_and_walks_the_tree() {
    let source =
        "struct Store { int value; };\nint get_value(const Store &store) { return store.value; }\n";
    let parsed = parse_file(Language::Cpp, "src/store.cpp", source).expect("parses cleanly");
    assert!(parsed.diagnostic().is_none());
    assert_eq!(parsed.root_node().kind(), "translation_unit");
    assert!(parsed.root_node().to_sexp().contains("function_definition"));
}

#[cfg(feature = "cpp")]
// C++ test-framework invocations remain ordinary raw call nodes for consumers
// to classify, without this parse layer assigning test semantics to them.
#[trace("TC-198", "FR-013-AC-1")]
#[test]
fn consumer_walks_raw_cpp_test_macro_calls() {
    let source = "void register_tests() {\n\
        TEST(Trace, smoke);\n\
        TEST_F(TraceFixture, fixture_case);\n\
        TEST_P(TraceSuite, parameter_case);\n\
        IGNORE_TEST(Trace, disabled_case);\n\
        TEST_GROUP(TraceGroup);\n\
        TEST_GROUP_BASE(TraceChild, TraceBase);\n\
    }\n";
    let parsed = parse_file(Language::Cpp, "tests/raw_macros.cpp", source).expect("parses");
    assert!(parsed.diagnostic().is_none());

    let mut pending = vec![parsed.root_node()];
    let mut calls = Vec::new();
    while let Some(node) = pending.pop() {
        if node.kind() == "call_expression" {
            calls.push(node);
        }
        if node.child_count() > 0 {
            let mut cursor = node.walk();
            pending.extend(node.children(&mut cursor));
        }
    }
    calls.reverse();
    let expected: [(&str, &[&str]); 6] = [
        ("TEST", &["Trace", "smoke"]),
        ("TEST_F", &["TraceFixture", "fixture_case"]),
        ("TEST_P", &["TraceSuite", "parameter_case"]),
        ("IGNORE_TEST", &["Trace", "disabled_case"]),
        ("TEST_GROUP", &["TraceGroup"]),
        ("TEST_GROUP_BASE", &["TraceChild", "TraceBase"]),
    ];
    assert_eq!(calls.len(), expected.len());
    for (call, (expected_name, expected_arguments)) in calls.iter().zip(expected) {
        let function = call
            .child_by_field_name("function")
            .expect("call has a function field");
        assert_eq!(function.kind(), "identifier");
        assert_eq!(
            function.utf8_text(source.as_bytes()).expect("UTF-8 source"),
            expected_name
        );
        let arguments = call
            .child_by_field_name("arguments")
            .expect("call has an argument list");
        assert_eq!(arguments.kind(), "argument_list");
        let mut cursor = arguments.walk();
        let argument_text: Vec<_> = arguments
            .named_children(&mut cursor)
            .map(|argument| argument.utf8_text(source.as_bytes()).expect("UTF-8 source"))
            .collect();
        assert_eq!(argument_text, expected_arguments);
    }
}

#[cfg(feature = "cpp")]
// Namespace-scope GoogleTest syntax is a function definition without an
// explicit return type, and remains visible as that raw grammar node.
#[trace("TC-203", "FR-013-AC-1")]
#[test]
fn consumer_walks_namespace_scope_cpp_test_macro_definition() {
    let source = "TEST(Suite, Case) {}\n";
    let parsed = parse_file(Language::Cpp, "tests/adapter_input.cpp", source).expect("parses");
    assert!(parsed.diagnostic().is_none());
    let definition = parsed
        .root_node()
        .named_child(0)
        .expect("one namespace-scope definition");
    assert_eq!(definition.kind(), "function_definition");
    assert_eq!(
        definition
            .utf8_text(source.as_bytes())
            .expect("UTF-8 source"),
        "TEST(Suite, Case) {}"
    );
}

#[cfg(feature = "cpp")]
// A malformed raw test-macro header is a structural diagnostic, even though
// it has the same namespace-scope function-definition shape when valid.
#[trace("TC-204", "FR-013-AC-3")]
#[test]
fn malformed_namespace_scope_cpp_test_macro_header_is_diagnosed() {
    let source = "TEST(Suite,, Case) {}\n";
    let parsed = parse_file(Language::Cpp, "tests/broken_adapter_input.cpp", source)
        .expect("tree-sitter still produces a tree");
    assert!(
        parsed.diagnostic().is_some(),
        "malformed raw test-macro header must produce a structural diagnostic"
    );
}

#[cfg(any(feature = "c", feature = "cpp"))]
// C-family test-framework macro definitions retain their unexpanded
// parameter and replacement-list nodes for the consumer to interpret.
#[trace("TC-201", "FR-013-AC-1")]
#[test]
fn consumer_walks_raw_c_family_test_macro_definitions_and_bodies() {
    fn assert_macro_definitions(language: Language, file: &str, source: &str) {
        let parsed = parse_file(language, file, source).expect("parses macro definitions");
        assert!(parsed.diagnostic().is_none());

        let mut pending = vec![parsed.root_node()];
        let mut definitions = Vec::new();
        while let Some(node) = pending.pop() {
            if node.kind() == "preproc_function_def" {
                definitions.push(node);
            }
            if node.child_count() > 0 {
                let mut cursor = node.walk();
                pending.extend(node.children(&mut cursor));
            }
        }
        definitions.reverse();
        let expected: [(&str, &[&str]); 6] = [
            ("TEST", &["Suite", "Name"]),
            ("TEST_F", &["Fixture", "Name"]),
            ("TEST_P", &["Suite", "Name"]),
            ("IGNORE_TEST", &["Suite", "Name"]),
            ("TEST_GROUP", &["Group"]),
            ("TEST_GROUP_BASE", &["Group", "Base"]),
        ];
        assert_eq!(definitions.len(), expected.len());
        for (definition, (expected_name, expected_parameters)) in definitions.iter().zip(expected) {
            let name = definition
                .child_by_field_name("name")
                .expect("macro definition has a name");
            assert_eq!(name.kind(), "identifier");
            assert_eq!(
                name.utf8_text(source.as_bytes()).expect("UTF-8 source"),
                expected_name
            );
            let parameters = definition
                .child_by_field_name("parameters")
                .expect("function-like macro has parameters");
            assert_eq!(parameters.kind(), "preproc_params");
            let mut cursor = parameters.walk();
            let parameter_text: Vec<_> = parameters
                .named_children(&mut cursor)
                .map(|parameter| {
                    parameter
                        .utf8_text(source.as_bytes())
                        .expect("UTF-8 source")
                })
                .collect();
            assert_eq!(parameter_text, expected_parameters);
            let body = definition
                .child_by_field_name("value")
                .expect("macro definition retains its replacement list");
            assert_eq!(body.kind(), "preproc_arg");
            let body_text = body.utf8_text(source.as_bytes()).expect("UTF-8 source");
            assert!(body_text.contains('{'), "{body_text}");
            assert!(body_text.contains('}'), "{body_text}");
        }
    }

    let source = "#define TEST(Suite, Name) void Suite##Name() { int value = 0; }\n\
        #define TEST_F(Fixture, Name) void Fixture##Name() { int value = 0; }\n\
        #define TEST_P(Suite, Name) void Suite##Name() { int value = 0; }\n\
        #define IGNORE_TEST(Suite, Name) void Suite##Name() { int value = 0; }\n\
        #define TEST_GROUP(Group) struct Group { int value; }\n\
        #define TEST_GROUP_BASE(Group, Base) struct Group : Base { int value; }\n";
    #[cfg(feature = "c")]
    assert_macro_definitions(Language::C, "tests/raw_macro_definitions.c", source);
    #[cfg(feature = "cpp")]
    assert_macro_definitions(Language::Cpp, "tests/raw_macro_definitions.cpp", source);
    #[cfg(not(any(feature = "c", feature = "cpp")))]
    let _ = assert_macro_definitions;
}

#[cfg(any(feature = "c", feature = "cpp"))]
// A malformed function-like macro header is a structural grammar error for
// each enabled C family route.
#[trace("TC-202", "FR-013-AC-3")]
#[test]
fn malformed_c_family_macro_headers_produce_diagnostics() {
    #[cfg(feature = "c")]
    {
        let source = "#define TEST(, Name) int value\n";
        let parsed = parse_file(Language::C, "tests/broken_macro.c", source)
            .expect("tree-sitter still produces a C tree");
        assert!(
            parsed.diagnostic().is_some(),
            "malformed C macro header must produce a structural diagnostic"
        );
    }

    #[cfg(feature = "cpp")]
    {
        let source = "#define TEST(, Name) int value\n";
        let parsed = parse_file(Language::Cpp, "tests/broken_macro.cpp", source)
            .expect("tree-sitter still produces a C++ tree");
        assert!(
            parsed.diagnostic().is_some(),
            "malformed C++ macro header must produce a structural diagnostic"
        );
    }
}

#[cfg(feature = "c")]
// A C syntax error inside a function body stays body-local, with the syntax
// error visible and later declarations still walkable.
#[trace("TC-205", "FR-013-AC-10")]
#[test]
fn c_body_local_error_does_not_make_file_structure_unrecoverable() {
    let source = "int broken() { int value = ; return 0; }\nint intact() { return 1; }\n";
    let parsed = parse_file(Language::C, "src/body_error.c", source)
        .expect("tree-sitter still produces a C tree");
    assert!(parsed.root_node().has_error(), "fixture has a syntax error");
    assert!(
        parsed.syntax_error().is_some(),
        "syntax error remains visible"
    );
    assert!(
        parsed.diagnostic().is_none(),
        "C function body error must not classify the file as structurally broken"
    );
    let sexp = parsed.root_node().to_sexp();
    assert_eq!(sexp.matches("function_definition").count(), 2, "{sexp}");
}

#[cfg(feature = "cpp")]
// An error inside a lambda's compound body is local to that expression and
// does not make the containing file's declaration structure unrecoverable.
#[trace("TC-199", "FR-013-AC-10")]
#[test]
fn cpp_lambda_body_error_is_not_a_declaration_structure_error() {
    let source = "auto namespace_scope = [] { int namespace_item = ; return namespace_item; };\nint broken() {\n    auto value = [] { int item = ; return item; };\n    return 0;\n}\nint intact() { return 1; }\n";
    let parsed = parse_file(Language::Cpp, "src/lambda_error.cpp", source)
        .expect("tree-sitter still produces a tree");
    let sexp = parsed.root_node().to_sexp();
    assert!(parsed.root_node().has_error(), "fixture has a syntax error");
    assert!(
        parsed.syntax_error().is_some(),
        "syntax error remains visible"
    );
    assert!(
        parsed.diagnostic().is_none(),
        "lambda body error must not classify the whole file as structurally broken: {sexp}"
    );
    assert_eq!(
        sexp.matches("lambda_expression").count(),
        2,
        "both namespace-scope and function-scope lambdas stay in the tree: {sexp}"
    );
    assert!(sexp.contains("function_definition"), "{sexp}");
}

#[cfg(any(feature = "c", feature = "cpp"))]
// A single-language Cargo feature resolves only its own grammar dependency.
#[trace("TC-200", "FR-013-CON-3")]
#[test]
fn c_and_cpp_grammar_features_are_independent() {
    use std::process::Command;

    fn dependency_tree(feature: Option<&str>) -> String {
        let mut command = Command::new(env!("CARGO"));
        command.args([
            "tree",
            "--manifest-path",
            concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
            "--package",
            "quire-code-parse",
            "--format",
            "{p}",
        ]);
        if let Some(feature) = feature {
            command.args(["--no-default-features", "--features", feature]);
        }
        let output = command.output().expect("cargo tree starts");
        assert!(
            output.status.success(),
            "cargo tree failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("cargo tree output is UTF-8")
    }

    let c_tree = dependency_tree(Some("c"));
    assert!(c_tree.contains("tree-sitter-c v0.24.2"), "{c_tree}");
    assert!(
        !c_tree.contains("tree-sitter-cpp"),
        "C-only feature resolved the C++ grammar: {c_tree}"
    );

    let cpp_tree = dependency_tree(Some("cpp"));
    assert!(cpp_tree.contains("tree-sitter-cpp v0.23.4"), "{cpp_tree}");
    assert!(
        !cpp_tree.contains("tree-sitter-c v"),
        "C++-only feature resolved the C grammar: {cpp_tree}"
    );

    let default_tree = dependency_tree(None);
    assert!(
        !default_tree.contains("tree-sitter-c v"),
        "default features resolved the optional C grammar: {default_tree}"
    );
    assert!(
        !default_tree.contains("tree-sitter-cpp"),
        "default features resolved the optional C++ grammar: {default_tree}"
    );
}

#[cfg(feature = "bash")]
// identical shell input yields a
// byte-identical tree, and an unclosed function body surfaces as a
// diagnostic at a reported line rather than silence.
#[trace("TC-190", "FR-013-AC-5", "FR-013-AC-3")]
#[test]
fn shell_parse_is_deterministic_and_unclosed_function_is_diagnosed() {
    let first = parse_file(Language::Bash, "a.sh", SHELL_SOURCE).expect("parses");
    let second = parse_file(Language::Bash, "a.sh", SHELL_SOURCE).expect("parses");
    assert_eq!(first.root_node().to_sexp(), second.root_node().to_sexp());

    let broken = parse_file(Language::Bash, "b.sh", "f() {\n  echo hi\n").expect("tree produced");
    let diagnostic = broken.diagnostic().expect("unclosed function is diagnosed");
    assert_eq!(diagnostic.file(), "b.sh");
    assert_eq!(diagnostic.line(), 1);
    assert!(broken.syntax_error().is_some());
}

#[cfg(feature = "bash")]
// Bash departs from the body-local rule. An error inside
// a function body collapses the whole function into a top-level ERROR, so
// `diagnostic()` is `Some` where Rust, Python and TypeScript return `None`.
// Pinned so a grammar update that changes it is noticed.
#[trace("TC-191", "FR-013-AC-3")]
#[test]
fn shell_body_local_error_reads_as_structural() {
    let parsed =
        parse_file(Language::Bash, "c.sh", "f() {\n  echo $(\n}\n").expect("tree produced");
    let diagnostic = parsed.diagnostic().expect("function collapses to ERROR");
    assert_eq!(diagnostic.line(), 1);
    assert_eq!(diagnostic.column(), 1);
}

#[cfg(feature = "bash")]
// a stray closing keyword parses as an ordinary command
// word, so neither `diagnostic()` nor `syntax_error()` reports it. Pinned as
// a disclosed limitation.
#[trace("TC-192", "FR-013-AC-3")]
#[test]
fn shell_stray_closing_keyword_is_accepted_silently() {
    for source in ["fi\n", "done\n", "}\n"] {
        let parsed = parse_file(Language::Bash, "d.sh", source).expect("parses");
        assert!(parsed.diagnostic().is_none(), "{source:?}");
        assert!(parsed.syntax_error().is_none(), "{source:?}");
    }
}

/// Runs `body` in a child process, on a thread with the 2 MiB stack of a worker
/// thread, because a stack overflow aborts the whole process.
#[cfg(any(
    feature = "rust",
    feature = "python",
    feature = "typescript",
    feature = "c",
    feature = "cpp"
))]
fn on_a_small_stack(test: &str, body: fn()) {
    const CHILD: &str = "QUIRE_CODE_PARSE_CHILD";
    if std::env::var(CHILD).is_ok_and(|child| child == test) {
        let thread = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(body)
            .expect("a thread starts");
        thread.join().expect("the body passes");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, test)
        .output()
        .expect("the child starts");
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(any(
    feature = "rust",
    feature = "python",
    feature = "typescript",
    feature = "c",
    feature = "cpp"
))]
// an error below more levels than the stack has room for is found
// like one below three levels.
#[trace("TC-206", "FR-013-AC-6", "FR-013-AC-3", "FR-013-AC-10")]
#[test]
fn an_error_deeper_than_the_stack_does_not_overflow_it() {
    const LEVELS: usize = 20_000;
    type Form = (
        Language,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    );
    fn body() {
        let forms: &[Form] = &[
            // Inside a body: no structural error.
            #[cfg(feature = "rust")]
            (
                Language::Rust,
                "fn f() {\n",
                "{\n",
                "let = ;\n",
                "}\n",
                "}\n",
            ),
            #[cfg(feature = "typescript")]
            (
                Language::TypeScript,
                "function f() {\n",
                "{\n",
                "let = ;\n",
                "}\n",
                "}\n",
            ),
            #[cfg(feature = "c")]
            (
                Language::C,
                "void f(void) {\n",
                "{\n",
                "a = = 1;\n",
                "}\n",
                "}\n",
            ),
            #[cfg(feature = "cpp")]
            (
                Language::Cpp,
                "void f() {\n",
                "{\n",
                "a = = 1;\n",
                "}\n",
                "}\n",
            ),
            // Outside of every body: a structural error.
            #[cfg(feature = "rust")]
            (Language::Rust, "", "mod m {\n", "fn (\n", "}\n", ""),
            #[cfg(feature = "python")]
            (Language::Python, "x = ", "(\n", "1 = 2\n", ")\n", "\n"),
            #[cfg(feature = "c")]
            (Language::C, "", "struct {\n", "int = x;\n", "} y;\n", ""),
            #[cfg(feature = "cpp")]
            (
                Language::Cpp,
                "",
                "namespace n {\n",
                "class { int = ; }\n",
                "}\n",
                "",
            ),
        ];
        for (language, head, open, middle, close, tail) in forms {
            let read = |levels: usize| {
                let text = [
                    head,
                    &*open.repeat(levels),
                    middle,
                    &*close.repeat(levels),
                    tail,
                ]
                .concat();
                let parsed = parse_file(*language, "deep", &text).expect("a tree");
                let error = parsed.syntax_error().map(|error| error.line());
                (parsed.diagnostic().map(|found| found.line()), error)
            };
            let (structural, any) = read(3);
            let below = u32::try_from(LEVELS - 3).expect("fits");
            assert!(any.is_some(), "{language:?} {open:?}");
            let label = format!("{language:?} {open:?}: {structural:?} {any:?} at three levels");
            assert_eq!(
                read(LEVELS),
                (
                    structural.map(|line| line + below),
                    any.map(|line| line + below)
                ),
                "{label}"
            );
        }
    }
    on_a_small_stack("an_error_deeper_than_the_stack_does_not_overflow_it", body);
}

// the Ada grammar parses a specification and a body, and an error inside a
// body is reported rather than passed over.
#[cfg(feature = "ada")]
#[trace("TC-207", "FR-013-AC-16")]
#[test]
fn consumer_parses_ada_and_walks_the_tree() {
    let spec = "package Lamp is\n   procedure Switch (On : Boolean);\nend Lamp;\n";
    let parsed = parse_file(Language::Ada, "lamp.ads", spec).expect("tree");
    assert!(parsed.syntax_error().is_none());
    assert_eq!(parsed.root_node().kind(), "compilation");

    let broken = "package body Lamp is\n   procedure Switch (On : Boolean) is\n   begin\n      if then\n   end Switch;\nend Lamp;\n";
    let parsed = parse_file(Language::Ada, "lamp.adb", broken).expect("tree");
    assert!(parsed.syntax_error().is_some());
    assert!(parsed.diagnostic().is_some());
}

// the Java grammar parses records, sealed types, text blocks and annotation
// array values, and an error inside a method body stays body-local while one in
// a header does not.
#[cfg(feature = "java")]
#[trace("TC-212", "FR-013-AC-18", "FR-013-AC-1", "FR-013-CON-3")]
#[test]
fn consumer_parses_java_and_walks_the_tree() {
    let source = r#"
package demo;

public sealed interface Shape permits Circle, Square {}

record Circle(double radius) implements Shape {
    Circle {
        if (radius < 0) throw new IllegalArgumentException();
    }
}

final class Square implements Shape {
    @SuppressWarnings({"unchecked", "rawtypes"})
    String describe() {
        return """
            a "square"
            """;
    }
}
"#;
    let parsed = parse_file(Language::Java, "Shape.java", source).expect("tree");
    assert!(parsed.syntax_error().is_none());
    assert!(parsed.diagnostic().is_none());
    assert_eq!(parsed.root_node().kind(), "program");
    let sexp = parsed.root_node().to_sexp();
    for kind in [
        "interface_declaration",
        "permits",
        "record_declaration",
        "compact_constructor_declaration",
        "element_value_array_initializer",
        "multiline_string_fragment",
    ] {
        assert!(sexp.contains(kind), "{kind}: {sexp}");
    }

    for body in [
        "class A {\n    void f() {\n        int x = ;\n    }\n}\n",
        "class A {\n    A() {\n        int x = ;\n    }\n}\n",
        "record A(int n) {\n    A {\n        int x = ;\n    }\n}\n",
    ] {
        let parsed = parse_file(Language::Java, "A.java", body).expect("tree");
        assert!(parsed.syntax_error().is_some(), "{body}");
        assert!(parsed.diagnostic().is_none(), "{body}");
    }

    let header = "class A {\n    void f(int) {}\n}\n";
    let parsed = parse_file(Language::Java, "A.java", header).expect("tree");
    assert!(parsed.syntax_error().is_some());
    assert!(parsed.diagnostic().is_some());
}

// disclosed limitation: a missing `}` in a method turns a method after it
// into a local variable declaration, and only `syntax_error()` says so.
#[cfg(feature = "java")]
#[trace("TC-213", "FR-013-AC-10")]
#[test]
fn java_missing_brace_hides_a_later_method_from_diagnostic() {
    let source = "class A {\n    @Test\n    void first() {\n        if (a) {\n            b();\n    }\n    @Test\n    void second() {}\n    @Test\n    void third() {}\n}\n";
    let parsed = parse_file(Language::Java, "A.java", source).expect("tree");
    assert!(parsed.diagnostic().is_none());
    assert!(parsed.syntax_error().is_some());
    let sexp = parsed.root_node().to_sexp();
    assert_eq!(sexp.matches("(method_declaration").count(), 2, "{sexp}");
    assert!(sexp.contains("(local_variable_declaration"), "{sexp}");
}

// disclosed limitation: valid JDK 25 syntax the grammar has no rule for.
#[cfg(feature = "java")]
#[trace("TC-214", "FR-013-AC-10")]
#[test]
fn java_syntax_the_grammar_lacks_is_reported_as_an_error() {
    let import = "import module java.base;\n\nclass A {}\n";
    let parsed = parse_file(Language::Java, "A.java", import).expect("tree");
    assert_eq!(parsed.diagnostic().map(|found| found.line()), Some(1));

    let prologue =
        "class B extends A {\n    B(int x) {\n        check(x);\n        super(x);\n    }\n}\n";
    let parsed = parse_file(Language::Java, "B.java", prologue).expect("tree");
    assert!(parsed.syntax_error().is_some());
    assert!(parsed.diagnostic().is_none());
}

// a type declared in a method body has a header of its own, and an error there
// is not body-local.
#[cfg(feature = "java")]
#[trace("TC-215", "FR-013-AC-3")]
#[test]
fn java_local_type_header_errors_are_structural() {
    for local in [
        "record R(int n) implements {}",
        "enum E { A, , B }",
        "interface I extends { }",
    ] {
        let source = format!("class A {{\n    void f() {{\n        {local}\n    }}\n}}\n");
        let parsed = parse_file(Language::Java, "A.java", &source).expect("tree");
        assert!(parsed.diagnostic().is_some(), "{local}");
    }
}

// the C# grammar gives each attribute of a shared list a node of its own, and an
// error inside a body is reported rather than passed over.
#[cfg(feature = "csharp")]
#[trace("TC-210", "FR-013-AC-17")]
#[test]
fn consumer_parses_csharp_and_walks_the_tree() {
    let source = "class Lamp\n{\n    [Fact, Example(\"X-1\")]\n    public void Lights() { }\n}\n";
    let parsed = parse_file(Language::CSharp, "Lamp.cs", source).expect("tree");
    assert!(parsed.syntax_error().is_none());
    let mut cursor = parsed.root_node().walk();
    let mut attributes = Vec::new();
    loop {
        if cursor.node().kind() == "attribute" {
            attributes.push(&source[cursor.node().byte_range()]);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                assert_eq!(attributes, ["Fact", "Example(\"X-1\")"]);

                let broken = "class Lamp\n{\n    void Lights() { if ) { }\n}\n";
                let parsed = parse_file(Language::CSharp, "Lamp.cs", broken).expect("tree");
                assert!(parsed.syntax_error().is_some());
                return;
            }
        }
    }
}

// an error inside a C# member's body does not cost the member its name or
// signature, so it is not a declaration-structure error.
#[cfg(feature = "csharp")]
#[trace("TC-211", "FR-013-AC-10")]
#[test]
fn csharp_member_body_errors_are_body_local() {
    let members = [
        "void M() { var x = 1 + ; }",
        "int M() => 1 + ;",
        "int M() => ;",
        "int M() => (1 + );",
        "Lamp() => x = 1 + ;",
        "Lamp() { var x = 1 + ; }",
        "~Lamp() { var x = 1 + ; }",
        "public static Lamp operator +(Lamp a, Lamp b) { return a + ; }",
        "public static implicit operator int(Lamp a) { return 1 + ; }",
        "void M() { void Local() { var x = 1 + ; } }",
        "int P { get { return 1 + ; } }",
        "int P { set { var x = 1 + ; } }",
        "int P => 1 + ;",
        "int this[int i] => i + ;",
        "int this[int i] { get { return i + ; } }",
        "event System.Action E { add { var x = 1 + ; } remove { } }",
        "System.Action F = () => { var x = 1 + ; };",
        "System.Action F = delegate { var x = 1 + ; };",
    ];
    for member in members {
        let source = format!("class Lamp\n{{\n    {member}\n}}\n");
        let parsed = parse_file(Language::CSharp, "Lamp.cs", &source).expect("tree");
        assert!(parsed.syntax_error().is_some(), "no error: {member}");
        assert!(parsed.diagnostic().is_none(), "structural: {member}");
    }

    let broken = "class Lamp\n{\n    void M(int ) { }\n}\n";
    let parsed = parse_file(Language::CSharp, "Lamp.cs", broken).expect("tree");
    assert!(parsed.diagnostic().is_some(), "a broken signature");
}

// the Go grammar keeps receivers, comments and call arguments apart, and an
// error inside a body stays body-local.
#[cfg(feature = "go")]
#[trace("TC-216", "FR-013-AC-19", "FR-013-AC-1", "FR-013-CON-3")]
#[test]
fn consumer_parses_go_and_walks_the_tree() {
    let source = r#"package lamp

import "testing"

type Lamp struct{ on bool }

type Set[T any] struct{ items []T }

func New() *Lamp { return &Lamp{} }

//ix:implements FR-001
func (l *Lamp) On() { l.on = true }

func (l Lamp) State() bool { return l.on }

// detached

func (s *Set[T]) Len() int { return len(s.items) }

func TestLamp(t *testing.T)      { verifies(t, "FR-001", `FR-002`, id) }
func BenchmarkLamp(b *testing.B) {}
func FuzzLamp(f *testing.F)      {}
"#;
    let parsed = parse_file(Language::Go, "lamp_test.go", source).expect("tree");
    assert!(parsed.syntax_error().is_none());
    assert!(parsed.diagnostic().is_none());
    let root = parsed.root_node();
    assert_eq!(root.kind(), "source_file");

    let text = |node: tree_sitter::Node<'_>| &source[node.byte_range()];
    let mut cursor = root.walk();
    let top: Vec<_> = root.named_children(&mut cursor).collect();
    let names = |kind: &str| -> Vec<&str> {
        top.iter()
            .filter(|node| node.kind() == kind)
            .map(|node| text(node.child_by_field_name("name").expect("name")))
            .collect()
    };
    assert_eq!(
        names("function_declaration"),
        ["New", "TestLamp", "BenchmarkLamp", "FuzzLamp"]
    );
    assert_eq!(names("method_declaration"), ["On", "State", "Len"]);
    let receivers: Vec<_> = top
        .iter()
        .filter_map(|node| node.child_by_field_name("receiver"))
        .map(text)
        .collect();
    assert_eq!(receivers, ["(l *Lamp)", "(l Lamp)", "(s *Set[T])"]);
    assert_eq!(
        top.iter()
            .filter(|node| node.kind() == "type_declaration")
            .count(),
        2
    );

    // Lines between a comment and what follows it: one when attached.
    let gaps: Vec<_> = top
        .windows(2)
        .filter(|pair| pair[0].kind() == "comment")
        .map(|pair| {
            (
                text(pair[0]),
                pair[1].start_position().row - pair[0].end_position().row,
            )
        })
        .collect();
    assert_eq!(gaps, [("//ix:implements FR-001", 1), ("// detached", 2)]);

    let test = top
        .iter()
        .find(|node| {
            node.child_by_field_name("name")
                .is_some_and(|name| text(name) == "TestLamp")
        })
        .expect("TestLamp");
    let call = test
        .child_by_field_name("body")
        .and_then(|body| body.named_child(0))
        .and_then(|list| list.named_child(0))
        .and_then(|statement| statement.named_child(0))
        .expect("call");
    assert_eq!(call.kind(), "call_expression", "{}", root.to_sexp());
    let arguments = call.child_by_field_name("arguments").expect("arguments");
    let mut cursor = arguments.walk();
    let kinds: Vec<_> = arguments
        .named_children(&mut cursor)
        .map(|node| node.kind())
        .collect();
    assert_eq!(
        kinds,
        [
            "identifier",
            "interpreted_string_literal",
            "raw_string_literal",
            "identifier"
        ]
    );

    for body in [
        "func f() {\n\tx := 1 +\n}\n",
        "func (r R) f() {\n\tvar x = )\n}\n",
        "var f = func() {\n\tvar x = )\n}\n",
        "func f() {\n\tg(func() {\n\t\tvar x = )\n\t})\n}\n",
    ] {
        let source = format!("package p\n\n{body}");
        let parsed = parse_file(Language::Go, "p.go", &source).expect("tree");
        assert!(parsed.syntax_error().is_some(), "{body}");
        assert!(parsed.diagnostic().is_none(), "{body}");
    }
}

// disclosed limitation: a missing `}` in a method turns the method after it
// into an error inside that body, and only `syntax_error()` says so.
#[cfg(feature = "go")]
#[trace("TC-218", "FR-013-AC-10", "FR-013-AC-19")]
#[test]
fn go_missing_brace_hides_a_later_method_from_diagnostic() {
    let source = "package p\n\nfunc (r R) First() {\n\tif a {\n\t\tb()\n}\n\nfunc (r R) Second() {}\n\nfunc (r R) Third() {}\n";
    let parsed = parse_file(Language::Go, "p.go", source).expect("tree");
    assert!(parsed.diagnostic().is_none());
    assert_eq!(parsed.syntax_error().map(|found| found.line()), Some(8));
    let sexp = parsed.root_node().to_sexp();
    assert_eq!(sexp.matches("(method_declaration").count(), 2, "{sexp}");
}

// disclosed limitation: valid Go 1.26 and 1.27 syntax the grammar has no rule
// for.
#[cfg(feature = "go")]
#[trace("TC-219", "FR-013-AC-10", "FR-013-AC-19")]
#[test]
fn go_syntax_the_grammar_lacks_is_reported_as_an_error() {
    for body in ["p := new(42)", "g(new(\"a\"))"] {
        let source = format!("package p\n\nfunc f() {{\n\t{body}\n}}\n");
        let parsed = parse_file(Language::Go, "p.go", &source).expect("tree");
        assert!(parsed.syntax_error().is_some(), "{body}");
        assert!(parsed.diagnostic().is_none(), "{body}");
    }

    let method = "package p\n\nfunc (r *R) M[T any](x T) T { return x }\n";
    let parsed = parse_file(Language::Go, "p.go", method).expect("tree");
    assert_eq!(parsed.diagnostic().map(|found| found.line()), Some(3));
}

// a header, and a type declared in a body, are not body-local.
#[cfg(feature = "go")]
#[trace("TC-217", "FR-013-AC-19", "FR-013-AC-3")]
#[test]
fn go_header_errors_are_structural() {
    for broken in [
        "func f(a int,, b int) {}\n",
        "func (r R) f(a []) {}\n",
        "type T struct {\n\ta int ]\n}\n",
        "func f() {\n\ttype T struct {\n\t\ta int ]\n\t}\n}\n",
    ] {
        let source = format!("package p\n\n{broken}");
        let parsed = parse_file(Language::Go, "p.go", &source).expect("tree");
        assert!(parsed.syntax_error().is_some(), "{broken}");
        assert!(parsed.diagnostic().is_some(), "{broken}");
    }
}
