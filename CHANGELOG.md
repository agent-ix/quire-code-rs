# Changelog

## [Unreleased]

### Changed

- An import inside nested statements, such as an `export` in an `export` or an
  `import` in an exported module declaration, is recorded once, at its own line
  (FR-003-AC-7, PLAT-2550). It was recorded once for each statement around it.
  The `count` and the `evidence` of such `imports` edges can go down, and there
  can be fewer unresolved-import diagnostics. The edges stay the same.
