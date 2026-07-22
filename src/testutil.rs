//! テスト共通のビルダー群(`cfg(test)` 専用、本体コードからは参照しない)。
#![allow(clippy::unwrap_used)]

use crate::dictionaries::{AxisConfig, FieldConfig, SelectionPolicy, Synonym, TagDef};
use crate::models::{AxisId, FieldId, RawJob, RuleId, SourceId, TagId};
use crate::normalize::NormalizeChain;
use std::collections::BTreeMap;

/// 置換テーブルなしの正規化チェーン。
pub(crate) fn chain() -> NormalizeChain {
    NormalizeChain::new(&[]).unwrap()
}

/// 軸定義を組み立てる。
pub(crate) fn axis(
    id: &str,
    selection: SelectionPolicy,
    min_confidence: Option<f64>,
) -> AxisConfig {
    AxisConfig {
        id: AxisId(id.to_string()),
        selection,
        min_confidence,
        collect_unmatched: false,
        unmatched_suffixes: Vec::new(),
        priority_field: None,
        match_fields: Vec::new(),
    }
}

/// 有効な同義語エントリを組み立てる。
pub(crate) fn synonym(surface: &str, id: &str) -> Synonym {
    Synonym {
        surface: surface.to_string(),
        id: RuleId(id.to_string()),
        enabled: true,
    }
}

/// 有効なタグ定義を組み立てる。
pub(crate) fn tag(id: &str, label: &str, synonyms: Vec<Synonym>) -> TagDef {
    TagDef {
        id: TagId(id.to_string()),
        label: label.to_string(),
        synonyms,
        enabled: true,
        min_confidence: None,
    }
}

/// 固定日時の入力レコードを組み立てる(欄マップのキーは
/// [`field_configs`] の宣言と対応。`None` の欄はキー自体を入れない)。
pub(crate) fn raw_job(
    title: &str,
    job_field: Option<&str>,
    facility_field: Option<&str>,
    body: &str,
) -> RawJob {
    let mut fields = BTreeMap::new();
    fields.insert(FieldId("title".to_string()), title.to_string());
    if let Some(job_field) = job_field {
        fields.insert(FieldId("job".to_string()), job_field.to_string());
    }
    if let Some(facility_field) = facility_field {
        fields.insert(FieldId("facility".to_string()), facility_field.to_string());
    }
    fields.insert(FieldId("body".to_string()), body.to_string());
    RawJob {
        source_id: SourceId("test:fixture".to_string()),
        external_id: "J001".to_string(),
        fetched_at: chrono::DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z")
            .unwrap()
            .to_utc(),
        fields,
        raw_payload: serde_json::json!({"origin": "testutil"}),
    }
}

/// テスト標準のフィールド宣言(§5.4 の基礎点)。統合テストの fixture
/// (tests/fixtures/dictionaries/fields.yaml)を単一の情報源として読み、
/// 単体テストと統合テストのフィールド設定が乖離しないようにする。
pub(crate) fn field_configs() -> Vec<FieldConfig> {
    crate::dictionaries::parse_fields(
        include_str!("../tests/fixtures/dictionaries/fields.yaml"),
        "fields.yaml",
    )
    .unwrap()
}
