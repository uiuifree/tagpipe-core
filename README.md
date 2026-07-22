# tagpipe-core

[![crates.io](https://img.shields.io/crates/v/tagpipe-core.svg)](https://crates.io/crates/tagpipe-core)
[![docs.rs](https://img.shields.io/docsrs/tagpipe-core)](https://docs.rs/tagpipe-core)
[![CI](https://github.com/uiuifree/tagpipe-core/actions/workflows/ci.yaml/badge.svg)](https://github.com/uiuifree/tagpipe-core/actions/workflows/ci.yaml)
[![license: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#msrv--license)

**Dictionary-based, explainable / auditable tagging & attribute-extraction pipeline engine, written in Rust.**

tagpipe-core deterministically assigns master-normalized tags (occupations, facility types,
appeal points, …) to noisy multi-source text records — job listings, product feeds, CSV dumps —
and records **complete provenance for every single assignment**.

日本語の README は [README.ja.md](README.ja.md) を参照してください。

> **Positioning**: this is *not* another probabilistic NER / NLP library — it is the opposite.
> The core is deterministic dictionary matching. Every assignment carries a rule ID, so a single
> misfiring synonym can be disabled and **all affected records reprocessed mechanically**.

## Why tagpipe-core?

- **Precision-first, fail-closed** — designed for workloads where a false positive costs far
  more than a missed tag. No threshold, no match, no guess → no assignment.
- **Full provenance (`Attribution`)** — every tag records *which field, which byte span, which
  surface form, which rule, at what confidence*. Audit and debug assignments record by record.
- **Deterministic & reprocessable** — `pipeline_version` = your code version + an FNV-1a hash
  of the whole dictionary. When a dictionary changes, stale records are identified mechanically.
- **Industry-agnostic core** — occupations, facility types, etc. are just instances of an
  *axis* declared in YAML. Even the set of matched record fields (IDs + base confidences) is
  declared by the caller (`fields.yaml`) — the core knows nothing about "title" or "body".
  No domain vocabulary appears in the API: grow dictionaries without touching code.
- **Japanese-text ready** — fixed normalization chain: per-character NFKC (full/half-width
  unification, half-width kana voiced-mark composition), zero-width/format character removal
  (ZWSP, BOM, soft hyphen, …), whitespace folding, and a spelling-variant replacement table
  (rules pre-normalized, applied to a fixpoint). An offset map converts normalized spans back
  to original text positions, so provenance survives normalization.
- **Fast by construction** — all patterns of all axes are compiled into a single
  [daachorse](https://crates.io/crates/daachorse) (double-array Aho-Corasick) automaton;
  overlap resolution is leftmost-longest *per axis*, so axes never shadow each other.

## Pipeline

```text
RawJob (unified input schema)
   │
   ▼
Normalize ── NFKC → format-char removal → whitespace folding → replacement table (+ offset map)
   │
   ▼
Extract ──── single Aho-Corasick automaton, per-axis leftmost-longest
   │
   ▼
Score ────── base confidence per field (caller-declared via fields.yaml)
   │         context filters (reject / ×0.3 within ±N chars) → selection per axis:
   │         top_n (exclusive) | threshold (take all),
   │         optional priority_field / match_fields restrictions
   ▼
ExtractedJob ── assignments + Attribution log + pipeline_version → JSONL
```

## Quick start

```toml
[dependencies]
tagpipe-core = "0.1"
```

```rust
use tagpipe_core::dictionaries::{self, DictionarySet};
use tagpipe_core::models::{AxisId, FieldId, RawJob, SourceId};
use tagpipe_core::pipeline::{Pipeline, PipelineConfig};

let axes = dictionaries::parse_axes(r"
axes:
  - id: role
    selection: top_n
    max_count: 2
    min_confidence: 0.7
", "axes.yaml")?;

let tags = dictionaries::parse_tags(r"
- id: engineer
  label: エンジニア
  synonyms:
    - {surface: エンジニア, id: r_001}
    - {surface: 技師, id: r_002}
", "roles.yaml")?;

// The set of matched fields (IDs + base confidences) is declared by the caller —
// the core knows nothing about "title" or "body".
let fields = dictionaries::parse_fields(r"
fields:
  - {id: title, base_confidence: 0.9}
  - {id: body, base_confidence: 0.6}
", "fields.yaml")?;

let dicts = DictionarySet::new(axes, vec![(AxisId("role".into()), tags)])?;
let pipeline = Pipeline::new(&PipelineConfig {
    dictionaries: &dicts,
    fields: &fields,
    replacement_rules: &[], // spelling-variant replacement table
    context_filters: &[],   // context filters
    rule_tags: &[],         // rule tags over structured facts
    // Pass a deploy-identifying version (e.g. your app's git commit hash) — it should also
    // reflect dependency updates (Cargo.lock), since normalization behavior depends on them.
    code_version: "git-0123abcd",
})?;

let job = RawJob {
    source_id: SourceId("csv:example".into()),
    external_id: "J001".into(),
    fetched_at: chrono::Utc::now(),
    fields: std::collections::BTreeMap::from([
        // half-width kana is normalized before matching
        (FieldId("title".into()), "ｴﾝｼﾞﾆｱ募集".to_string()),
    ]),
    raw_payload: serde_json::Value::Null,
};

let extracted = pipeline.process(job);
let assignment = &extracted.assignments[0];
assert_eq!(assignment.tag.0, "engineer");
assert_eq!(assignment.attributions[0].field.0, "title"); // full provenance
assert_eq!(assignment.attributions[0].rule_id.0, "r_001");
```

More runnable examples live in the [API docs](https://docs.rs/tagpipe-core) — every module
carries a tested doctest.

## Dictionaries are declarative YAML

Operators grow dictionaries without code changes. Every synonym has a unique ID; disable one
entry (`enabled: false`) and reprocess to retract its assignments everywhere.

```yaml
# axes.yaml — the core knows nothing about "occupations"; it is just an axis ID
axes:
  - id: occupation
    selection: top_n      # exclusive top-N selection (multi-assignment allowed via max_count)
    max_count: 2
    min_confidence: 0.7
  - id: facility_type
    selection: threshold  # take everything at or above the threshold
    min_confidence: 0.7
    # when the declared "facility" field has a hit, candidates without a hit in it are
    # dropped before selection (rule-tag candidates are exempt); falls back to all
    # candidates when the field has no hit
    priority_field: facility
  - id: employment
    selection: threshold
    min_confidence: 0.7
    match_fields: [employment]  # this axis only matches the listed fields
```

```yaml
# fields.yaml — the caller declares which record fields are matched and at what base
# confidence; undeclared fields are never scanned
fields:
  - {id: title, base_confidence: 0.9, collect_unmatched: true}
  - {id: facility, base_confidence: 1.0}
  - {id: employment, base_confidence: 1.0}
  - {id: body, base_confidence: 0.6}
```

```yaml
# occupations.yaml
- id: care_manager
  label: ケアマネジャー
  synonyms:
    - {surface: ケアマネジャー, id: syn_010}
    - {surface: ケアマネ,       id: syn_012}
    - {surface: 介護支援専門員, id: syn_013}
```

Dictionaries can also be built directly in Rust (`DictionarySet::new`) — the YAML loader is an
optional utility, not a requirement.

## Guarantees & validation

- Dictionary semantics are validated at load time: duplicate IDs, duplicate surfaces within an
  axis (including *post-normalization* collisions), out-of-range confidences, malformed
  selection policies — all rejected before anything runs.
- Field declarations and axis cross-references (`priority_field`, `match_fields`) are validated
  at pipeline construction: empty/duplicate/reserved field IDs and references to undeclared
  fields fail `Pipeline::new`.
- Offset maps are property-tested (proptest): normalized spans never break UTF-8 character
  boundaries and always map back into the original text.
- Golden tests (insta) pin the full JSONL output; dictionary changes surface as reviewable
  snapshot diffs.
- CI enforces: `rustfmt`, `clippy -D warnings` (pedantic), `cargo doc` (rustdoc lints),
  `cargo-machete` (no unused deps),
  `cargo llvm-cov --fail-under-functions 100 --fail-uncovered-lines 1` (100% function
  coverage; the 1-line budget is a known LLVM merge artifact), plus a dedicated build & test
  job on the declared MSRV (Rust 1.88).

## Context filters & explain

- **Context filters**: reject or demote (×0.3) a hit when negation / "under preparation" /
  nearby-facility / qualification-welcome phrases appear within N characters of the match —
  declared in YAML (`context_filters.yaml`), applied per axis.
- **`Pipeline::explain`**: returns every hit (including rejected ones) with its rule ID,
  matched surface, context snippet, filter events, and final verdict
  (assigned / rejected-by-filter / priority-filtered / field-filtered / below-threshold /
  not-selected) — built for auditing dictionary migrations record by record.

## Rule tags, unmatched queue & reprocess

- **Rule tags**: declarative numeric conditions (`walk_minutes_from_station <= 10`) evaluated
  against caller-supplied structured facts — no fact, no tag (no guessing). Comparison +
  arithmetic only; expressions are syntax-checked at load time.
- **Unmatched queue**: axes with `collect_unmatched` gather unknown candidate expressions
  from the fields declared with `collect_unmatched: true` (suffix heuristics until Sudachi
  lands); `queue::aggregate_unmatched` + `write_unmatched_report` produce the review CSV.
- **Reprocess**: `queue::reprocess` re-runs only records whose persisted `pipeline_version`
  differs from the current pipeline.

## Roadmap

- Optional verification stage (`Verifier` trait): local ONNX classifier → LLM escalation
- Morphological normalized-form matching (Sudachi) as step 4 of the normalization chain

## MSRV & license

Rust 1.88+ (edition 2024).

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
