//! Language selection.
//!
//! Implements the language half of
//! [FR-013](../../../spec/functional/FR-013-borrowed-parse-tree-api.md).
//! Each variant is reachable only through its own Cargo feature
//! (FR-013-CON-3): a crate compiled with one grammar feature has that
//! grammar's variants only, so
//! `--no-default-features --features rust` cannot construct, match on, or
//! link the grammar for a language it did not ask for.

use ix_trace_rs::implements;

/// A source language this crate can parse.
///
/// `#[non_exhaustive]`: a language is an open set this crate does not own the
/// full membership of. Adding a language is additive for every
/// existing consumer's `match`, unlike a closed decision domain this crate
/// *does* own (there is none here — contrast the consumer-owned
/// classification enums this crate deliberately does not define; see the
/// crate-level docs).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    #[cfg(feature = "rust")]
    Rust,
    #[cfg(feature = "python")]
    Python,
    #[cfg(feature = "typescript")]
    TypeScript,
    #[cfg(feature = "typescript")]
    Tsx,
    #[cfg(feature = "bash")]
    Bash,
    #[cfg(feature = "c")]
    C,
    #[cfg(feature = "cpp")]
    Cpp,
    #[cfg(feature = "ada")]
    Ada,
    #[cfg(feature = "java")]
    Java,
    #[cfg(feature = "csharp")]
    CSharp,
    #[cfg(feature = "go")]
    Go,
}

impl Language {
    /// The tree-sitter grammar for this language.
    ///
    /// Exhaustive without a wildcard arm: every variant that can exist is
    /// gated by the same feature as its grammar dependency, so there is no
    /// reachable variant this match does not cover.
    #[implements("FR-013-CON-3")]
    pub(crate) fn grammar(self) -> tree_sitter::Language {
        match self {
            #[cfg(feature = "rust")]
            Language::Rust => tree_sitter_rust::LANGUAGE.into(),
            #[cfg(feature = "python")]
            Language::Python => tree_sitter_python::LANGUAGE.into(),
            #[cfg(feature = "typescript")]
            Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            #[cfg(feature = "typescript")]
            Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            #[cfg(feature = "bash")]
            Language::Bash => tree_sitter_bash::LANGUAGE.into(),
            #[cfg(feature = "c")]
            Language::C => tree_sitter_c::LANGUAGE.into(),
            #[cfg(feature = "cpp")]
            Language::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            #[cfg(feature = "ada")]
            Language::Ada => tree_sitter_ada::LANGUAGE.into(),
            #[cfg(feature = "java")]
            Language::Java => tree_sitter_java::LANGUAGE.into(),
            #[cfg(feature = "csharp")]
            Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            #[cfg(feature = "go")]
            Language::Go => tree_sitter_go::LANGUAGE.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    // every compiled-in language loads its grammar.
    #[trace("TC-137", "FR-013-CON-3")]
    #[test]
    fn every_compiled_language_loads_its_grammar() {
        let languages: &[Language] = &[
            #[cfg(feature = "rust")]
            Language::Rust,
            #[cfg(feature = "python")]
            Language::Python,
            #[cfg(feature = "typescript")]
            Language::TypeScript,
            #[cfg(feature = "typescript")]
            Language::Tsx,
            #[cfg(feature = "bash")]
            Language::Bash,
            #[cfg(feature = "c")]
            Language::C,
            #[cfg(feature = "cpp")]
            Language::Cpp,
            #[cfg(feature = "ada")]
            Language::Ada,
            #[cfg(feature = "java")]
            Language::Java,
            #[cfg(feature = "csharp")]
            Language::CSharp,
            #[cfg(feature = "go")]
            Language::Go,
        ];
        for language in languages {
            let mut parser = tree_sitter::Parser::new();
            let loaded = parser.set_language(&language.grammar());
            assert!(loaded.is_ok(), "grammar failed to load for {language:?}");
        }
    }

    // with only the `rust` feature compiled, `Language`
    // has exactly the one variant that feature enables — checked by
    // compiling only under that exact feature set, not by inspection.
    #[trace("TC-138", "FR-013-CON-3")]
    #[cfg(all(
        feature = "rust",
        not(feature = "python"),
        not(feature = "typescript"),
        not(feature = "bash"),
        not(feature = "c"),
        not(feature = "cpp"),
        not(feature = "ada"),
        not(feature = "java"),
        not(feature = "csharp"),
        not(feature = "go")
    ))]
    #[test]
    fn rust_only_build_has_one_language_variant() {
        let only = Language::Rust;
        // If another language variant were reachable under this
        // feature set, this match would fail to compile as non-exhaustive —
        // the assertion is the compiler accepting the match, not the runtime
        // value.
        match only {
            Language::Rust => {}
        }
    }
}
