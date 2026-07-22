//! 統合テスト共通のフィクスチャ読み込みヘルパー。
// 各テストバイナリは一部のヘルパーのみ使うため dead_code を許可する
#![allow(dead_code)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use tagpipe_core::dictionaries::{self, DictionarySet};
use tagpipe_core::models::AxisId;
use tagpipe_core::pipeline::{Pipeline, PipelineConfig};

/// フィクスチャ辞書ファイルへのパス。
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dictionaries")
        .join(name)
}

/// フィクスチャ辞書一式からパイプラインを組み立てる。
pub fn load_pipeline(code_version: &str) -> Pipeline {
    let axes = dictionaries::load_axes(&fixture("axes.yaml")).unwrap();
    let roles = dictionaries::load_tags(&fixture("roles.yaml")).unwrap();
    let venues = dictionaries::load_tags(&fixture("venues.yaml")).unwrap();
    let fields = dictionaries::load_fields(&fixture("fields.yaml")).unwrap();
    let replacements =
        dictionaries::load_normalize_table(&fixture("normalize_table.yaml")).unwrap();
    let filters = dictionaries::load_context_filters(&fixture("context_filters.yaml")).unwrap();
    let venue_rules = dictionaries::load_rule_tags(&fixture("venue_rules.yaml")).unwrap();
    let set = DictionarySet::new(
        axes,
        vec![
            (AxisId("role".to_string()), roles),
            (AxisId("venue".to_string()), venues),
        ],
    )
    .unwrap();
    Pipeline::new(&PipelineConfig {
        dictionaries: &set,
        fields: &fields,
        replacement_rules: &replacements,
        context_filters: &filters,
        rule_tags: &[(AxisId("venue".to_string()), venue_rules)],
        code_version,
    })
    .unwrap()
}
