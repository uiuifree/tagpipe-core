//! 監査・検証(§5.8 の一部)。
//!
//! [`ExplainReport`] は「どのルールが・どの文章のどこに一致し・どう判定されたか」を
//! 全ヒット(棄却されたものを含む)について可視化する。辞書の移行検証・誤爆調査で、
//! コーパスを [`crate::pipeline::Pipeline::explain`] に流して JSONL 等でレビューする用途。
//!
//! 付与済みタグの出自は [`crate::models::Attribution`] にも常に残るが、
//! そちらには「付与されなかったヒット」(フィルタ棄却・閾値未達・`top_n` 落ち)は
//! 現れない。explain はその全量を返す。

use crate::dictionaries::FilterAction;
use crate::models::{Assignment, AxisId, FieldId, RuleId, TagId};
use serde::{Deserialize, Serialize};

/// ヒット近傍スニペットの前後文字数。
pub const EXPLAIN_CONTEXT_CHARS: usize = 30;

/// 1 レコード分の説明レポート。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainReport {
    /// 確定した付与([`crate::pipeline::Pipeline::process`] と同一の結果)。
    pub assignments: Vec<Assignment>,
    /// 入力欄ごとの全ヒットの判定内訳。
    pub fields: Vec<FieldExplain>,
    /// rule 型タグの評価内訳(発火しなかったものを含む)。
    pub rules: Vec<RuleExplain>,
    /// 未マッチ候補表現(`collect_unmatched` 軸、§5.4)。
    pub unmatched: Vec<String>,
    /// 辞書・コードのバージョン。
    pub pipeline_version: String,
}

/// rule 型タグ 1 件の評価内訳。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleExplain {
    /// 軸 ID。
    pub axis: AxisId,
    /// タグ ID。
    pub tag: TagId,
    /// 出自ルール ID(`rule:{tag_id}`)。
    pub rule_id: RuleId,
    /// 条件式(元の文字列)。
    pub rule: String,
    /// ファクト値を代入した式(例: `walk_minutes_from_station(8) <= 10`)。
    pub evaluated: String,
    /// 最終判定。
    pub outcome: RuleOutcome,
}

/// rule 型タグの最終判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOutcome {
    /// 条件が成立し、タグとして付与された。
    Assigned,
    /// 条件は成立したが `top_n` の排他選抜で落ちた。
    NotSelected,
    /// 条件は成立したが閾値構成の不備で選抜されなかった(fail-closed)。
    BelowThreshold,
    /// 条件が成立しなかった(式が false)。
    NotSatisfied,
    /// 判定不能(ファクト不足・非有限値)。付与しない(§5.3 推測禁止)。
    Unevaluable,
}

/// 1 入力欄分の説明。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldExplain {
    /// 対象の入力欄。
    pub field: FieldId,
    /// 正規化後テキスト(span はこのテキスト内のバイト位置)。
    pub normalized_text: String,
    /// この欄で見つかった全ヒット(棄却分を含む)。
    pub hits: Vec<HitExplain>,
}

/// 辞書ヒット 1 件の判定内訳。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HitExplain {
    /// 軸 ID。
    pub axis: AxisId,
    /// タグ ID。
    pub tag: TagId,
    /// 一致した同義語エントリの ID。
    pub rule_id: RuleId,
    /// 正規化後テキスト内のバイト位置。
    pub span: (usize, usize),
    /// 一致した表現(正規化後)。
    pub matched_surface: String,
    /// ヒット前後 [`EXPLAIN_CONTEXT_CHARS`] 文字の文脈スニペット。
    pub context_snippet: String,
    /// 欄別の基礎点(§5.4)。
    pub base_confidence: f64,
    /// 発火した文脈フィルタ(§4.4)。
    pub filter_events: Vec<FilterEventExplain>,
    /// フィルタ適用後の信頼度。reject されたヒットは `None`。
    pub final_confidence: Option<f64>,
    /// 最終判定。
    pub outcome: HitOutcome,
}

/// 文脈フィルタ発火の記録。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterEventExplain {
    /// フィルタの ID。
    pub filter_id: RuleId,
    /// フィルタの動作。
    pub action: FilterAction,
    /// 近傍で一致したパターン(正規化後)。
    pub matched_pattern: String,
    /// パターンの一致位置(正規化後テキスト内のバイト位置)。
    pub span: (usize, usize),
}

/// ヒットの最終判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitOutcome {
    /// タグとして付与された(このヒットの属するタグが選抜された)。
    Assigned,
    /// 文脈フィルタの reject で棄却された。
    RejectedByFilter,
    /// 軸の優先フィールド(`priority_field`)由来の出自を持つ候補が他に存在したため、
    /// 閾値判定の前に選抜対象から除外された。
    PriorityFiltered,
    /// 軸の照合対象限定(`match_fields`)により、この欄のヒットは候補にならない。
    FieldFiltered,
    /// 信頼度が閾値に届かなかった。
    BelowThreshold,
    /// 閾値は満たしたが `top_n` の排他選抜で落ちた。
    NotSelected,
}
