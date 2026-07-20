//! テスト共通のビルダー群(`cfg(test)` 専用、本体コードからは参照しない)。
#![allow(clippy::unwrap_used)]

use crate::dictionaries::{AxisConfig, SelectionPolicy, Synonym, TagDef};
use crate::models::{AxisId, RawJob, RuleId, SourceId, TagId};
use crate::normalize::NormalizeChain;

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

/// 固定日時の入力レコードを組み立てる。
pub(crate) fn raw_job(
    title: &str,
    job_field: Option<&str>,
    facility_field: Option<&str>,
    body: &str,
) -> RawJob {
    RawJob {
        source_id: SourceId("test:fixture".to_string()),
        external_id: "J001".to_string(),
        fetched_at: chrono::DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z")
            .unwrap()
            .to_utc(),
        title: title.to_string(),
        job_field: job_field.map(str::to_string),
        facility_field: facility_field.map(str::to_string),
        salary_field: None,
        location_field: None,
        body: body.to_string(),
        raw_payload: serde_json::json!({"origin": "testutil"}),
    }
}
