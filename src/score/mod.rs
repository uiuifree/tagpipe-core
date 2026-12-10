//! 位置・文脈による信頼度算出と選抜。
//!
//! 信頼度 = 基礎点(ヒットした欄で決まる)× 文脈係数。
//! 欄ごとの基礎点は呼び出し側が [`crate::dictionaries::FieldConfig`] で宣言する
//! (core は欄を知らない)。
//!
//! 選抜は軸定義([`AxisConfig`])の selection ポリシーが駆動する。
//! core は軸 ID しか知らない:
//!
//! - `top_n`: 閾値以上をスコア降順で最大 `max_count` 件。複数付与(1:N)は正当
//! - `threshold`: 閾値以上を全部採用。タグ個別の `min_confidence` があれば優先
//!
//! 精度優先の非対称設計に基づき、検証を通っていない設定(閾値が一切ない等)や
//! 非有限の信頼度(NaN / ∞)では何も付与しない(fail-closed)。

pub mod context;

use crate::dictionaries::{AxisConfig, SelectionPolicy};
use crate::models::{Assignment, Attribution, FIELD_FACTS, FieldId, TagId};

/// 文脈フィルタ penalize の減点係数(信頼度 = 基礎点 × 文脈係数)。
pub const CONTEXT_PENALIZE_FACTOR: f64 = 0.3;

/// 1 軸内の選抜候補。タグ単位に出自を束ねたもの。
#[derive(Debug, Clone)]
pub struct Candidate {
    /// 候補タグ。
    pub tag: TagId,
    /// タグ個別の信頼度下限(`threshold` 軸で軸設定より優先)。
    pub tag_min_confidence: Option<f64>,
    /// 候補の根拠となる出自一覧。
    pub attributions: Vec<Attribution>,
}

impl Candidate {
    /// 候補の信頼度 = 出自の最大信頼度。出自が空なら負の無限大(何にも選抜されない)。
    fn confidence(&self) -> f64 {
        self.attributions
            .iter()
            .map(|a| a.confidence)
            .fold(f64::NEG_INFINITY, f64::max)
    }

    /// 指定フィールド由来の出自を持つか(優先フィールドの判定に使う)。
    fn hits_field(&self, field: &FieldId) -> bool {
        self.attributions
            .iter()
            .any(|attribution| attribution.field == *field)
    }

    /// rule 型タグ(構造化値、[`FIELD_FACTS`])由来の出自を持つか。
    /// テキスト欄の出自を持たないため、優先フィールド制限の対象外と判定する。
    fn hits_facts(&self) -> bool {
        self.attributions
            .iter()
            .any(|attribution| attribution.field.0 == FIELD_FACTS)
    }
}

/// 優先フィールド制限を生き残るか([`select`] と [`priority_excluded`] で共有する判定)。
fn survives_priority(candidate: &Candidate, priority: &FieldId) -> bool {
    candidate.hits_field(priority) || candidate.hits_facts()
}

/// 優先フィールド制限が発動するか(指定欄由来のヒットを持つ候補が 1 つでもあるか)。
fn priority_triggered(candidates: &[Candidate], priority: &FieldId) -> bool {
    candidates
        .iter()
        .any(|candidate| candidate.hits_field(priority))
}

/// 優先フィールド制限で選抜前に除外されるタグの一覧(explain の判定内訳用)。
/// [`select`] の除外判定と同一の意味論。制限が発動しない構成では空を返す。
pub(crate) fn priority_excluded(axis: &AxisConfig, candidates: &[Candidate]) -> Vec<TagId> {
    let Some(priority) = &axis.priority_field else {
        return Vec::new();
    };
    if !priority_triggered(candidates, priority) {
        return Vec::new();
    }
    candidates
        .iter()
        .filter(|candidate| !survives_priority(candidate, priority))
        .map(|candidate| candidate.tag.clone())
        .collect()
}

/// 軸の selection ポリシーに従って候補を選抜し、確定した付与を返す。
///
/// `axis` は [`crate::dictionaries::DictionarySet::new`] の検証を通過している前提
/// (`priority_field` の宣言済みフィールドへの参照は [`crate::pipeline::Pipeline::new`]
/// で検証される。未検証の `priority_field` はヒットし得ず、制限は発動しない)。
/// 検証を通らない構成(必要な閾値の欠落)では安全側に倒し、何も選抜しない。
/// 結果はスコア降順(同点はタグ ID 昇順)で決定的に整列される。
#[must_use]
pub fn select(axis: &AxisConfig, mut candidates: Vec<Candidate>) -> Vec<Assignment> {
    // 優先フィールド: 指定欄由来のヒットを持つ候補があるときは、その候補に限定する
    // (例: 施設欄と矛盾するタイトル由来の施設ヒットを採用しない)。指定欄にヒットが
    // なければ通常どおり全候補から選抜する(タイトル等からのフォールバック)。
    // rule 型タグ(FIELD_FACTS 出自)由来の候補はテキスト欄の出自を持たないため対象外。
    // 指定欄のヒットは閾値未達(penalize 減点後等)でも「ヒットあり」として扱われ、
    // フォールバックしない(fail-closed: 優先欄と矛盾しうる他欄由来の候補より無付与を選ぶ)
    if let Some(priority) = &axis.priority_field
        && priority_triggered(&candidates, priority)
    {
        candidates.retain(|candidate| survives_priority(candidate, priority));
    }
    let mut scored: Vec<(f64, Candidate)> = candidates
        .into_iter()
        .map(|candidate| (candidate.confidence(), candidate))
        .filter(|(confidence, candidate)| {
            let min = match axis.selection {
                SelectionPolicy::TopN { .. } => axis.min_confidence,
                SelectionPolicy::Threshold => candidate.tag_min_confidence.or(axis.min_confidence),
            };
            // fail-closed: 閾値が定まらない構成・非有限の信頼度では付与しない(精度優先)
            min.is_some_and(|min| confidence.is_finite() && *confidence >= min)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.tag.cmp(&b.1.tag)));
    if let SelectionPolicy::TopN { max_count } = axis.selection {
        scored.truncate(max_count);
    }
    scored
        .into_iter()
        .map(|(_, candidate)| Assignment {
            axis: axis.id.clone(),
            tag: candidate.tag,
            attributions: candidate.attributions,
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::models::RuleId;
    use crate::testutil::axis;

    fn attribution(field: &str, confidence: f64) -> Attribution {
        Attribution {
            field: FieldId(field.to_string()),
            span: (0, 3),
            matched_surface: "表層".to_string(),
            rule_id: RuleId("s_test".to_string()),
            confidence,
            context_filters: Vec::new(),
        }
    }

    fn candidate(tag: &str, confidences: &[f64]) -> Candidate {
        Candidate {
            tag: TagId(tag.to_string()),
            tag_min_confidence: None,
            attributions: confidences
                .iter()
                .map(|&c| attribution("body", c))
                .collect(),
        }
    }

    #[test]
    fn priority_field_limits_candidates_when_field_has_hits() {
        let mut axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        axis.priority_field = Some(FieldId("facility".to_string()));
        let field_hit = Candidate {
            tag: TagId("from_field".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution("facility", 1.0), attribution("title", 0.9)],
        };
        let title_only = Candidate {
            tag: TagId("from_title".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution("title", 0.9)],
        };
        // 優先フィールドにヒットがあるとき、タイトルのみ由来の候補は選抜前に落ちる
        let selected = select(&axis, vec![field_hit, title_only.clone()]);
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        assert_eq!(tags, vec!["from_field"]);
        // 採用候補の出自は優先フィールド以外の分も保持される
        assert_eq!(selected[0].attributions.len(), 2);
        // 優先フィールドにヒットがなければ通常どおり選抜される(フォールバック)
        let selected = select(&axis, vec![title_only]);
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        assert_eq!(tags, vec!["from_title"]);
    }

    #[test]
    fn priority_field_exempts_rule_tag_candidates() {
        let mut axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        axis.priority_field = Some(FieldId("facility".to_string()));
        let field_hit = Candidate {
            tag: TagId("from_field".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution("facility", 1.0)],
        };
        let facts_only = Candidate {
            tag: TagId("from_facts".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution(FIELD_FACTS, 1.0)],
        };
        // rule 型タグ(FIELD_FACTS 出自)の候補は優先フィールド制限で落ちない
        let selected = select(&axis, vec![field_hit, facts_only]);
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        assert_eq!(tags, vec!["from_facts", "from_field"]);
    }

    #[test]
    fn priority_excluded_reports_dropped_tags_only_when_triggered() {
        let mut priority_axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        priority_axis.priority_field = Some(FieldId("facility".to_string()));
        let field_hit = Candidate {
            tag: TagId("from_field".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution("facility", 1.0)],
        };
        let title_only = Candidate {
            tag: TagId("from_title".to_string()),
            tag_min_confidence: None,
            attributions: vec![attribution("title", 0.9)],
        };
        // 制限発動時: 除外されるタグだけが返る
        let excluded = priority_excluded(&priority_axis, &[field_hit, title_only.clone()]);
        assert_eq!(excluded, vec![TagId("from_title".to_string())]);
        // 優先フィールドにヒットがなければ発動しない
        assert_eq!(
            priority_excluded(&priority_axis, std::slice::from_ref(&title_only)),
            [] as [crate::models::TagId; 0]
        );
        // priority_field 未設定の軸では常に空
        let plain = axis("a", SelectionPolicy::Threshold, Some(0.7));
        assert_eq!(
            priority_excluded(&plain, &[title_only]),
            [] as [crate::models::TagId; 0]
        );
    }

    #[test]
    fn top_n_takes_highest_scores_up_to_max_count() {
        let axis = axis("a", SelectionPolicy::TopN { max_count: 2 }, Some(0.7));
        let selected = select(
            &axis,
            vec![
                candidate("t_low", &[0.6]),
                candidate("t_mid", &[0.9]),
                candidate("t_high", &[1.0]),
                candidate("t_mid2", &[0.9]),
            ],
        );
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        // 1.0 が先頭、同点 0.9 はタグ ID 昇順、max_count=2 で打ち切り
        assert_eq!(tags, vec!["t_high", "t_mid"]);
        assert_eq!(selected[0].axis.0, "a");
    }

    #[test]
    fn top_n_keeps_multiple_when_allowed() {
        let axis = axis("a", SelectionPolicy::TopN { max_count: 2 }, Some(0.7));
        let selected = select(
            &axis,
            vec![candidate("t1", &[0.9]), candidate("t2", &[0.8])],
        );
        assert_eq!(selected.len(), 2);
    }

    #[test]
    fn candidate_confidence_is_max_of_attributions() {
        let axis = axis("a", SelectionPolicy::TopN { max_count: 1 }, Some(0.7));
        let selected = select(&axis, vec![candidate("t1", &[0.6, 1.0, 0.9])]);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].attributions.len(), 3);
    }

    #[test]
    fn empty_attributions_never_select() {
        let axis = axis("a", SelectionPolicy::TopN { max_count: 1 }, Some(0.7));
        assert!(select(&axis, vec![candidate("t1", &[])]).is_empty());
    }

    #[test]
    fn top_n_without_min_confidence_fails_closed() {
        // DictionarySet::new を通らない構成では何も付与しない
        let axis = axis("a", SelectionPolicy::TopN { max_count: 1 }, None);
        assert!(select(&axis, vec![candidate("t1", &[1.0])]).is_empty());
    }

    #[test]
    fn threshold_selects_all_above_axis_min() {
        let axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        let selected = select(
            &axis,
            vec![
                candidate("t1", &[0.9]),
                candidate("t2", &[0.7]),
                candidate("t3", &[0.6]),
            ],
        );
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        assert_eq!(tags, vec!["t1", "t2"]);
    }

    #[test]
    fn threshold_prefers_per_tag_min_confidence() {
        let axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        let mut strict = candidate("t_strict", &[0.8]);
        strict.tag_min_confidence = Some(0.9);
        let mut lax = candidate("t_lax", &[0.65]);
        lax.tag_min_confidence = Some(0.6);
        // 軸閾値 0.7 なら通る 0.8 も、タグ個別 0.9 が優先されて落ちる。逆も然り
        let selected = select(&axis, vec![strict, lax]);
        let tags: Vec<&str> = selected.iter().map(|a| a.tag.0.as_str()).collect();
        assert_eq!(tags, vec!["t_lax"]);
    }

    #[test]
    fn non_finite_confidence_fails_closed() {
        // NaN は比較で自然に落ち、+∞ は is_finite ガードで落ちる
        let axis = axis("a", SelectionPolicy::Threshold, Some(0.5));
        assert!(select(&axis, vec![candidate("t1", &[f64::INFINITY])]).is_empty());
        assert!(select(&axis, vec![candidate("t1", &[f64::NAN])]).is_empty());
    }

    #[test]
    fn threshold_without_any_min_confidence_fails_closed() {
        let axis = axis("a", SelectionPolicy::Threshold, None);
        assert!(select(&axis, vec![candidate("t1", &[1.0])]).is_empty());
    }

    #[test]
    fn assignments_carry_attributions_verbatim() {
        let axis = axis("a", SelectionPolicy::Threshold, Some(0.5));
        let selected = select(&axis, vec![candidate("t1", &[0.6])]);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].attributions[0].rule_id.0, "s_test");
        assert_eq!(selected[0].attributions[0].span, (0, 3));
    }
}
