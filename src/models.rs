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

macro_rules! impl_display {
    ($($ty:ty),+) => {
        $(impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        })+
    };
}

impl_display!(SourceId, AxisId, TagId, RuleId);

/// 入力の統一スキーマ(§3.1)。全ソースのアダプタはこの形に変換する。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawJob {
    /// 入力ソースの識別子。
    pub source_id: SourceId,
    /// ソース内での求人 ID。
    pub external_id: String,
    /// 取得日時。
    pub fetched_at: DateTime<Utc>,
    /// タイトル。
    pub title: String,
    /// 職種欄(構造化されていれば)。
    pub job_field: Option<String>,
    /// 施設欄(構造化されていれば)。
    pub facility_field: Option<String>,
    /// 給与欄(構造化されていれば)。
    pub salary_field: Option<String>,
    /// 所在地・アクセス欄(構造化されていれば)。
    pub location_field: Option<String>,
    /// 本文フリーテキスト。
    pub body: String,
    /// 元データ全体(監査用)。
    pub raw_payload: serde_json::Value,
}

/// [`Attribution`] がどの入力欄に由来するか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FieldKind {
    /// [`RawJob::title`]。
    Title,
    /// [`RawJob::job_field`]。
    JobField,
    /// [`RawJob::facility_field`]。
    FacilityField,
    /// [`RawJob::body`]。
    Body,
    /// 構造化値(rule 型タグ、§4.3)。テキスト照合の対象ではなく、
    /// 呼び出し側が渡すファクトから rule 式で付与された出自を表す。
    Facts,
}

impl FieldKind {
    /// 全 variant(照合対象の走査順)。variant を追加したら、ここと
    /// [`crate::pipeline`] の欄マッピング(網羅 `match` でコンパイル時に強制される)を
    /// 併せて更新すること。`Facts` はテキスト欄ではないため照合走査ではスキップされる。
    pub const ALL: [Self; 5] = [
        Self::Title,
        Self::JobField,
        Self::FacilityField,
        Self::Body,
        Self::Facts,
    ];
}

/// 出自ログ(§3.2)。1 付与につき 1 個以上。
///
/// `span` は正規化後テキスト内のバイト位置。正規化は決定的なため、
/// [`crate::normalize::NormalizeChain`] を再適用し
/// [`crate::normalize::OffsetMap`] を使えば元テキスト位置へ逆引きできる(§5.2)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attribution {
    /// どの入力欄から付与されたか。
    pub field: FieldKind,
    /// 正規化後テキスト内のバイト位置(半開区間)。
    /// rule 型タグ由来([`FieldKind::Facts`])の出自ではテキスト位置が存在しないため `(0, 0)`。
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
    }

    #[test]
    fn newtype_serializes_transparently() {
        #[allow(clippy::unwrap_used)]
        let json = serde_json::to_string(&AxisId("occupation".to_string())).unwrap();
        assert_eq!(json, "\"occupation\"");
    }
}
