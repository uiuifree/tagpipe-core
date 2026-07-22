//! 辞書 YAML ローダーの統合テスト(実ファイルを読む)。
#![allow(clippy::unwrap_used)]

mod common;

use common::fixture;
use tagpipe_core::dictionaries::{self, SelectionPolicy};
use tagpipe_core::error::DictionaryError;

#[test]
fn load_axes_reads_fixture_file() {
    let axes = dictionaries::load_axes(&fixture("axes.yaml")).unwrap();
    assert_eq!(axes.len(), 2);
    assert_eq!(axes[0].id.0, "role");
    assert_eq!(axes[0].selection, SelectionPolicy::TopN { max_count: 2 });
    assert!(axes[0].collect_unmatched);
    assert_eq!(axes[0].priority_field, None);
    assert_eq!(axes[1].id.0, "venue");
    assert_eq!(axes[1].selection, SelectionPolicy::Threshold);
    assert_eq!(
        axes[1]
            .priority_field
            .as_ref()
            .map(|field| field.0.as_str()),
        Some("facility")
    );
}

#[test]
fn load_fields_reads_fixture_file() {
    let fields = dictionaries::load_fields(&fixture("fields.yaml")).unwrap();
    assert_eq!(fields.len(), 4);
    assert_eq!(fields[0].id.0, "title");
    assert!(fields[0].collect_unmatched);
    // collect_unmatched 省略時は false
    assert!(!fields[3].collect_unmatched);
}

#[test]
fn load_tags_reads_fixture_file() {
    let roles = dictionaries::load_tags(&fixture("roles.yaml")).unwrap();
    assert_eq!(roles.len(), 3);
    assert_eq!(roles[0].id.0, "engineer");
    assert_eq!(roles[0].synonyms.len(), 2);
    // enabled: false の論理削除が読める
    assert!(!roles[2].synonyms[1].enabled);

    let venues = dictionaries::load_tags(&fixture("venues.yaml")).unwrap();
    assert_eq!(venues.len(), 3);
    assert_eq!(venues[2].min_confidence, Some(0.95));
}

#[test]
fn load_context_filters_reads_fixture_file() {
    let filters =
        dictionaries::load_context_filters(&common::fixture("context_filters.yaml")).unwrap();
    assert_eq!(filters.len(), 2);
    assert_eq!(filters[0].id.0, "ctx_negation");
    assert_eq!(filters[1].applies_to.len(), 1);
}

#[test]
fn load_normalize_table_reads_fixture_file() {
    let replacements =
        dictionaries::load_normalize_table(&fixture("normalize_table.yaml")).unwrap();
    assert_eq!(replacements.len(), 1);
    assert_eq!(replacements[0].from, "マネジャ");
    assert_eq!(replacements[0].to, "マネジャー");
}

#[test]
fn missing_file_is_reported_as_io_error_with_path() {
    let path = fixture("no_such_file.yaml");
    let err = dictionaries::load_axes(&path).unwrap_err();
    let DictionaryError::Io { path: reported, .. } = err else {
        panic!("Io エラーになるはず: {err}");
    };
    assert!(reported.contains("no_such_file.yaml"));

    assert!(dictionaries::load_tags(&path).is_err());
    assert!(dictionaries::load_normalize_table(&path).is_err());
    assert!(dictionaries::load_context_filters(&path).is_err());
}

#[test]
fn loaded_dictionaries_assemble_into_a_working_pipeline() {
    let pipeline = common::load_pipeline("loader-test");
    assert!(pipeline.version().starts_with("loader-test+dict-"));
}
