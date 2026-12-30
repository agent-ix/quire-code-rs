# Changelog

## [Unreleased]

## [0.5.0] — 2026-12-29

### Added

- Opt-in parse grammars in `quire-code-parse`, each behind its own feature: C and
  C++ (`c`, `cpp`, SWM-981), Ada (`ada`), C# (`csharp`), Java (`java`) and Go
  (`go`, PLAT-2648). None is on by default.

### Fixed

- Trees are walked without the call stack, so deeply nested source cannot
  overflow it (PLAT-2550).

### Changed

- `ParsedFile::diagnostic()` now reports a syntax error in a TypeScript interface
  or enum declared inside a function body. It returned `None` before;
  `syntax_error()` is unchanged.
- An import inside nested statements, such as an `export` in an `export` or an
  `import` in an exported module declaration, is recorded once, at its own line
  (FR-003-AC-7, PLAT-2550). It was recorded once for each statement around it.
  The `count` and the `evidence` of such `imports` edges can go down, and there
  can be fewer unresolved-import diagnostics. The edges stay the same.
