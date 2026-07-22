//! パイプラインの入出力データモデル(§3)。
//!
//! ID 類はすべて newtype で型レベルに区別し、取り違えをコンパイルエラーにする。
//! core は業界概念を持たず、職種・施設形態などはすべて「軸([`AxisId`])」の実例である(§11)。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// 入力ソースの識別子(例: `"site:example-site"`, `"csv:agent-a"`)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceId(pub String);

/// 軸の識別子(例: `"occupation"`)。core は軸 ID しか知らない(§11)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AxisId(pub String);

/// タグ(軸内のマスター項目)の識別子。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TagId(pub String);

/// 付与根拠となったルールの識別子(同義語エントリ ID 等)。
/// 誤爆発覚時はこの ID 単位で無効化 → 再処理する(§4.1)。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RuleId(pub String);

/// 入力欄の識別子。欄の集合と意味は呼び出し側が宣言し、core は欄を知らない。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FieldId(pub String);

/// rule 型タグの出自専用の予約フィールド ID(§4.3)。テキスト照合の対象ではなく、
/// 呼び出し側が渡すファクトから rule 式で付与された出自を表す。
/// [`crate::dictionaries::FieldConfig`] の照合欄としては宣言できない。
pub const FIELD_FACTS: &str = "facts";

macro_rules! impl_display {
    ($($ty:ty),+) => {
        $(impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        })+
    };
}

impl_display!(SourceId, AxisId, TagId, RuleId, FieldId);

/// 入力の統一スキーマ(§3.1)。全ソースのアダプタはこの形に変換する。
///
/// 欄の集合は固定せず、呼び出し側が [`FieldId`] で自由に宣言する。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawJob {
    /// 入力ソースの識別子。
    pub source_id: SourceId,
    /// ソース内での求人 ID。
    pub external_id: String,
    /// 取得日時。
    pub fetched_at: DateTime<Utc>,
    /// 入力欄(欄 ID → テキスト)。照合されるのは
    /// [`crate::dictionaries::FieldConfig`] で宣言された欄のみ。
    /// 宣言外の欄は照合されず出自([`Attribution`])にも現れない
    /// (監査用に入力レコードの一部としてそのまま保持されるのみ)。
    pub fields: std::collections::BTreeMap<FieldId, String>,
    /// 元データ全体(監査用)。
    pub raw_payload: serde_json::Value,
}

/// 出自ログ(§3.2)。1 付与につき 1 個以上。
///
/// `span` は正規化後テキスト内のバイト位置。正規化は決定的なため、
/// [`crate::normalize::NormalizeChain`] を再適用し
/// [`crate::normalize::OffsetMap`] を使えば元テキスト位置へ逆引きできる(§5.2)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attribution {
    /// どの入力欄から付与されたか。rule 型タグ由来の出自は予約 ID [`FIELD_FACTS`]。
    pub field: FieldId,
    /// 正規化後テキスト内のバイト位置(半開区間)。
    /// rule 型タグ由来([`FIELD_FACTS`])の出自ではテキスト位置が存在しないため `(0, 0)`。
    pub span: (usize, usize),
    /// 実際にヒットした表現(正規化後)。
    pub matched_surface: String,
    /// 付与根拠となったルール ID(同義語エントリ ID 等)。
    pub rule_id: RuleId,
    /// この出自単体の信頼度。非有限値(NaN / ∞)は選抜段で棄却される(fail-closed)。
    /// 文脈フィルタ(§4.4)の penalize が適用された場合は係数減点後の値。
    pub confidence: f64,
    /// この出自に penalize を適用した文脈フィルタの ID(§4.4)。
    /// reject されたヒットは出自自体が残らない(explain でのみ確認できる)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_filters: Vec<RuleId>,
}

/// 軸 × タグ × 出自の 1 付与(§3.2)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    /// 軸 ID。
    pub axis: AxisId,
    /// 付与されたタグ。
    pub tag: TagId,
    /// 出自ログ。空にはならない。
    pub attributions: Vec<Attribution>,
}

/// パイプラインの出力(§3.2)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedJob {
    /// 入力そのもの。
    pub raw: RawJob,
    /// 確定した付与の一覧。
    pub assignments: Vec<Assignment>,
    /// 未知表現(`collect_unmatched: true` の軸のみ収集、人手確認キュー行き)。
    pub unmatched: Vec<String>,
    /// 辞書・コードのバージョン(再処理判定用、§5.6)。
    pub pipeline_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newtype_display_returns_inner_string() {
        assert_eq!(
            SourceId("csv:agent-a".to_string()).to_string(),
            "csv:agent-a"
        );
        assert_eq!(AxisId("occupation".to_string()).to_string(), "occupation");
        assert_eq!(TagId("tag_a".to_string()).to_string(), "tag_a");
        assert_eq!(RuleId("syn_001".to_string()).to_string(), "syn_001");
        assert_eq!(FieldId("title".to_string()).to_string(), "title");
    }

    #[test]
    fn newtype_serializes_transparently() {
        #[allow(clippy::unwrap_used)]
        let json = serde_json::to_string(&AxisId("occupation".to_string())).unwrap();
        assert_eq!(json, "\"occupation\"");
    }
}
