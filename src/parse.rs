//! Per-file parsing into structural facts.
//!
//! Implements [FR-001](../spec/functional/FR-001-structural-fact-model.md) and
//! the error policy of
//! [FR-007](../spec/functional/FR-007-parse-error-isolation.md).
//!
//! The error policy keys on *identity recoverability*, not on error presence.
//! A declaration whose name the grammar could read is emitted even when its
//! body is mid-edit; only a construct the grammar could not resolve as a
//! declaration at all contributes nothing. Suppressing more than that —
//! the whole file, or a whole function because of a typo in its body —
//! contradicts the reason ADR-001 chose tree-sitter: extraction has to work on
//! trees that do not compile.
//!
//! Parsing itself is routed through `quire_code_parse::parse_file` (PLAT-849)
//! rather than this module owning a `tree_sitter::Parser` directly — see
//! [`parse_tree`]. Syntax-error detection reads
//! `quire_code_parse::ParsedFile::syntax_error()`, which fires on any
//! `ERROR`/`MISSING` node anywhere, unlike `diagnostic()`, which fires only
//! when declaration structure is unrecoverable.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use quire_code_parse::tree_sitter::Node;

use crate::facts::{CodeFact, Diagnostic, LineSpan, ObjectType, Visibility};
use crate::lang::{Language, LanguageConfig, VisibilityStyle};
use crate::naming::{anonymous_segment, child_name, file_name, normalize_path};
use crate::typeenv::{RawBinding, TypeSource, FILE_SCOPE};

/// A source file handed to the library. Content arrives in memory; this library
/// never reads a path from disk (NFR-002).
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub org: String,
    pub repo: String,
    /// Repository-relative path.
    pub path: String,
    pub language: Language,
    pub content: String,
}

impl SourceFile {
    pub fn new(
        org: impl Into<String>,
        repo: impl Into<String>,
        path: impl Into<String>,
        language: Language,
        content: impl Into<String>,
    ) -> Self {
        SourceFile {
            org: org.into(),
            repo: repo.into(),
            path: path.into(),
            language,
            content: content.into(),
        }
    }

    /// The normalized path used in names and evidence.
    pub fn normalized_path(&self) -> String {
        normalize_path(&self.path)
    }
}

/// What parsing one file recovered.
#[derive(Debug, Default)]
pub struct ParsedFile {
    pub facts: Vec<CodeFact>,
    pub diagnostics: Vec<Diagnostic>,
    /// Import specifiers with the line they appear on, for FR-003.
    pub imports: Vec<(String, u32)>,
    /// Comment and attribute text with its line, for FR-005.
    pub comments: Vec<CommentText>,
    /// Qualified name of the file's own `code_file` fact.
    pub file_qualified_name: String,
    /// Local bindings, for the FR-008 type environment.
    pub bindings: Vec<RawBinding>,
    /// Call sites awaiting resolution (FR-008).
    pub calls: Vec<CallSite>,
    /// Scope key -> the type enclosing it, for `self` / `this` receivers.
    pub enclosing_types: BTreeMap<String, String>,
    /// Declared return types: qualified callable name -> simple type name.
    pub return_types: BTreeMap<String, String>,
    /// Declared field types: (simple type name, field) -> simple type name.
    pub field_types: BTreeMap<(String, String), String>,
    /// Type relations: (child simple name, parent simple name, is_trait).
    pub type_relations: Vec<(String, String, bool)>,
}

/// One call site, recorded during the walk and resolved later (FR-008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSite {
    /// Qualified name of the callable the site sits in.
    pub caller: String,
    /// Scope key the receiver is resolved in.
    pub scope: String,
    /// The receiver expression's leading identifier, if the call has one.
    pub receiver: Option<String>,
    /// The called function or method's simple name.
    pub callee: String,
    pub line: u32,
}

/// One comment or attribute, with enough context to attribute a mention.
#[derive(Debug, Clone)]
pub struct CommentText {
    pub text: String,
    pub line: u32,
    /// Qualified name of the innermost declaration enclosing this comment, or
    /// the file when it sits outside every declaration (FR-005).
    pub owner: String,
    /// Whether the owning declaration is recognized as a test (FR-005-AC-8).
    pub owner_is_test: bool,
}

/// Maximum accepted file size. Beyond this a diagnostic is returned rather than
/// an unbounded parse (FR-007).
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

/// Whether an annotation describes its enclosing scope rather than the next
/// declaration: Rust's `//!`, `/*!` and `#![…]` forms.
fn is_inner_annotation(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("//!") || text.starts_with("/*!") || text.starts_with("#![")
}

/// Re-parent every fact to the fact its own qualified name says declares it.
///
/// Containment came from the walker's *nesting*, and a name comes from FR-002's
/// rule that a method is named by its implementing type. In Rust those disagree:
/// an `impl` block is deliberately not a fact, so a method inside one nested
/// under the file while its name said the type. TypeScript's class *is* a fact,
/// so the same declaration hung off its class there — one rule in the name, two
/// different edges, and neither FR-003-AC-1 nor TC-015 could see it because both
/// hold under either shape (#13).
///
/// Name-derived and conservative: a parent that is not declared in this file is
/// left alone, so containment stays a tree rooted at the file.
fn reparent_to_declaring_name(facts: &mut [CodeFact]) {
    let declared: BTreeSet<&str> = facts
        .iter()
        .map(|fact| fact.qualified_name.as_str())
        .collect();

    let reparented: Vec<Option<String>> = facts
        .iter()
        .map(|fact| {
            let (prefix, _) = fact.qualified_name.rsplit_once("::")?;
            (declared.contains(prefix) && fact.parent.as_deref() != Some(prefix))
                .then(|| prefix.to_string())
        })
        .collect();

    for (fact, parent) in facts.iter_mut().zip(reparented) {
        if let Some(parent) = parent {
            fact.parent = Some(parent);
        }
    }
}

/// Parse one file into facts, diagnostics, imports and comments.
///
/// Never panics: malformed input, oversized input and grammar failures all come
/// back as diagnostics (FR-007-CON-1).
///
/// Implements: FR-001-AC-4, FR-007-AC-1, FR-007-AC-6
pub fn parse_file(file: &SourceFile) -> ParsedFile {
    let path = file.normalized_path();
    let file_qualified_name = file_name(&file.org, &file.repo, &path);

    let mut out = ParsedFile {
        file_qualified_name: file_qualified_name.clone(),
        ..Default::default()
    };

    // The code_file fact is emitted for every accepted file, including one that
    // declares nothing and one whose root is an error node. Both cases are
    // named in the `Implements:` line above; a bare id written here binds no
    // channel and reads as a dead trace tag (agent-ix/quire-code-rs#8).
    let line_count = file.content.lines().count().max(1) as u32;
    out.facts.push(CodeFact {
        object_type: ObjectType::CodeFile,
        kind: "file",
        qualified_name: file_qualified_name.clone(),
        simple_name: path.clone(),
        path: path.clone(),
        span: LineSpan {
            start: 1,
            end: line_count,
        },
        parent: None,
        // A file is the unit a consumer addresses from outside (FR-009).
        visibility: Visibility::Public,
        signature: None,
    });

    if file.content.len() > MAX_FILE_BYTES {
        out.diagnostics.push(Diagnostic::file_error(
            &path,
            "file_too_large",
            format!(
                "file is {} bytes, above the {MAX_FILE_BYTES}-byte extraction bound",
                file.content.len()
            ),
        ));
        return out;
    }

    let parsed = match parse_tree(file) {
        Ok(parsed) => parsed,
        Err(error) => {
            // Threaded through rather than discarded (PR #27 review N5):
            // `quire_code_parse::ParseError`'s `Display` exists precisely to
            // name the file and line this defensive path failed at
            // (FR-013-AC-11 in quire-code-parse's own spec), and this was
            // the one consumer throwing that away in favor of a generic
            // string.
            out.diagnostics.push(Diagnostic::file_error(
                &path,
                "parser_unavailable",
                error.to_string(),
            ));
            return out;
        }
    };

    let root = parsed.root_node();
    let config = file.language.config();

    if let Some(error) = parsed.syntax_error() {
        out.diagnostics.push(Diagnostic::parse_error(
            &path,
            "syntax error",
            error.line,
            error.column,
        ));
    }

    // An error-node root means nothing in the file is trustworthy: emit the
    // code_file fact alone.
    //
    // Defensive rather than exercised: all three grammars this crate loads
    // return a `source_file` root and push their failures into ERROR *children*
    // instead, so `is_error()` on the root is false even for input the parser
    // cannot make sense of. FR-007-AC-6 is stated against the reachable
    // condition — no declaration fact survives — and TC-071 tests that.
    if root.is_error() {
        return out;
    }

    let mut walker = Walker {
        source: file.content.as_str(),
        config,
        path: &path,
        facts: Vec::new(),
        comments: Vec::new(),
        imports: Vec::new(),
        anon_counters: BTreeMap::new(),
        bindings: Vec::new(),
        calls: Vec::new(),
        enclosing_types: BTreeMap::new(),
        return_types: BTreeMap::new(),
        field_types: BTreeMap::new(),
        type_relations: Vec::new(),
        pending_comments: Vec::new(),
        first_path: (0, None),
    };
    let root_ctx = Context {
        name_parent: file_qualified_name.clone(),
        contain_parent: file_qualified_name.clone(),
        scope: FILE_SCOPE.to_string(),
        owning_type: None,
        in_test: false,
        in_open_body: false,
        in_trait_impl: false,
    };
    walker.walk(root, root_ctx);
    reparent_to_declaring_name(&mut walker.facts);

    out.facts.extend(walker.facts);
    out.comments = walker.comments;
    out.imports = walker.imports;
    out.bindings = walker.bindings;
    out.calls = walker.calls;
    out.enclosing_types = walker.enclosing_types;
    out.return_types = walker.return_types;
    out.field_types = walker.field_types;
    out.type_relations = walker.type_relations;
    out
}

/// What the walker knows about where it currently is.
#[derive(Debug, Clone)]
struct Context {
    /// Nearest enclosing declaration contributing a name segment.
    name_parent: String,
    /// Nearest enclosing fact, for containment.
    contain_parent: String,
    /// Scope key for binding lookup: `""` at file level, `name@line` inside a
    /// callable.
    scope: String,
    /// Simple name of the type whose body we are inside, for `self`.
    owning_type: Option<String>,
    in_test: bool,
    /// Whether the nearest enclosing declaration is one whose items inherit its
    /// visibility (a Rust trait, a TS interface).
    in_open_body: bool,
    /// Whether the nearest `impl` block, with no declaration between, is an
    /// `impl Trait for Type`, as opposed to an inherent `impl Type`.
    in_trait_impl: bool,
}

/// What the walk knows about a node from its surroundings. tree-sitter looks for
/// a parent or a sibling from the root of the tree, so asking a node for them
/// makes a deep file quadratic.
#[derive(Clone, Copy)]
struct Place {
    parent_kind: &'static str,
    /// Whether an attribute in the run directly before the node names a test.
    test_attribute: bool,
}

/// The children of one node still to visit.
struct Frame<'a> {
    siblings: std::vec::IntoIter<Node<'a>>,
    place: Place,
    ctx: Rc<Context>,
}

/// Parse `file` through the shared parse layer (PLAT-849) rather than this
/// crate owning a `tree_sitter::Parser` directly. The `Err` case mirrors the
/// old `parser.set_language(...).ok()?` / `parser.parse(...)` failure paths —
/// [`quire_code_parse::ParseError`] is reserved for the same essentially
/// defensive case (no tree at all) — but is threaded through to the caller
/// rather than collapsed to `None`, so its `Display` (naming a file and line,
/// FR-013-AC-11) reaches the diagnostic instead of being discarded (PR #27
/// review N5).
fn parse_tree(
    file: &SourceFile,
) -> Result<quire_code_parse::ParsedFile<'_>, quire_code_parse::ParseError> {
    quire_code_parse::parse_file(
        file.language.parse_language(),
        file.path.as_str(),
        file.content.as_str(),
    )
}

struct Walker<'a> {
    source: &'a str,
    config: &'static LanguageConfig,
    path: &'a str,
    facts: Vec<CodeFact>,
    comments: Vec<CommentText>,
    imports: Vec<(String, u32)>,
    /// (parent qualified name, kind) -> next ordinal, for anonymous segments.
    anon_counters: BTreeMap<(String, &'static str), usize>,
    bindings: Vec<RawBinding>,
    calls: Vec<CallSite>,
    enclosing_types: BTreeMap<String, String>,
    return_types: BTreeMap<String, String>,
    field_types: BTreeMap<(String, String), String>,
    type_relations: Vec<(String, String, bool)>,
    /// Indices of the comments and attributes seen since the last sibling that
    /// was neither an annotation nor a transparent wrapper. A leading block
    /// belongs to the declaration it introduces (#14), and it has to survive
    /// recursion because `export class C {}` puts a wrapper between them.
    pending_comments: Vec<usize>,
    /// Byte offset where the last searched callee ends, and of the first `::` in
    /// it.
    first_path: (usize, Option<usize>),
}

impl<'a> Walker<'a> {
    /// Walk below `root` in `ctx`, emitting facts and collecting the inputs the
    /// FR-008 solver needs.
    ///
    /// The open nodes are kept on the heap: how deep a file nests is its author's
    /// choice, and a call per level would overflow the stack.
    fn walk(&mut self, root: Node<'a>, ctx: Context) {
        let open = |node: Node<'a>, ctx| {
            let mut cursor = node.walk();
            let children: Vec<_> = node.children(&mut cursor).collect();
            Frame {
                siblings: children.into_iter(),
                place: Place {
                    parent_kind: node.kind(),
                    test_attribute: false,
                },
                ctx,
            }
        };
        let mut frames = vec![open(root, Rc::new(ctx))];
        while let Some(frame) = frames.last_mut() {
            let Some(child) = frame.siblings.next() else {
                // An annotation run introduces the next declaration *in this
                // frame*. A comment left over when the frame ends introduced
                // nothing, and letting it survive handed the trailing comment
                // inside one function to the next function declared after it — a
                // verification claim attributed to a test that does not carry it.
                self.pending_comments.clear();
                frames.pop();
                continue;
            };
            let (place, ctx) = (frame.place, Rc::clone(&frame.ctx));
            frame.place.test_attribute = self.config.is_attribute(child.kind())
                && (place.test_attribute
                    || self.text(child).is_some_and(|text| text.contains("test")));
            if let Some(inner) = self.visit(child, place, &ctx) {
                frames.push(open(child, inner));
            }
        }
    }

    /// Read `child` in `ctx`. Returns the context for its own children, or `None`
    /// when nothing below it is read.
    fn visit(&mut self, child: Node<'a>, place: Place, ctx: &Rc<Context>) -> Option<Rc<Context>> {
        let kind = child.kind();

        if self.config.is_comment(kind) || self.config.is_attribute(kind) {
            // An *inner* annotation describes the thing it is written
            // inside, not the declaration that happens to follow it: a
            // module doc comment at the top of a file belongs to the file
            // even when a struct is the next item.
            if !is_inner_annotation(self.text(child).unwrap_or("")) {
                self.pending_comments.push(self.comments.len());
            }
            self.record_comment(child, &ctx.contain_parent, ctx.in_test);
            return None;
        }

        if self.config.is_import(kind) {
            self.record_import(child);
            // Fall through: an export statement can also wrap a declaration,
            // and it is transparent to a leading comment — `export class C`
            // is still introduced by the comment above the `export`.
        }

        if self.config.is_string(kind) {
            // Never harvested (FR-005-AC-4), and holds no declarations.
            return None;
        }

        if self.config.binding_nodes.contains(&kind) {
            self.record_binding(child, ctx);
        }

        if self.config.call_nodes.contains(&kind) {
            self.record_call(child, ctx);
        }

        if self.config.field_nodes.contains(&kind) {
            self.record_field(child, ctx);
        }

        match self.config.decl_for_node(child) {
            Some(decl) => {
                let (segment, simple_name) = self.segment_for(child, decl, &ctx.name_parent);
                let qualified = child_name(&ctx.name_parent, &segment);
                let span = span_of(child);
                let is_test = ctx.in_test || looks_like_test(place, &simple_name);

                let visibility = self.visibility_of(child, &simple_name, place, ctx);
                let signature = if decl.object_type == ObjectType::Function {
                    self.signature_of(child)
                } else {
                    None
                };

                for index in std::mem::take(&mut self.pending_comments) {
                    self.comments[index].owner = qualified.clone();
                    self.comments[index].owner_is_test = is_test;
                }

                self.facts.push(CodeFact {
                    object_type: decl.object_type,
                    kind: decl.kind,
                    qualified_name: qualified.clone(),
                    simple_name: simple_name.clone(),
                    path: self.path.to_string(),
                    span,
                    parent: Some(ctx.contain_parent.to_string()),
                    visibility,
                    signature,
                });

                let mut next = Context {
                    name_parent: if decl.names_children {
                        qualified.clone()
                    } else {
                        ctx.name_parent.clone()
                    },
                    contain_parent: qualified.clone(),
                    scope: ctx.scope.clone(),
                    owning_type: ctx.owning_type.clone(),
                    in_test: is_test,
                    in_open_body: self.config.visibility_inheriting_nodes.contains(&kind),
                    in_trait_impl: false,
                };

                if decl.object_type == ObjectType::Function {
                    // A callable opens a scope. The key pairs its name with
                    // its start line, so two same-named callables in one
                    // file stay distinct.
                    next.scope = format!("{simple_name}@{}", span.start);
                    if let Some(owner) = &ctx.owning_type {
                        self.enclosing_types
                            .insert(next.scope.clone(), owner.clone());
                    }
                    self.record_signature(child, &qualified);
                    self.record_parameters(child, &next.scope);
                }

                if decl.object_type == ObjectType::Type {
                    next.owning_type = Some(simple_name.clone());
                    self.record_type_relations(child, &simple_name);
                }

                Some(Rc::new(next))
            }
            None => {
                // The annotation run ended against something that is not a
                // declaration, so it introduces nothing and keeps the owner
                // it was recorded with — unless the node is a transparent
                // wrapper, which introduces the declaration inside it.
                // Anonymous nodes are the grammar's keywords and
                // punctuation — the `export` token itself among them. They
                // end no annotation run, or `export class C {}` would lose
                // the comment above it to its own keyword. They also hold no
                // declarations, so there is nothing below them to walk.
                if !child.is_named() {
                    return None;
                }
                if !self.config.is_import(kind) {
                    self.pending_comments.clear();
                }
                // Not a declaration in this language's config. Rust `impl`
                // blocks land here deliberately: FR-002 names a method by
                // its implementing type, so the impl contributes a name
                // segment without becoming a fact of its own.
                if kind != "impl_item" {
                    return Some(Rc::clone(ctx));
                }
                let mut next = Context {
                    in_trait_impl: child.child_by_field_name("trait").is_some(),
                    ..Context::clone(ctx)
                };
                if let Some(impl_type) = self.impl_type_segment(child) {
                    self.record_impl_trait(child, &impl_type);
                    next.name_parent = child_name(&ctx.name_parent, &impl_type);
                    next.owning_type = Some(impl_type);
                }
                Some(Rc::new(next))
            }
        }
    }

    fn text(&self, node: Node<'a>) -> Option<&'a str> {
        self.source.get(node.byte_range())
    }

    /// Record a local binding and where its type comes from (FR-008).
    fn record_binding(&mut self, node: Node<'a>, ctx: &Context) {
        let Some(name_node) = node
            .child_by_field_name("pattern")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| node.child_by_field_name("left"))
        else {
            return;
        };
        let Some(name) = self.text(name_node) else {
            return;
        };
        if name.is_empty() || !is_plain_identifier(name) {
            return;
        }

        // An explicit annotation wins outright — it is what the source says,
        // not what we inferred.
        if let Some(type_node) = node.child_by_field_name("type") {
            if let Some(type_name) = self.simple_type_name(type_node) {
                self.bindings.push(RawBinding {
                    scope: ctx.scope.clone(),
                    name: name.to_string(),
                    source: TypeSource::Annotation(type_name),
                });
                return;
            }
        }

        let Some(value) = node
            .child_by_field_name("value")
            .or_else(|| node.child_by_field_name("right"))
        else {
            return;
        };
        if let Some(source) = self.source_of_value(value) {
            self.bindings.push(RawBinding {
                scope: ctx.scope.clone(),
                name: name.to_string(),
                source,
            });
        }
    }

    /// Classify the right-hand side of a binding into one of the pending forms.
    fn source_of_value(&self, value: Node<'a>) -> Option<TypeSource> {
        let kind = value.kind();

        // `new Store()` names its type directly.
        if kind == "new_expression" {
            let ctor = value.child_by_field_name("constructor")?;
            return Some(TypeSource::Constructor(
                self.simple_type_name(ctor)?.to_string(),
            ));
        }

        if self.config.call_nodes.contains(&kind) {
            let function = value.child_by_field_name("function")?;
            let text = self.text(function)?;

            // `Store::new(…)` / `Store()` — a constructor by convention when the
            // callee's leading segment is type-cased.
            if let Some((head, tail)) = split_call_path(text, |head| head.contains("::")) {
                if starts_uppercase(head) && (tail == "new" || tail.is_empty()) {
                    return Some(TypeSource::Constructor(head.to_string()));
                }
                // `receiver.method(…)`
                if !head.is_empty() && !starts_uppercase(head) && !tail.is_empty() {
                    return Some(TypeSource::MethodCallResult {
                        receiver: head.to_string(),
                        method: tail.to_string(),
                    });
                }
            }
            if starts_uppercase(text) {
                return Some(TypeSource::Constructor(text.to_string()));
            }
            if is_plain_identifier(text) {
                return Some(TypeSource::CallResult(text.to_string()));
            }
            return None;
        }

        // `store.inner` — a typed field access.
        if self.config.member_nodes.contains(&kind) {
            let object = value.child_by_field_name("object")?;
            let field = value
                .child_by_field_name("field")
                .or_else(|| value.child_by_field_name("attribute"))
                .or_else(|| value.child_by_field_name("property"))?;
            let object_text = self.text(object)?;
            let field_text = self.text(field)?;
            if is_plain_identifier(object_text) && is_plain_identifier(field_text) {
                return Some(TypeSource::FieldAccess {
                    receiver: object_text.to_string(),
                    field: field_text.to_string(),
                });
            }
            return None;
        }

        // `let b = a;`
        let text = self.text(value)?;
        if is_plain_identifier(text) && !starts_uppercase(text) {
            return Some(TypeSource::Copy(text.to_string()));
        }
        None
    }

    /// Record a call site for later resolution (FR-008).
    fn record_call(&mut self, node: Node<'a>, ctx: &Context) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let Some(text) = self.text(function) else {
            return;
        };
        let line = node.start_position().row as u32 + 1;

        // The callee of a chain holds the callees of all calls before it and is
        // visited first. A callee never starts before an earlier one, so a search
        // also answers for each callee inside the searched one, up to the `::`.
        let std::ops::Range { start, end } = function.byte_range();
        let (searched_to, first_path) = &mut self.first_path;
        let holds_path = |head: &str| {
            if *searched_to < end || first_path.is_some_and(|at| at < start) {
                *searched_to = end;
                *first_path = text.find("::").map(|at| start + at);
            }
            first_path.is_some_and(|at| head.get(at - start..).is_some())
        };
        match split_call_path(text, holds_path) {
            Some((receiver, method)) => {
                self.calls.push(CallSite {
                    caller: ctx.contain_parent.clone(),
                    scope: ctx.scope.clone(),
                    receiver: Some(receiver.to_string()),
                    callee: method.to_string(),
                    line,
                });
            }
            None => {
                if is_plain_identifier(text) {
                    self.calls.push(CallSite {
                        caller: ctx.contain_parent.clone(),
                        scope: ctx.scope.clone(),
                        receiver: None,
                        callee: text.to_string(),
                        line,
                    });
                }
            }
        }
    }

    /// Record a callable's declared return type.
    fn record_signature(&mut self, node: Node<'a>, qualified: &str) {
        let return_node = node
            .child_by_field_name("return_type")
            .or_else(|| node.child_by_field_name("return_type_annotation"));
        if let Some(return_node) = return_node {
            if let Some(type_name) = self.simple_type_name(return_node) {
                self.return_types.insert(qualified.to_string(), type_name);
            }
        }
    }

    /// Record typed parameters as bindings in the callable's own scope.
    fn record_parameters(&mut self, node: Node<'a>, scope: &str) {
        let Some(params) = node.child_by_field_name("parameters") else {
            return;
        };
        let mut cursor = params.walk();
        for param in params.children(&mut cursor) {
            if !self.config.parameter_nodes.contains(&param.kind()) {
                continue;
            }
            let type_node = param.child_by_field_name("type");
            let name_node = param
                .child_by_field_name("pattern")
                .or_else(|| param.child_by_field_name("name"))
                .or_else(|| {
                    // Python's `typed_parameter` names neither field: its
                    // children are the identifier, the `:`, and the type, and
                    // only the type is addressable by name. Without this fall
                    // back the binding was never recorded, so an annotated
                    // Python receiver resolved one tier lower than the same
                    // declaration in Rust or TypeScript — a `calls` edge with
                    // confidence 0.7 where the source supports 0.9, which reads
                    // downstream as Python dependencies being systematically
                    // weaker than identical ones elsewhere (#19).
                    let mut cursor = param.walk();
                    let name = param.named_children(&mut cursor).find(|candidate| {
                        candidate.kind() == "identifier" && Some(*candidate) != type_node
                    });
                    name
                });
            if let (Some(name_node), Some(type_node)) = (name_node, type_node) {
                if let (Some(name), Some(type_name)) =
                    (self.text(name_node), self.simple_type_name(type_node))
                {
                    if is_plain_identifier(name) {
                        self.bindings.push(RawBinding {
                            scope: scope.to_string(),
                            name: name.to_string(),
                            source: TypeSource::Annotation(type_name),
                        });
                    }
                }
            }
        }
    }

    /// Record a field's declared type, so field-access chains can resolve.
    fn record_field(&mut self, node: Node<'a>, ctx: &Context) {
        let Some(owner) = &ctx.owning_type else {
            return;
        };
        let name_node = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("left"));
        let Some(type_node) = node.child_by_field_name("type") else {
            return;
        };
        if let (Some(name_node), Some(type_name)) = (name_node, self.simple_type_name(type_node)) {
            if let Some(name) = self.text(name_node) {
                if is_plain_identifier(name) {
                    self.field_types
                        .insert((owner.clone(), name.to_string()), type_name);
                }
            }
        }
    }

    /// TypeScript `class X extends Y implements Z`.
    fn record_type_relations(&mut self, node: Node<'a>, simple_name: &str) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !self.config.superclass_nodes.contains(&child.kind()) {
                continue;
            }
            let mut inner = child.walk();
            let mut is_trait = false;
            let mut named_a_clause = false;
            for part in child.children(&mut inner) {
                match part.kind() {
                    "extends_clause" => {
                        let mut deep = part.walk();
                        for target in part.children(&mut deep) {
                            if let Some(name) = self.simple_type_name(target) {
                                if name != "extends" {
                                    self.type_relations.push((
                                        simple_name.to_string(),
                                        name,
                                        false,
                                    ));
                                }
                            }
                        }
                    }
                    "implements_clause" => {
                        is_trait = true;
                        let mut deep = part.walk();
                        for target in part.children(&mut deep) {
                            if let Some(name) = self.simple_type_name(target) {
                                if name != "implements" {
                                    self.type_relations
                                        .push((simple_name.to_string(), name, true));
                                }
                            }
                        }
                    }
                    _ => {
                        let _ = is_trait;
                    }
                }
                named_a_clause |= matches!(part.kind(), "extends_clause" | "implements_clause");
            }

            // A supertype list with no clause keyword — Python's
            // `class Store(Persist)` — is an `extends` of every entry. Without
            // it a Python subclass had no relation at all, so a base class was
            // reachable in TypeScript and invisible in Python (found by
            // quire-corpus `surfaces/export-surface/python`).
            if !named_a_clause {
                let mut deep = child.walk();
                for target in child.children(&mut deep) {
                    if let Some(name) = self.simple_type_name(target) {
                        self.type_relations
                            .push((simple_name.to_string(), name, false));
                    }
                }
            }
        }
    }

    /// Rust `impl Trait for Type` — the trait relation FR-008 emits as
    /// `implements_trait`.
    fn record_impl_trait(&mut self, node: Node<'a>, impl_type: &str) {
        if let Some(trait_node) = node.child_by_field_name("trait") {
            if let Some(trait_name) = self.simple_type_name(trait_node) {
                self.type_relations
                    .push((impl_type.to_string(), trait_name, true));
            }
        }
    }

    /// The simple name of a type node: generics, references and wrappers
    /// stripped, so `&Option<Store>` and `Store` name one type.
    /// Classify a declaration's visibility (FR-009).
    ///
    /// Every branch is keyed off the language's `VisibilityStyle` rather than
    /// off `Language`, so a new language declares how it spells visibility in
    /// `lang.rs` and this stays untouched (FR-009-CON-2).
    fn visibility_of(
        &self,
        node: Node<'a>,
        simple_name: &str,
        place: Place,
        ctx: &Context,
    ) -> Visibility {
        match self.config.visibility_style {
            VisibilityStyle::RustModifier => self.rust_visibility(node, ctx),
            VisibilityStyle::TypeScriptExport => self.typescript_visibility(node, place, ctx),
            VisibilityStyle::PythonUnderscore => python_visibility(simple_name),
        }
    }

    /// Rust: an explicit `pub`/`pub(…)` modifier, else the enclosing trait's
    /// visibility, else private.
    fn rust_visibility(&self, node: Node<'a>, ctx: &Context) -> Visibility {
        if let Some(text) = self.visibility_modifier_text(node) {
            // `pub` alone is unrestricted; every parenthesized form —
            // `pub(crate)`, `pub(super)`, `pub(in path)` — restricts to the
            // defining unit.
            return if text == "pub" {
                Visibility::Public
            } else {
                Visibility::Crate
            };
        }
        // A trait's associated items carry the trait's visibility, not their
        // own: they are reachable wherever the trait is (FR-009-AC-4). The
        // same holds for the items of a trait `impl` — a caller reaches them
        // through the trait, so treating them as private would under-report a
        // change that dependents really do see.
        if ctx.in_open_body || ctx.in_trait_impl {
            return Visibility::Public;
        }
        Visibility::Private
    }

    /// TypeScript/TSX: a class member's accessibility modifier, else `export`
    /// on the declaration, else private.
    fn typescript_visibility(&self, node: Node<'a>, place: Place, ctx: &Context) -> Visibility {
        // `#name` is hard-private regardless of position.
        if let Some(name) = node.child_by_field_name("name") {
            if name.kind() == "private_property_identifier" {
                return Visibility::Private;
            }
        }
        if let Some(text) = self.visibility_modifier_text(node) {
            return match text {
                "private" => Visibility::Private,
                "protected" => Visibility::Crate,
                _ => Visibility::Public,
            };
        }
        // A member of a class or interface body with no modifier is public;
        // the body's own declaration governs whether the type escapes.
        let is_type_member = matches!(
            place.parent_kind,
            "class_body" | "interface_body" | "object_type"
        );
        if is_type_member || ctx.in_open_body || place.parent_kind == "export_statement" {
            return Visibility::Public;
        }
        Visibility::Private
    }

    /// The text of a declaration's own visibility/accessibility modifier.
    fn visibility_modifier_text(&self, node: Node<'a>) -> Option<&'a str> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if self.config.visibility_nodes.contains(&child.kind()) {
                if let Some(text) = self.text(child) {
                    return Some(text.trim());
                }
            }
        }
        None
    }

    /// Render a callable's normalized signature (FR-009).
    ///
    /// Only the parameter list's own child nodes are read, so a comment or a
    /// line break inside the parentheses contributes nothing — that is what
    /// makes the rendering stable across reformatting (FR-009-AC-6).
    fn signature_of(&self, node: Node<'a>) -> Option<String> {
        let params = self.parameter_list(node)?;
        let mut rendered: Vec<String> = Vec::new();
        let mut cursor = params.walk();
        for param in params.named_children(&mut cursor) {
            if self.config.is_comment(param.kind()) {
                continue;
            }
            if let Some(text) = self.render_parameter(param) {
                rendered.push(text);
            }
        }

        let mut signature = format!("({})", rendered.join(", "));
        if let Some(return_type) = self.return_type_text(node) {
            signature.push_str(" -> ");
            signature.push_str(&return_type);
        }
        Some(signature)
    }

    /// The callable's parameter-list node, by field name or by node kind.
    fn parameter_list(&self, node: Node<'a>) -> Option<Node<'a>> {
        if let Some(params) = node.child_by_field_name("parameters") {
            return Some(params);
        }
        let mut cursor = node.walk();
        let found = node
            .children(&mut cursor)
            .find(|child| self.config.parameter_list_nodes.contains(&child.kind()));
        found
    }

    /// One parameter, rendered as its declared type when it has one and as its
    /// binding name when it does not.
    fn render_parameter(&self, param: Node<'a>) -> Option<String> {
        // A receiver is rendered uniformly, so `self`, `&self`, `&mut self`,
        // `this` and `cls` are not mistaken for signature changes.
        if param.kind() == "self_parameter" {
            return Some("self".to_string());
        }
        let name = param
            .child_by_field_name("pattern")
            .or_else(|| param.child_by_field_name("name"))
            .or(if param.kind() == "identifier" {
                Some(param)
            } else {
                None
            })
            .and_then(|n| self.text(n))
            .map(str::trim);

        if matches!(name, Some("self" | "cls" | "this")) {
            return Some("self".to_string());
        }

        if let Some(type_node) = param.child_by_field_name("type") {
            if let Some(text) = self.normalized_type_text(type_node) {
                return Some(text);
            }
        }

        // Unannotated: the name still carries the arity (FR-009-AC-7). A
        // pattern the grammar exposes no name field for — Python's `*rest`,
        // `**kwargs` — falls back to its own source text so the parameter is
        // never silently dropped from the arity.
        name.filter(|n| !n.is_empty())
            .map(collapse_whitespace)
            .or_else(|| {
                self.text(param)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(collapse_whitespace)
            })
    }

    /// The declared return type, normalized, when the declaration states one.
    fn return_type_text(&self, node: Node<'a>) -> Option<String> {
        for field in self.config.return_type_fields {
            if let Some(return_node) = node.child_by_field_name(field) {
                if let Some(text) = self.normalized_type_text(return_node) {
                    return Some(text);
                }
            }
        }
        None
    }

    /// A declared type's source text with its annotation punctuation stripped
    /// and every whitespace run collapsed (FR-009-AC-6).
    fn normalized_type_text(&self, node: Node<'a>) -> Option<String> {
        let text = self.text(node)?;
        let text = text.trim();
        let text = text
            .strip_prefix("->")
            .or_else(|| text.strip_prefix(':'))
            .unwrap_or(text)
            .trim();
        let collapsed = collapse_whitespace(text);
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed)
        }
    }

    fn simple_type_name(&self, node: Node<'a>) -> Option<String> {
        let text = self.text(node)?;
        simplify_type(text)
    }

    /// The name segment and simple name for a declaration.
    fn segment_for(
        &mut self,
        node: Node<'a>,
        decl: &'static crate::lang::DeclKind,
        name_parent: &str,
    ) -> (String, String) {
        for field in self.config.name_fields {
            if let Some(name_node) = node.child_by_field_name(field) {
                if let Some(text) = self.text(name_node) {
                    if !text.is_empty() {
                        return (text.to_string(), text.to_string());
                    }
                }
            }
        }
        // Anonymous: take the next ordinal for this kind under this parent
        // (FR-002-AC-5).
        let counter = self
            .anon_counters
            .entry((name_parent.to_string(), decl.kind))
            .or_insert(0);
        let ordinal = *counter;
        *counter += 1;
        let segment = anonymous_segment(decl.kind, ordinal);
        (segment.clone(), segment)
    }

    /// For a Rust `impl` block, the implementing type's name — used as the name
    /// segment for the methods inside it (FR-002-AC-2).
    fn impl_type_segment(&self, node: Node<'a>) -> Option<String> {
        if node.kind() != "impl_item" {
            return None;
        }
        let type_node = node.child_by_field_name("type")?;
        let text = self.text(type_node)?;
        // Strip generic arguments so `Store<T>` and `Store` name one type.
        let base = text.split('<').next().unwrap_or(text).trim();
        if base.is_empty() {
            None
        } else {
            Some(base.to_string())
        }
    }

    fn record_comment(&mut self, node: Node<'a>, owner: &str, owner_is_test: bool) {
        if let Some(text) = self.text(node) {
            self.comments.push(CommentText {
                text: text.to_string(),
                line: node.start_position().row as u32 + 1,
                owner: owner.to_string(),
                owner_is_test,
            });
        }
    }

    /// The names and strings of one import or export statement. A statement inside
    /// it records its own when the walk comes to it.
    fn record_import(&mut self, node: Node<'a>) {
        let line = node.start_position().row as u32 + 1;
        let mut cursor = node.walk();
        let mut stack: Vec<Node<'a>> = node.children(&mut cursor).collect();
        while let Some(child) = stack.pop() {
            if self.config.is_import(child.kind()) {
                continue;
            }
            if self.config.is_string(child.kind()) {
                if let Some(text) = self.text(child) {
                    let specifier = text.trim_matches(['"', '\'', '`'].as_slice());
                    if !specifier.is_empty() {
                        self.imports.push((specifier.to_string(), line));
                    }
                }
                continue;
            }
            // Rust `use` paths and Python dotted names are not string nodes.
            if matches!(
                child.kind(),
                "scoped_identifier" | "identifier" | "dotted_name" | "relative_import"
            ) {
                if let Some(text) = self.text(child) {
                    if !text.is_empty() {
                        self.imports.push((text.to_string(), line));
                    }
                }
                continue;
            }
            let mut inner = child.walk();
            stack.extend(child.children(&mut inner));
        }
    }
}

fn span_of(node: Node<'_>) -> LineSpan {
    LineSpan {
        start: node.start_position().row as u32 + 1,
        end: node.end_position().row as u32 + 1,
    }
}

/// Whether a declaration is recognized as a test by its language's convention
/// (FR-005-AC-8): its name, or in Rust a `#[test]` or `#[tokio::test]` before it.
fn looks_like_test(place: Place, simple_name: &str) -> bool {
    simple_name.starts_with("test_")
        || simple_name.starts_with("test") && simple_name.len() > 4
        || place.test_attribute
}

/// Whether `text` is a single bare identifier — no dots, no calls, no operators.
fn is_plain_identifier(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_identifier_char)
}

fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn starts_uppercase(text: &str) -> bool {
    text.chars().next().is_some_and(|c| c.is_uppercase())
}

/// Split `receiver.method` or `Type::method` into its head and tail.
///
/// Only the *last* separator matters: `a.b.c()` has receiver `b`, because that
/// is the expression the receiver's type must be recovered for. A leading
/// `self.` is kept, since `self` is a resolvable receiver.
///
/// `holds_path` says whether the text before the last `.` has a `::` in it.
fn split_call_path(text: &str, holds_path: impl FnOnce(&str) -> bool) -> Option<(&str, &str)> {
    // The callee of a chain holds all calls before it, so only its end is read
    // unless both names there are plain.
    let before = text.trim_end_matches(is_identifier_char);
    let tail = &text[before.len()..];
    let path = before.strip_suffix("::");
    let head = path.or_else(|| before.strip_suffix('.'))?;
    // Take the innermost segment of the receiver path.
    let receiver = head
        .rsplit(['.', ':'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(head);
    if tail.is_empty() || !is_plain_identifier(receiver) {
        return None;
    }
    // `a::b.c()`: the last `::` separates, and `b.c` is no name.
    if path.is_none() && holds_path(head) {
        return None;
    }
    Some((receiver, tail))
}

/// Reduce a type expression to the simple name resolution keys on.
///
/// `&mut Option<Store>` → `Store`; `Vec<Row>` → `Row`; `crate::store::Store` →
/// `Store`. Wrappers are unwrapped rather than resolved, which is why
/// `Vec<Row>` yields the element type: a call on an element is far more common
/// than a call on the container, and a wrong container type would produce a
/// wrong edge, which NFR-004 forbids outright.
/// Collapse every whitespace run to a single space (FR-009-AC-6).
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Python has no visibility keyword; the underscore prefix is the convention
/// the language's own tooling honors (FR-009).
fn python_visibility(simple_name: &str) -> Visibility {
    // A dunder (`__init__`) is a protocol hook, not a private helper.
    if simple_name.starts_with("__") && !simple_name.ends_with("__") {
        return Visibility::Private;
    }
    if simple_name.starts_with('_') && !simple_name.starts_with("__") {
        return Visibility::Crate;
    }
    Visibility::Public
}

fn simplify_type(text: &str) -> Option<String> {
    let mut current = text.trim();
    current = current
        .trim_start_matches("->")
        .trim_start_matches(':')
        .trim();
    current = current.trim_start_matches(['&', '*']).trim();
    for prefix in ["mut ", "dyn ", "impl ", "readonly "] {
        current = current.trim_start_matches(prefix).trim();
    }

    // Unwrap a single generic layer at a time. The first one holds all others, so
    // the search for a comma in it answers for them.
    let mut has_comma = None;
    while let Some(open) = current.find('<') {
        let close = current.rfind('>')?;
        if close < open {
            break;
        }
        let outer = current[..open].trim();
        let inner = current[open + 1..close].trim();
        // A multi-argument generic is ambiguous; refuse rather than pick one.
        if *has_comma.get_or_insert_with(|| inner.contains(',')) {
            return simplify_bare(outer);
        }
        if inner.is_empty() {
            return simplify_bare(outer);
        }
        current = inner;
        current = current.trim_start_matches(['&', '*']).trim();
    }

    simplify_bare(current)
}

fn simplify_bare(text: &str) -> Option<String> {
    let last = text
        .rsplit("::")
        .next()
        .unwrap_or(text)
        .rsplit('.')
        .next()
        .unwrap_or(text)
        .trim()
        .trim_end_matches(['?', '!', '[', ']']);
    if last.is_empty() || !is_plain_identifier(last) || !starts_uppercase(last) {
        return None;
    }
    Some(last.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    fn rust(content: &str) -> ParsedFile {
        parse_file(&SourceFile::new(
            "agent-ix",
            "quire-code-rs",
            "src/lib.rs",
            Language::Rust,
            content,
        ))
    }

    // Rust visibility modifiers classify three ways.
    #[trace("TC-078", "FR-009-AC-1")]
    #[test]
    fn rust_visibility_modifiers_classify_public_crate_and_private() {
        let parsed = rust(
            "pub fn exported() {}\n\
             pub(crate) fn unit_wide() {}\n\
             pub(super) fn parent_wide() {}\n\
             fn hidden() {}\n",
        );
        let vis = |name: &str| {
            parsed
                .facts
                .iter()
                .find(|f| f.simple_name == name)
                .unwrap_or_else(|| panic!("no fact for {name}: {:?}", parsed.facts))
                .visibility
        };
        assert_eq!(vis("exported"), Visibility::Public);
        assert_eq!(vis("unit_wide"), Visibility::Crate);
        assert_eq!(vis("parent_wide"), Visibility::Crate);
        assert_eq!(vis("hidden"), Visibility::Private);
        assert!(
            Visibility::Public.is_exported() && !Visibility::Crate.is_exported(),
            "only `public` counts as an export for change tiering"
        );
    }

    // TypeScript `export` and class access modifiers.
    #[trace("TC-079", "FR-009-AC-2")]
    #[test]
    fn typescript_export_and_access_modifiers_classify() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "ui",
            "src/store.ts",
            Language::TypeScript,
            "export function shipped(): void {}\n\
             function internal(): void {}\n\
             export class Store {\n\
            \x20 private secret(): void {}\n\
            \x20 protected shared(): void {}\n\
            \x20 open(): void {}\n\
            \x20 #hard(): void {}\n\
             }\n",
        ));
        let vis = |name: &str| {
            parsed
                .facts
                .iter()
                .find(|f| f.simple_name == name)
                .unwrap_or_else(|| panic!("no fact for {name}: {:?}", parsed.facts))
                .visibility
        };
        assert_eq!(vis("shipped"), Visibility::Public);
        assert_eq!(vis("internal"), Visibility::Private);
        assert_eq!(vis("Store"), Visibility::Public);
        assert_eq!(vis("secret"), Visibility::Private);
        assert_eq!(vis("shared"), Visibility::Crate);
        assert_eq!(vis("open"), Visibility::Public);
        assert_eq!(vis("#hard"), Visibility::Private);
    }

    // Python's underscore convention is the visibility.
    #[trace("TC-080", "FR-009-AC-3")]
    #[test]
    fn python_underscore_convention_classifies_visibility() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "tool",
            "tool/main.py",
            Language::Python,
            "def helper():\n    pass\n\
             def _internal():\n    pass\n\
             def __hidden():\n    pass\n\
             class Store:\n\
            \x20   def __init__(self):\n        pass\n",
        ));
        let vis = |name: &str| {
            parsed
                .facts
                .iter()
                .find(|f| f.simple_name == name)
                .unwrap_or_else(|| panic!("no fact for {name}: {:?}", parsed.facts))
                .visibility
        };
        assert_eq!(vis("helper"), Visibility::Public);
        assert_eq!(vis("_internal"), Visibility::Crate);
        assert_eq!(vis("__hidden"), Visibility::Private);
        // A dunder is a protocol hook, not a private helper.
        assert_eq!(vis("__init__"), Visibility::Public);
    }

    // trait and trait-impl items inherit the trait's
    // reach; an inherent-impl item keeps its own modifier.
    #[trace("TC-081", "FR-009-AC-4")]
    #[test]
    fn rust_trait_items_are_public_and_inherent_impl_items_are_not() {
        let parsed = rust(
            "pub trait Persist {\n\
            \x20   fn save(&self) {}\n\
             }\n\
             pub struct Store;\n\
             impl Persist for Store {\n\
            \x20   fn save(&self) {}\n\
             }\n\
             impl Store {\n\
            \x20   fn helper(&self) {}\n\
             }\n",
        );
        let by_name: Vec<_> = parsed
            .facts
            .iter()
            .filter(|f| f.simple_name == "save")
            .map(|f| f.visibility)
            .collect();
        assert_eq!(
            by_name,
            vec![Visibility::Public, Visibility::Public],
            "trait default body and trait impl both reach through the trait"
        );
        let helper = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "helper")
            .expect("inherent impl method");
        assert_eq!(helper.visibility, Visibility::Private);
    }

    // parameter types and return type, receiver as self.
    #[trace("TC-082", "FR-009-AC-5")]
    #[test]
    fn signature_renders_parameter_types_and_return_type() {
        let parsed = rust(
            "impl Store {\n\
            \x20   pub fn parse(&self, input: &str, limit: u32) -> Result<Doc, Error> {}\n\
             }\n",
        );
        let parse_fn = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "parse")
            .expect("method fact");
        assert_eq!(
            parse_fn.signature.as_deref(),
            Some("(self, &str, u32) -> Result<Doc, Error>")
        );

        let ts = parse_file(&SourceFile::new(
            "agent-ix",
            "ui",
            "src/store.ts",
            Language::TypeScript,
            "export function render(node: Node, depth: number): string { return ''; }\n",
        ));
        let render = ts
            .facts
            .iter()
            .find(|f| f.simple_name == "render")
            .expect("function fact");
        assert_eq!(
            render.signature.as_deref(),
            Some("(Node, number) -> string")
        );
    }

    // reformatting and in-list comments change nothing.
    #[trace("TC-083", "FR-009-AC-6")]
    #[test]
    fn signature_is_stable_across_reformatting_and_comments() {
        let compact = rust("pub fn parse(input: &str, limit: u32) -> Doc {}\n");
        let sprawling = rust(
            "pub fn parse(\n\
            \x20   // the source text\n\
            \x20   input:   &str,\n\
            \x20   /* how many */ limit:\n\
            \x20       u32,\n\
             ) -> Doc\n\
             {}\n",
        );
        let signature = |parsed: &ParsedFile| {
            parsed
                .facts
                .iter()
                .find(|f| f.simple_name == "parse")
                .expect("function fact")
                .signature
                .clone()
        };
        assert_eq!(signature(&compact), signature(&sprawling));
        assert_eq!(signature(&compact).as_deref(), Some("(&str, u32) -> Doc"));
    }

    // unannotated params fall back to names; a
    // declaration with no parameter list carries no signature.
    #[trace("TC-084", "FR-009-AC-7")]
    #[test]
    fn unannotated_parameters_render_names_and_non_callables_have_no_signature() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "tool",
            "tool/main.py",
            Language::Python,
            "def merge(left, right, *rest):\n    pass\nclass Store:\n    pass\n",
        ));
        let merge = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "merge")
            .expect("function fact");
        assert_eq!(merge.signature.as_deref(), Some("(left, right, *rest)"));

        let store = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "Store")
            .expect("class fact");
        assert_eq!(store.signature, None, "a type has no parameter list");
        let file = parsed
            .facts
            .iter()
            .find(|f| f.object_type == ObjectType::CodeFile)
            .expect("file fact");
        assert_eq!(file.signature, None);
        assert_eq!(file.visibility, Visibility::Public);
    }

    // a parameter-type change is visible in the
    // signature and invisible to identity; a new private helper disturbs no
    // existing record.
    #[trace("TC-085", "FR-009-AC-8")]
    #[test]
    fn parameter_type_change_moves_the_signature_not_the_identity() {
        let before = rust("pub fn parse(input: &str) -> Doc {}\n");
        let after = rust("pub fn parse(input: &[u8]) -> Doc {}\n");
        let fact_of = |parsed: &ParsedFile| {
            parsed
                .facts
                .iter()
                .find(|f| f.simple_name == "parse")
                .expect("function fact")
                .clone()
        };
        let (a, b) = (fact_of(&before), fact_of(&after));
        assert_eq!(a.qualified_name, b.qualified_name, "identity is name-keyed");
        assert_ne!(
            a.signature, b.signature,
            "a parameter-type change must not read as a body-only edit"
        );

        let with_helper = rust("pub fn parse(input: &str) -> Doc {}\nfn helper() {}\n");
        let helper = with_helper
            .facts
            .iter()
            .find(|f| f.simple_name == "helper")
            .expect("helper fact");
        assert!(
            !helper.visibility.is_exported(),
            "a private helper is not part of the export set"
        );
        assert_eq!(
            fact_of(&with_helper),
            a,
            "adding a private helper leaves the existing declaration untouched"
        );
    }

    // a Rust fixture yields all four fact types.
    #[trace("TC-001", "FR-001-AC-1")]
    #[test]
    fn rust_fixture_yields_every_fact_type() {
        let parsed = rust(
            r#"
mod store {
    pub struct Store { pub n: u32 }
    pub enum Mode { On, Off }
    pub trait Persist { fn save(&self); }
    impl Store {
        pub fn upsert(&self) {}
    }
    pub fn helper() {}
}
"#,
        );
        let types: Vec<_> = parsed
            .facts
            .iter()
            .map(|f| f.object_type)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(
            types,
            vec![
                ObjectType::CodeFile,
                ObjectType::Module,
                ObjectType::Function,
                ObjectType::Type
            ]
        );
    }

    // a method is named with its implementing type.
    #[trace("TC-009", "FR-002-AC-2")]
    #[test]
    fn methods_are_named_by_their_implementing_type() {
        let parsed = rust(
            r#"
pub struct Store;
impl Store {
    pub fn upsert(&self) {}
}
trait Persist { fn save(&self); }
impl Persist for Store {
    fn save(&self) {}
}
"#,
        );
        let names: Vec<_> = parsed
            .facts
            .iter()
            .filter(|f| f.object_type == ObjectType::Function)
            .map(|f| f.qualified_name.as_str())
            .collect();
        assert!(
            names.contains(&"agent-ix/quire-code-rs/src/lib.rs::Store::upsert"),
            "got {names:?}"
        );
        // A trait method shares the naming scheme of an inherent one.
        assert!(
            names.contains(&"agent-ix/quire-code-rs/src/lib.rs::Store::save"),
            "got {names:?}"
        );
    }

    // an empty file still yields one code_file fact.
    #[trace("TC-004", "FR-001-AC-4")]
    #[test]
    fn an_empty_file_still_yields_its_file_fact() {
        let parsed = rust("");
        assert_eq!(parsed.facts.len(), 1);
        assert_eq!(parsed.facts[0].object_type, ObjectType::CodeFile);
    }

    // facts carry a kind and one-based inclusive spans.
    #[trace("TC-005", "FR-001-AC-5")]
    #[test]
    fn facts_carry_kind_and_one_based_spans() {
        let parsed = rust("pub fn first() {}\n");
        let func = parsed
            .facts
            .iter()
            .find(|f| f.object_type == ObjectType::Function)
            .expect("function fact");
        assert_eq!(func.kind, "function");
        assert_eq!(func.span.start, 1);
        assert!(func.span.end >= func.span.start);
    }

    // facts are ordered by declaration start position.
    #[trace("TC-006", "FR-001-AC-6")]
    #[test]
    fn facts_are_ordered_by_start_position() {
        let parsed = rust("fn a() {}\nfn b() {}\nfn c() {}\n");
        let lines: Vec<_> = parsed
            .facts
            .iter()
            .filter(|f| f.object_type == ObjectType::Function)
            .map(|f| f.span.start)
            .collect();
        let mut sorted = lines.clone();
        sorted.sort_unstable();
        assert_eq!(lines, sorted);
    }

    // intact declarations survive a malformed sibling.
    #[trace("TC-041", "FR-007-AC-3")]
    #[test]
    fn a_malformed_declaration_does_not_sink_its_siblings() {
        let parsed = rust("fn good() {}\nfn broken( {\nfn also_good() {}\n");
        assert!(
            !parsed.diagnostics.is_empty(),
            "a syntax error should be diagnosed"
        );
        let names: Vec<_> = parsed
            .facts
            .iter()
            .map(|f| f.simple_name.as_str())
            .collect();
        assert!(names.contains(&"good"), "got {names:?}");
    }

    // the unparseable declaration contributes nothing,
    // while its intact siblings survive.
    #[trace("TC-041", "FR-007-AC-3")]
    #[test]
    fn an_unparseable_declaration_contributes_no_fact() {
        let parsed = rust("fn good() {}\nfn broken( {\nfn also_good() {}\n");
        let names: Vec<_> = parsed
            .facts
            .iter()
            .map(|f| f.simple_name.as_str())
            .collect();
        assert!(names.contains(&"good"), "got {names:?}");
        assert!(
            !names.contains(&"broken"),
            "a declaration the grammar could not resolve must yield no fact: {names:?}"
        );
    }

    // an error inside a body does not cost the
    // declaration its fact. Its signature is readable, so its identity is too.
    #[trace("TC-075", "FR-007-AC-7")]
    #[test]
    fn a_body_error_does_not_suppress_the_declaration() {
        let parsed = rust("fn outer() {\n    let x = ;\n}\nfn after() {}\n");
        let names: Vec<_> = parsed
            .facts
            .iter()
            .map(|f| f.simple_name.as_str())
            .collect();
        assert!(
            names.contains(&"outer"),
            "a typo in the body must not cost the function its node: {names:?}"
        );
        assert!(names.contains(&"after"), "got {names:?}");
        assert!(
            parsed.diagnostics.iter().any(|d| d.code == "parse_error"),
            "the error is still diagnosed"
        );
    }

    // a file the grammar cannot resolve contributes its
    // `code_file` fact and nothing else.
    #[trace("TC-071", "FR-007-AC-6")]
    #[test]
    fn an_error_root_yields_the_file_fact_alone() {
        // A lifetime token where an item must begin defeats the grammar's
        // recovery for the whole file: the `fn` that follows is textually a
        // declaration and yields no fact. Distinct from TC-075, where the error
        // is *inside* an otherwise readable declaration and the fact survives.
        let parsed = rust("'x fn never_reached() {}\n");
        let kinds: Vec<_> = parsed.facts.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            vec!["file"],
            "an unresolvable root contributes the code_file fact and nothing else: {:?}",
            parsed
                .facts
                .iter()
                .map(|f| f.simple_name.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            parsed.diagnostics.iter().any(|d| d.code == "parse_error"),
            "the unreadable root is still diagnosed: {:?}",
            parsed.diagnostics
        );
    }

    // a TypeScript interface member is the same
    // declaration as a trait method, and is a fact for the same reason.
    #[trace("TC-090", "FR-001-AC-9")]
    #[test]
    fn an_interface_member_is_a_declaration_of_its_interface() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "demo",
            "src/index.ts",
            Language::TypeScript,
            "export interface Persist {\n  save(): void;\n}\n",
        ));
        let save = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "save")
            .expect("the interface member is a fact");
        assert_eq!(save.object_type, ObjectType::Function);
        assert_eq!(
            save.parent.as_deref(),
            Some("agent-ix/demo/src/index.ts::Persist")
        );
    }

    // an abstract method is a declaration too. Its own
    // grammar node, and the half of an abstract class's surface that has no
    // body — the part a subclass is obliged to provide.
    #[trace("TC-100", "FR-001-AC-9")]
    #[test]
    fn an_abstract_method_is_a_declaration_of_its_class() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "demo",
            "src/index.ts",
            Language::TypeScript,
            "export abstract class Base {\n  abstract run(): void;\n}\n",
        ));
        let run = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "run")
            .expect("the abstract method is a fact");
        assert_eq!(run.object_type, ObjectType::Function);
        assert_eq!(
            run.parent.as_deref(),
            Some("agent-ix/demo/src/index.ts::Base")
        );
    }

    // a const initialized with a function is a callable
    // declaration; a const initialized with anything else is not.
    #[trace("TC-091", "FR-001-AC-10")]
    #[test]
    fn only_a_const_holding_a_function_is_a_declaration() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "demo",
            "src/index.ts",
            Language::TypeScript,
            "export const handler = (): void => {};\n             export const legacy = function () {};\n             export const LIMIT = 20;\n             export const config = { retries: 2 };\n",
        ));
        let callables: Vec<_> = parsed
            .facts
            .iter()
            .filter(|f| f.object_type == ObjectType::Function)
            .map(|f| f.simple_name.as_str())
            .collect();
        assert_eq!(
            callables,
            vec!["handler", "legacy"],
            "the node kind is the same for all four; only the value says which \
             two declare a callable"
        );
    }

    // an annotation run does not escape the block that
    // opened it. A comment trailing inside one declaration introduced nothing,
    // and must not become a claim about the next one.
    #[trace("TC-099", "FR-005-AC-9")]
    #[test]
    fn a_trailing_comment_does_not_attach_to_the_next_declaration() {
        let parsed = rust(
            "pub fn alpha() {\n    // TC-001 describes something inside alpha.\n}\n\npub fn beta() {}\n",
        );
        let comment = parsed
            .comments
            .iter()
            .find(|c| c.text.contains("TC-001"))
            .expect("the comment is recorded");
        assert_eq!(
            comment.owner, "agent-ix/quire-code-rs/src/lib.rs::alpha",
            "a comment inside alpha's body belongs to alpha, and giving it to \
             beta would attribute a verification claim to a test that does not \
             carry it"
        );
    }

    // an `export` wrapper is transparent to the comment
    // above it. The keyword is a node too, and treating it as the end of the
    // annotation run gave the comment back to the file.
    #[trace("TC-098", "FR-005-AC-9")]
    #[test]
    fn an_export_wrapper_does_not_break_leading_attribution() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "demo",
            "src/index.ts",
            Language::TypeScript,
            "// Implements: FR-001-AC-1\nexport class StoreView {}\n",
        ));
        let comment = parsed
            .comments
            .iter()
            .find(|c| c.text.contains("FR-001-AC-1"))
            .expect("the comment is recorded");
        assert_eq!(comment.owner, "agent-ix/demo/src/index.ts::StoreView");
    }

    // a Rust trait method is a declaration, parented by
    // its trait.
    #[trace("TC-089", "FR-001-AC-9")]
    #[test]
    fn a_trait_method_is_a_declaration_of_its_trait() {
        let parsed = rust("pub trait Persist {\n    fn save(&self);\n}\n");
        let save = parsed
            .facts
            .iter()
            .find(|f| f.simple_name == "save")
            .expect("the trait method is a fact");
        assert_eq!(save.object_type, ObjectType::Function);
        assert_eq!(
            save.qualified_name,
            "agent-ix/quire-code-rs/src/lib.rs::Persist::save"
        );
        assert_eq!(
            save.parent.as_deref(),
            Some("agent-ix/quire-code-rs/src/lib.rs::Persist"),
            "the trait declares it, so the trait contains it"
        );
    }

    // a method's containment parent is the declaration its
    // qualified name names, whichever language declared it.
    #[trace("TC-092", "FR-003-AC-6")]
    #[test]
    fn containment_parent_is_the_declaring_type_in_every_language() {
        let cases = [
            (
                Language::Rust,
                "src/lib.rs",
                "pub struct Store;\n\nimpl Store {\n    pub fn upsert(&self) {}\n}\n",
            ),
            (
                Language::TypeScript,
                "src/index.ts",
                "export class Store {\n  upsert(): void {}\n}\n",
            ),
            (
                Language::Python,
                "src/store.py",
                "class Store:\n    def upsert(self) -> None:\n        pass\n",
            ),
        ];
        for (language, path, source) in cases {
            let parsed = parse_file(&SourceFile::new("agent-ix", "demo", path, language, source));
            let method = parsed
                .facts
                .iter()
                .find(|f| f.simple_name == "upsert")
                .unwrap_or_else(|| panic!("{path}: the method is a fact"));
            let (prefix, _) = method
                .qualified_name
                .rsplit_once("::")
                .expect("a method name carries its type");
            assert_eq!(
                method.parent.as_deref(),
                Some(prefix),
                "{path}: the name says {prefix} declares it and containment must agree"
            );
        }
    }

    // a comment above a declaration's attributes belongs to
    // that declaration, not to the scope the attributes sit in.
    #[trace("TC-093", "FR-005-AC-9")]
    #[test]
    fn a_leading_comment_belongs_to_the_declaration_it_introduces() {
        let parsed = rust("// TC-001 covers this.\n#[test]\nfn a_test() {}\n");
        let comment = parsed
            .comments
            .iter()
            .find(|c| c.text.contains("TC-001"))
            .expect("the comment is recorded");
        assert_eq!(comment.owner, "agent-ix/quire-code-rs/src/lib.rs::a_test");
        assert!(
            comment.owner_is_test,
            "the attribute the comment sits above is what makes it a test"
        );
    }

    // an inner doc comment describes what it is written
    // inside, even when a declaration follows it.
    #[trace("TC-094", "FR-005-AC-9")]
    #[test]
    fn an_inner_doc_comment_stays_with_its_enclosing_scope() {
        let parsed = rust("//! Storage. Implements FR-002.\n\npub struct Store;\n");
        let comment = parsed
            .comments
            .iter()
            .find(|c| c.text.contains("FR-002"))
            .expect("the comment is recorded");
        assert_eq!(
            comment.owner, "agent-ix/quire-code-rs/src/lib.rs",
            "a module doc belongs to the module, not to the next item"
        );
    }

    // an attribute that names a test marks the item after its run, and no other.
    #[trace("TC-072", "FR-005-AC-8")]
    #[test]
    fn a_test_attribute_marks_only_the_item_it_precedes() {
        let marked = |source: &str| -> Vec<bool> {
            let parsed = rust(source);
            let comments = parsed.comments.iter();
            comments
                .filter(|comment| comment.text.starts_with("//"))
                .map(|comment| comment.owner_is_test)
                .collect()
        };
        assert_eq!(
            marked("/// a\n#[test]\n#[ignore]\nfn a() {}\n/// b\nfn b() {}\n"),
            [true, false]
        );
        assert_eq!(marked("/// a\n#[ignore]\nfn a() {}\n"), [false]);
        assert_eq!(
            marked("/// a\n#[test]\nconst A: u8 = 1;\nfn b() {\n    // b\n}\n"),
            [false, false]
        );
    }

    // a receiver behind a path is no name, so its call is no call site.
    #[trace("TC-045", "FR-008-CON-1")]
    #[test]
    fn a_receiver_behind_a_path_yields_no_call_site() {
        let sites = |source: &str| -> Vec<String> {
            let parsed = rust(&format!("fn f() {{ {source}; }}"));
            let calls = parsed.calls.iter();
            calls
                .map(|call| format!("{:?} {}", call.receiver.as_deref(), call.callee))
                .collect()
        };
        assert_eq!(sites("a.b()"), ["Some(\"a\") b"]);
        assert_eq!(sites("a::b()"), ["Some(\"a\") b"]);
        assert_eq!(sites("a::b.c()"), [""; 0]);
        // Every call is judged by the text before it alone.
        assert_eq!(
            sites("a.b(x::Y).c.d()"),
            ["Some(\"a\") b"],
            "the path stands before `d` only"
        );
        assert_eq!(
            sites("((a.b(x::Y)).c.d()).e.f()"),
            ["Some(\"a\") b"],
            "a bracket around each call changes nothing"
        );
        assert_eq!(
            sites("(x::Y).b(c.d()).e.f()"),
            ["Some(\"c\") d"],
            "the path stands before the argument"
        );
        assert_eq!(sites("a.b().c.d()"), ["Some(\"c\") d", "Some(\"a\") b"]);
        assert_eq!(
            sites("x::y.z(a.b())"),
            ["Some(\"a\") b"],
            "an argument is no part of the callee around it"
        );
    }

    // the diagnostic carries path and first error position.
    #[trace("TC-040", "FR-007-AC-2")]
    #[test]
    fn parse_diagnostics_carry_a_position() {
        let parsed = rust("fn good() {}\nfn broken( {\n");
        let diag = parsed
            .diagnostics
            .iter()
            .find(|d| d.code == "parse_error")
            .expect("parse error diagnostic");
        assert_eq!(diag.path, "src/lib.rs");
        assert!(diag.line.is_some());
    }

    // arbitrary input yields a diagnostic, never a panic.
    #[trace("TC-043", "FR-007-AC-5", "FR-007-CON-1")]
    #[test]
    fn arbitrary_input_never_panics() {
        for content in ["", "\0\0\0", "((((((", "🙂🙂🙂", "fn"] {
            let parsed = rust(content);
            assert!(!parsed.facts.is_empty(), "code_file fact is always present");
        }
    }

    // Python yields class, method and function facts.
    #[trace("TC-003", "FR-001-AC-3")]
    #[test]
    fn python_fixture_yields_classes_and_functions() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "tool",
            "tool/main.py",
            Language::Python,
            "class Store:\n    def upsert(self):\n        pass\n\ndef helper():\n    pass\n",
        ));
        let names: Vec<_> = parsed
            .facts
            .iter()
            .map(|f| f.qualified_name.as_str())
            .collect();
        assert!(
            names.contains(&"agent-ix/tool/tool/main.py::Store"),
            "got {names:?}"
        );
        assert!(
            names.contains(&"agent-ix/tool/tool/main.py::Store::upsert"),
            "got {names:?}"
        );
        assert!(
            names.contains(&"agent-ix/tool/tool/main.py::helper"),
            "got {names:?}"
        );
    }

    // `code_module` denotes a namespace declared *within*
    // a file, never a file that merely happens to be importable.
    #[trace("TC-076", "FR-001-AC-8")]
    #[test]
    fn only_in_file_namespaces_yield_module_facts() {
        let python = parse_file(&SourceFile::new(
            "agent-ix",
            "tool",
            "tool/main.py",
            Language::Python,
            "class Store:\n    pass\n",
        ));
        assert!(
            !python
                .facts
                .iter()
                .any(|f| f.object_type == ObjectType::Module),
            "a Python file is its own module; a second node would give one \
             construct two identities"
        );

        let rust_mod = rust("pub mod inner {\n    pub fn f() {}\n}\n");
        assert!(
            rust_mod
                .facts
                .iter()
                .any(|f| f.object_type == ObjectType::Module),
            "a Rust `mod` block is a namespace within the file"
        );

        let ts_namespace = parse_file(&SourceFile::new(
            "agent-ix",
            "ui",
            "src/app.ts",
            Language::TypeScript,
            "export namespace Inner {\n  export function f(): void {}\n}\n",
        ));
        assert!(
            ts_namespace
                .facts
                .iter()
                .any(|f| f.object_type == ObjectType::Module),
            "a TypeScript namespace is a namespace within the file: {:?}",
            ts_namespace.facts
        );
    }

    // TypeScript and TSX yield their declaration forms.
    #[trace("TC-002", "FR-001-AC-2")]
    #[test]
    fn typescript_fixture_yields_classes_interfaces_and_aliases() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "ui",
            "src/store.ts",
            Language::TypeScript,
            "export interface Shape { n: number }\n\
             export type Alias = Shape;\n\
             export class Store {\n  upsert(): void {}\n}\n",
        ));
        let kinds: Vec<_> = parsed.facts.iter().map(|f| f.kind).collect();
        assert!(kinds.contains(&"interface"), "got {kinds:?}");
        assert!(kinds.contains(&"type_alias"), "got {kinds:?}");
        assert!(kinds.contains(&"class"), "got {kinds:?}");
        assert!(kinds.contains(&"method"), "got {kinds:?}");
    }

    #[test]
    fn tsx_parses_with_its_own_grammar() {
        let parsed = parse_file(&SourceFile::new(
            "agent-ix",
            "ui",
            "src/App.tsx",
            Language::Tsx,
            "export class App {\n  render() { return <div />; }\n}\n",
        ));
        assert!(
            parsed.diagnostics.iter().all(|d| d.code != "parse_error"),
            "TSX should parse cleanly: {:?}",
            parsed.diagnostics
        );
        assert!(parsed.facts.iter().any(|f| f.kind == "class"));
    }
}
