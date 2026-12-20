//! Run the governed graph-quality measurement pipeline on local inputs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use quire_code_rs::measurement::{
    build_observation, build_quoin_collection, canonical_bytes, plan_frontmatter,
    protected_apparatus, reconcile_repetitions, CollectionInputs, Population, PopulationState,
    DEFINITION_VERSION, METRIC, PLAN_ID,
};
use serde_json::{json, Value};

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(result) => {
            use std::io::Write;
            if let Err(error) = std::io::stdout().lock().write_all(&result.stdout) {
                eprintln!("stdout: {error}");
                return ExitCode::FAILURE;
            }
            if result.decision_passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

struct RunResult {
    stdout: Vec<u8>,
    decision_passed: bool,
}

fn run(args: Vec<String>) -> Result<RunResult, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("could not identify measurement producer: {error}"))?;
    run_with_producer(args, &executable)
}

fn run_with_producer(args: Vec<String>, producer_executable: &Path) -> Result<RunResult, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        eprintln!("{}", usage());
        return Ok(RunResult {
            stdout: Vec::new(),
            decision_passed: true,
        });
    }
    let parsed = Args::parse(args)?;
    validate_inputs(&parsed)?;
    validate_release_extractor(&parsed.repo_root, &parsed.extractor)?;
    validate_release_producer(&parsed.repo_root, producer_executable)?;
    validate_release_scorer(&parsed.corpus, &parsed.scorer)?;
    verify_clean_source(&parsed.repo_root, "quire-code-rs")?;
    verify_clean_source(&parsed.corpus, "quire-corpus")?;
    let artifacts = validate_plan(&parsed.quire, &parsed.repo_root)?;

    let population = inspect_population(&parsed.corpus)?;
    let raw_relative = "raw/scorer-report.json";
    let raw_path = parsed.output_dir.join(raw_relative);
    fs::create_dir_all(raw_path.parent().expect("raw path has parent"))
        .map_err(|error| format!("{}: {error}", raw_path.display()))?;

    let (report, raw_bytes, repetitions) = if population.state == PopulationState::Measured {
        let runs = (0..SCORER_RUNS)
            .map(|_| score_once(&parsed))
            .collect::<Result<Vec<_>, _>>()?;
        let (report, raw, repetitions) =
            reconcile_repetitions(runs).map_err(|error| error.to_string())?;
        (Some(report), raw, repetitions)
    } else {
        let reason = serde_json::to_vec(&json!({
            "state": population.state,
            "files_seen": population.files_seen,
            "supported_files": population.supported_files,
            "unreadable_files": population.unreadable_files,
            "unsupported_files": population.unsupported_files
        }))
        .map_err(|error| error.to_string())?;
        (None, reason, 0)
    };
    fs::write(&raw_path, &raw_bytes).map_err(|error| format!("{}: {error}", raw_path.display()))?;

    let observation = build_observation(report.as_ref(), &population, raw_relative)
        .map_err(|error| error.to_string())?;
    let collection_inputs = CollectionInputs {
        timestamp: parsed.timestamp,
        node_version: parsed.node_version,
        rust_version: parsed.rust_version,
        source_remote: parsed.source_remote,
        corpus_remote: parsed.corpus_remote,
        repetitions,
        artifacts,
    };
    let collection = build_quoin_collection(&observation, report.as_ref(), &collection_inputs)
        .map_err(|error| error.to_string())?;
    let mut stdout = canonical_bytes(&collection).map_err(|error| error.to_string())?;
    stdout.push(b'\n');
    // The typed observation's value is the single edge false-positive count;
    // the exit status reads that same value. A non-measured run has no report.
    let decision_passed =
        report.is_some() && collection.pointer("/observations/0/value") == Some(&json!(0));
    Ok(RunResult {
        stdout,
        decision_passed,
    })
}

/// MP-001 `statistical_design.repetitions`: scorer runs per invocation.
const SCORER_RUNS: usize = 2;

fn score_once(args: &Args) -> Result<(Value, Vec<u8>), String> {
    let mut command = Command::new(&args.scorer);
    command
        .arg("--root")
        .arg(&args.corpus)
        .arg("score")
        .arg("--producer")
        .arg(&args.extractor);
    for template in ["--org", "{org}", "--repo", "{repo}", "{input}"] {
        command.arg("--producer-arg").arg(template);
    }
    command.arg("--json");
    command.current_dir(&args.corpus);
    let output = command
        .output()
        .map_err(|error| format!("could not run corpus scorer: {error}"))?;
    if output.stdout.is_empty() {
        return Err(format!(
            "corpus scorer emitted no JSON: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let report: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "corpus scorer output is not JSON: {error}; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((report, output.stdout))
}

/// Validate MP-001 and return its protected apparatus paths.
fn validate_plan(quire: &Path, repo: &Path) -> Result<Vec<String>, String> {
    let path = repo.join("spec/assurance/MP-001-graph-quality-observation.md");
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    validate_plan_semantics(&text)?;
    let output = Command::new(quire)
        .arg("validate")
        .arg("--scope")
        .arg(repo)
        .arg("spec/assurance/MP-001-graph-quality-observation.md")
        .output()
        .map_err(|error| format!("could not run Quire: {error}"))?;
    if output.status.success() {
        return protected_apparatus(&text).map_err(|error| error.to_string());
    }
    Err(format!(
        "MP-001 failed Quire validation: {}",
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn validate_plan_semantics(text: &str) -> Result<(), String> {
    let frontmatter = plan_frontmatter(text).map_err(|error| format!("MP-001: {error}"))?;
    for expected in [
        format!("id: {PLAN_ID}"),
        "type: MeasurementPlan".into(),
        "status: active".into(),
        format!("metric: {METRIC}"),
        format!("definition_version: {DEFINITION_VERSION}"),
        "  sampling: complete census with no sampling; preserve language, node-kind, relation-kind, and resolver-tier strata".into(),
        "objective:".into(),
        "  direction: zero".into(),
        "  estimator: count".into(),
        "  decision_rule:".into(),
        "    comparator: eq".into(),
        "    threshold: 0".into(),
    ] {
        if !frontmatter.lines().any(|line| line == expected) {
            return Err(format!("MP-001 semantic mismatch: expected `{expected}`"));
        }
    }
    Ok(())
}

fn verify_clean_source(root: &Path, name: &str) -> Result<(), String> {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|error| format!("could not inspect {name} source state: {error}"))?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Err(format!("{name} source state is not clean"));
    }
    Ok(())
}

fn inspect_population(corpus: &Path) -> Result<Population, String> {
    let roots = vec![corpus.join("fixtures")];
    let mut files_seen = 0;
    let mut supported_files = 0;
    let mut unreadable_files = 0;
    let mut unsupported_files = 0;
    let mut pending = roots;
    pending.sort();
    while let Some(path) = pending.pop() {
        let entries =
            fs::read_dir(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut entries = entries
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        entries.sort_by_key(|entry| entry.path());
        for entry in entries.into_iter().rev() {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            if !inside_source_tree(&path) {
                continue;
            }
            files_seen += 1;
            if supported(&path) {
                supported_files += 1;
                if fs::read_to_string(&path).is_err() {
                    unreadable_files += 1;
                }
            } else {
                unsupported_files += 1;
            }
        }
    }
    let state = if files_seen == 0 {
        PopulationState::Empty
    } else if unreadable_files > 0 {
        PopulationState::Unreadable
    } else if supported_files == 0 {
        PopulationState::Unsupported
    } else {
        PopulationState::Measured
    };
    Ok(Population {
        state,
        files_seen,
        supported_files,
        unreadable_files,
        unsupported_files,
    })
}

fn inside_source_tree(path: &Path) -> bool {
    path.ancestors().any(|parent| {
        parent
            .file_name()
            .is_some_and(|name| name == "input" || name == "variant")
    })
}

fn supported(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("rs" | "ts" | "tsx" | "py")
    )
}

fn validate_inputs(args: &Args) -> Result<(), String> {
    for (name, value) in [
        ("timestamp", &args.timestamp),
        ("node-version", &args.node_version),
        ("rust-version", &args.rust_version),
        ("source-remote", &args.source_remote),
        ("corpus-remote", &args.corpus_remote),
    ] {
        if value.is_empty() {
            return Err(format!("missing --{name}"));
        }
    }
    Ok(())
}

fn validate_release_extractor(repo: &Path, extractor: &Path) -> Result<(), String> {
    let expected_extractor = repo.join("target/release/extract_tree");
    let actual =
        fs::canonicalize(extractor).map_err(|error| format!("{}: {error}", extractor.display()))?;
    let expected = fs::canonicalize(&expected_extractor)
        .map_err(|error| format!("{}: {error}", expected_extractor.display()))?;
    if actual != expected {
        return Err(format!(
            "--extractor must be the release binary {}",
            expected.display()
        ));
    }
    Ok(())
}

/// The scorer is the grading logic, so it must be the release build of the
/// checkout `verify_clean_source` proves clean, not an arbitrary executable.
fn validate_release_scorer(corpus: &Path, scorer: &Path) -> Result<(), String> {
    let expected_scorer = corpus.join("target/release/quire-corpus");
    let actual =
        fs::canonicalize(scorer).map_err(|error| format!("{}: {error}", scorer.display()))?;
    let expected = fs::canonicalize(&expected_scorer)
        .map_err(|error| format!("{}: {error}", expected_scorer.display()))?;
    if actual != expected {
        return Err(format!(
            "--scorer must be the corpus release binary {}",
            expected.display()
        ));
    }
    Ok(())
}

fn validate_release_producer(repo: &Path, producer: &Path) -> Result<(), String> {
    let expected_producer = repo.join("target/release/measure_graph_quality");
    let actual =
        fs::canonicalize(producer).map_err(|error| format!("{}: {error}", producer.display()))?;
    let expected = fs::canonicalize(&expected_producer)
        .map_err(|error| format!("{}: {error}", expected_producer.display()))?;
    if actual != expected {
        return Err(format!(
            "measurement producer must be the release binary {}",
            expected.display()
        ));
    }
    Ok(())
}

struct Args {
    repo_root: PathBuf,
    corpus: PathBuf,
    extractor: PathBuf,
    quire: PathBuf,
    scorer: PathBuf,
    output_dir: PathBuf,
    timestamp: String,
    node_version: String,
    rust_version: String,
    source_remote: String,
    corpus_remote: String,
}

impl Args {
    fn parse(args: Vec<String>) -> Result<Self, String> {
        let mut values = BTreeMap::<String, Vec<String>>::new();
        let mut iter = args.into_iter();
        while let Some(flag) = iter.next() {
            if !flag.starts_with("--") {
                return Err(format!("unexpected argument {flag}\n{}", usage()));
            }
            let value = iter
                .next()
                .ok_or_else(|| format!("{flag} requires a value"))?;
            if !matches!(
                flag.as_str(),
                "--repo-root"
                    | "--corpus"
                    | "--extractor"
                    | "--quire"
                    | "--scorer"
                    | "--output-dir"
                    | "--timestamp"
                    | "--node-version"
                    | "--rust-version"
                    | "--source-remote"
                    | "--corpus-remote"
            ) {
                return Err(format!("unknown option {flag}"));
            }
            if values.contains_key(&flag) {
                return Err(format!("duplicate option {flag}"));
            }
            values.entry(flag).or_default().push(value);
        }
        let one = |flag: &str| -> Result<String, String> {
            values
                .get(flag)
                .and_then(|v| v.last())
                .cloned()
                .ok_or_else(|| format!("missing {flag}"))
        };
        Ok(Self {
            repo_root: PathBuf::from(one("--repo-root")?),
            corpus: PathBuf::from(one("--corpus")?),
            extractor: PathBuf::from(one("--extractor")?),
            quire: PathBuf::from(one("--quire")?),
            scorer: PathBuf::from(one("--scorer")?),
            output_dir: PathBuf::from(one("--output-dir")?),
            timestamp: one("--timestamp")?,
            node_version: one("--node-version")?,
            rust_version: one("--rust-version")?,
            source_remote: one("--source-remote")?,
            corpus_remote: one("--corpus-remote")?,
        })
    }
}

fn usage() -> &'static str {
    "usage: measure_graph_quality --repo-root DIR --corpus DIR --extractor FILE --quire FILE --scorer FILE --output-dir DIR --timestamp RFC3339 --node-version VERSION --rust-version VERSION --source-remote URL --corpus-remote URL"
}

#[cfg(test)]
mod tests {
    use super::*;
    use ix_trace_rs::trace;

    fn valid_args() -> Vec<String> {
        [
            ("--repo-root", "."),
            ("--corpus", "../quire-corpus"),
            ("--extractor", "target/release/extract_tree"),
            ("--quire", "quire"),
            ("--scorer", "quire-corpus"),
            ("--output-dir", "target/measurement"),
            ("--timestamp", "2026-08-31T00:00:00Z"),
            ("--node-version", "24.15.0"),
            ("--rust-version", "1.95.0"),
            ("--source-remote", "local-source"),
            ("--corpus-remote", "local-corpus"),
        ]
        .into_iter()
        .flat_map(|(flag, value)| [flag.to_string(), value.to_string()])
        .collect()
    }

    fn without_flag(args: &[String], missing: &str) -> Vec<String> {
        let (pairs, _) = args.as_chunks::<2>();
        pairs
            .iter()
            .filter(|pair| pair[0] != missing)
            .flat_map(|pair| pair.iter().cloned())
            .collect()
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .expect("git starts");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn commit_repo(root: &Path) -> String {
        git(root, &["init", "-q"]);
        git(
            root,
            &["config", "user.email", "measurement@example.invalid"],
        );
        git(root, &["config", "user.name", "Measurement Test"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "fixture"]);
        git(root, &["rev-parse", "HEAD"])
    }

    fn non_measured_args(repo: &Path, corpus: &Path, output: &Path) -> Vec<String> {
        let replacements = [
            ("--repo-root", repo.display().to_string()),
            ("--corpus", corpus.display().to_string()),
            (
                "--extractor",
                repo.join("target/release/extract_tree")
                    .display()
                    .to_string(),
            ),
            ("--quire", "/usr/bin/true".into()),
            (
                "--scorer",
                corpus
                    .join("target/release/quire-corpus")
                    .display()
                    .to_string(),
            ),
            ("--output-dir", output.display().to_string()),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();
        let mut args = valid_args();
        let (pairs, _) = args.as_chunks_mut::<2>();
        for pair in pairs {
            if let Some(value) = replacements.get(pair[0].as_str()) {
                pair[1] = value.clone();
            }
        }
        args
    }

    fn make_source_repo(root: &Path) {
        fs::create_dir_all(root.join("spec/assurance")).unwrap();
        fs::create_dir_all(root.join("target/release")).unwrap();
        fs::write(root.join("Cargo.lock"), include_str!("../../Cargo.lock")).unwrap();
        fs::write(
            root.join("spec/assurance/MP-001-graph-quality-observation.md"),
            include_str!("../../spec/assurance/MP-001-graph-quality-observation.md"),
        )
        .unwrap();
        fs::write(root.join("target/release/extract_tree"), b"release").unwrap();
        fs::write(
            root.join("target/release/measure_graph_quality"),
            b"release producer",
        )
        .unwrap();
        commit_repo(root);
    }

    fn scorer_report(edge_false_positives: u64) -> Value {
        json!({
            "schema_version": 1,
            "scored_cases": 1,
            "confusion": {
                "total": {"total": {"tp": 8, "fp": edge_false_positives + 1, "fn": 2}},
                "language": {"rust": {"tp": 8, "fp": edge_false_positives + 1, "fn": 2}},
                "object_type": {"code_function": {"tp": 4, "fp": 1, "fn": 1}},
                "relation": {"calls": {"tp": 3, "fp": edge_false_positives, "fn": 1}},
                "tier": {"receiver-typed": {"tp": 3, "fp": edge_false_positives, "fn": 1}},
                "axis_kind": {
                    "edge": {"tp": 3, "fp": edge_false_positives, "fn": 1},
                    "node": {"tp": 5, "fp": 1, "fn": 1}
                }
            },
            "cases": {
                "relations/ambiguous/rust": {
                    "census": {"ambiguous_call_sites": {"reported": 1, "expected": 1}}
                }
            }
        })
    }

    /// Install `script` as the corpus's release scorer; `target/` is ignored so
    /// the checkout stays clean.
    fn write_scorer(root: &Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let scorer = root.join("target/release/quire-corpus");
        fs::create_dir_all(scorer.parent().unwrap()).unwrap();
        fs::write(root.join(".gitignore"), "target/\n").unwrap();
        fs::write(&scorer, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&scorer, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn make_measured_corpus(root: &Path, report: &Value, scorer_exit: i32) {
        fs::create_dir_all(root.join("fixtures/relations/ambiguous/rust/input")).unwrap();
        fs::write(
            root.join("fixtures/relations/ambiguous/rust/input/lib.rs"),
            b"fn measured() {}\n",
        )
        .unwrap();
        let payload = serde_json::to_string(report).unwrap();
        assert!(!payload.contains('\''));
        write_scorer(
            root,
            &format!("printf '%s\\n' '{payload}'\nexit {scorer_exit}\n"),
        );
        commit_repo(root);
    }

    // missing inputs name the exact input and emit nothing.
    #[trace("TC-123", "FR-012-AC-6")]
    #[test]
    fn parser_names_every_missing_identity_before_any_output_exists() {
        let args = valid_args();
        for missing in [
            "--timestamp",
            "--node-version",
            "--rust-version",
            "--source-remote",
            "--corpus-remote",
        ] {
            let error = Args::parse(without_flag(&args, missing)).err().unwrap();
            assert!(error.contains(missing), "{missing}: {error}");
        }

        assert!(
            run(Vec::new()).is_err(),
            "failed runs produce no stdout payload"
        );
    }

    // the scorer is the corpus checkout's release build.
    #[trace("TC-195", "FR-012-AC-11")]
    #[test]
    fn scorer_must_be_the_corpus_release_binary() {
        let scratch =
            std::env::temp_dir().join(format!("quire-code-scorer-{}", std::process::id()));
        fs::create_dir_all(&scratch).unwrap();
        write_scorer(&scratch, "exit 0\n");
        let release = scratch.join("target/release/quire-corpus");
        validate_release_scorer(&scratch, &release).unwrap();
        let other = scratch.join("other-scorer");
        fs::copy(&release, &other).unwrap();
        let error = validate_release_scorer(&scratch, &other).unwrap_err();
        assert!(error.contains("--scorer must be the corpus release binary"));
        fs::remove_dir_all(scratch).unwrap();
    }

    // structural Quire validity cannot mask semantic drift.
    #[trace("TC-125", "FR-012-AC-8")]
    #[test]
    fn measurement_plan_must_remain_active_and_match_the_governed_decision() {
        let good = include_str!("../../spec/assurance/MP-001-graph-quality-observation.md");
        validate_plan_semantics(good).unwrap();
        for (from, to) in [
            ("status: active", "status: retired"),
            ("metric: graph_quality", "metric: other"),
            (
                "definition_version: quire-code.graph-quality-v3",
                "definition_version: drifted",
            ),
            ("direction: zero", "direction: higher"),
            ("estimator: count", "estimator: proportion"),
            ("comparator: eq", "comparator: ge"),
            ("threshold: 0", "threshold: 1"),
        ] {
            let bad = good.replace(from, to);
            assert!(validate_plan_semantics(&bad).is_err(), "accepted {to}");
        }
    }

    // all three absence states emit evidence but no
    // measured result and map to a non-zero main-process decision.
    #[trace("TC-122", "FR-012-AC-5")]
    #[test]
    fn binary_pipeline_emits_each_non_measured_state_without_results() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let scratch = std::env::temp_dir().join(format!(
            "quire-code-non-measured-{}-{unique}",
            std::process::id()
        ));
        let repo = scratch.join("source");
        fs::create_dir_all(&repo).unwrap();
        make_source_repo(&repo);

        for (state, relative, bytes) in [
            ("empty", ".keep", b"".as_slice()),
            ("unsupported", "case/input/readme.txt", b"text".as_slice()),
            ("unreadable", "case/input/broken.rs", &[0xff, 0xfe][..]),
        ] {
            let corpus = scratch.join(format!("corpus-{state}"));
            let fixture = corpus.join("fixtures").join(relative);
            fs::create_dir_all(fixture.parent().unwrap()).unwrap();
            fs::write(&fixture, bytes).unwrap();
            write_scorer(&corpus, "exit 0\n");
            commit_repo(&corpus);
            let result = run_with_producer(
                non_measured_args(&repo, &corpus, &scratch.join(format!("out-{state}"))),
                &repo.join("target/release/measure_graph_quality"),
            )
            .unwrap();
            assert!(!result.decision_passed, "{state} must exit non-zero");
            let collection: Value = serde_json::from_slice(&result.stdout).unwrap();
            let observation = &collection["rawEvidence"]["graphQualityObservation"];
            assert_eq!(observation["population"]["state"], state);
            assert!(observation.get("results").is_none());
        }

        fs::remove_dir_all(scratch).unwrap();
    }

    // child-process status, recall, and
    // non-edge findings do not control the decision; a heuristic-edge FP does.
    #[trace("TC-120", "TC-121", "FR-012-AC-3", "FR-012-AC-4")]
    #[test]
    fn binary_pipeline_gates_only_on_false_positive_heuristic_edges() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let scratch = std::env::temp_dir().join(format!(
            "quire-code-precision-gate-{}-{unique}",
            std::process::id()
        ));
        let repo = scratch.join("source");
        fs::create_dir_all(&repo).unwrap();
        make_source_repo(&repo);

        for (name, edge_fp, scorer_exit, expected) in
            [("recall-only", 0, 1, true), ("wrong-edge", 1, 0, false)]
        {
            let corpus = scratch.join(format!("corpus-{name}"));
            make_measured_corpus(&corpus, &scorer_report(edge_fp), scorer_exit);
            let args = non_measured_args(&repo, &corpus, &scratch.join(format!("out-{name}")));
            let result =
                run_with_producer(args, &repo.join("target/release/measure_graph_quality"))
                    .unwrap();
            assert_eq!(result.decision_passed, expected, "{name}");
            let collection: Value = serde_json::from_slice(&result.stdout).unwrap();
            let observations = collection["observations"].as_array().unwrap();
            assert_eq!(observations.len(), 1, "{name}");
            assert_eq!(observations[0]["value"], edge_fp, "{name}");
            assert_eq!(
                observations[0].pointer("/population/matched"),
                Some(&json!(edge_fp)),
                "{name}"
            );
            assert_eq!(
                collection["rawEvidence"]["scorerReport"]["confusion"]["axis_kind"]["edge"]["fp"],
                edge_fp
            );
        }

        fs::remove_dir_all(scratch).unwrap();
    }
}
