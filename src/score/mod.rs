//! 位置・文脈による信頼度算出と選抜(§5.4)。
//!
//! 信頼度 = 基礎点(ヒットした欄で決まる)× 文脈係数。
//! 文脈フィルタによる係数適用は P2 で追加する。
//!
//! 選抜は軸定義([`AxisConfig`])の selection ポリシーが駆動する。
//! core は軸 ID しか知らない(§11):
//!
//! - `top_n`: 閾値以上をスコア降順で最大 `max_count` 件。複数付与(1:N)は正当
//! - `threshold`: 閾値以上を全部採用。タグ個別の `min_confidence` があれば優先
//!
//! 精度優先の非対称設計(§0)に基づき、検証を通っていない設定(閾値が一切ない等)や
//! 非有限の信頼度(NaN / ∞)では何も付与しない(fail-closed)。

pub mod context;

use crate::dictionaries::{AxisConfig, SelectionPolicy};
use crate::models::{Assignment, Attribution, FieldKind, TagId};

/// 基礎点: 構造化された欄(職種欄・施設欄)でのヒット(§5.4)。
pub const BASE_CONFIDENCE_STRUCTURED_FIELD: f64 = 1.0;
/// 基礎点: タイトルでのヒット(§5.4)。
pub const BASE_CONFIDENCE_TITLE: f64 = 0.9;
/// 基礎点: 本文でのヒット(§5.4)。
pub const BASE_CONFIDENCE_BODY: f64 = 0.6;

/// 文脈フィルタ penalize の減点係数(§5.4: 信頼度 = 基礎点 × 文脈係数)。
pub const CONTEXT_PENALIZE_FACTOR: f64 = 0.3;

/// ヒットした欄から基礎点を返す。
#[must_use]
pub fn base_confidence(field: FieldKind) -> f64 {
    match field {
        // Facts(rule 型タグ)は構造化値由来のため構造化欄と同じ 1.0
        FieldKind::JobField | FieldKind::FacilityField | FieldKind::Facts => {
            BASE_CONFIDENCE_STRUCTURED_FIELD
        }
        FieldKind::Title => BASE_CONFIDENCE_TITLE,
        FieldKind::Body => BASE_CONFIDENCE_BODY,
    }
}

/// 1 軸内の選抜候補。タグ単位に出自を束ねたもの。
#[derive(Debug, Clone)]
pub struct Candidate {
    /// 候補タグ。
    pub tag: TagId,
    /// タグ個別の信頼度下限(`threshold` 軸で軸設定より優先、§4.3)。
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
}

/// 軸の selection ポリシーに従って候補を選抜し、確定した付与を返す。
///
/// `axis` は [`crate::dictionaries::DictionarySet::new`] の検証を通過している前提。
/// 検証を通らない構成(必要な閾値の欠落)では安全側に倒し、何も選抜しない。
/// 結果はスコア降順(同点はタグ ID 昇順)で決定的に整列される。
#[must_use]
pub fn select(axis: &AxisConfig, candidates: Vec<Candidate>) -> Vec<Assignment> {
    let mut scored: Vec<(f64, Candidate)> = candidates
        .into_iter()
        .map(|candidate| (candidate.confidence(), candidate))
        .filter(|(confidence, candidate)| {
            let min = match axis.selection {
                SelectionPolicy::TopN { .. } => axis.min_confidence,
                SelectionPolicy::Threshold => candidate.tag_min_confidence.or(axis.min_confidence),
            };
            // fail-closed: 閾値が定まらない構成・非有限の信頼度では付与しない(精度優先、§0)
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

    fn attribution(field: FieldKind, confidence: f64) -> Attribution {
        Attribution {
            field,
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
                .map(|&c| attribution(FieldKind::Body, c))
                .collect(),
        }
    }

    #[test]
    fn base_confidence_follows_field_table() {
        assert!((base_confidence(FieldKind::JobField) - 1.0).abs() < f64::EPSILON);
        assert!((base_confidence(FieldKind::FacilityField) - 1.0).abs() < f64::EPSILON);
        assert!((base_confidence(FieldKind::Title) - 0.9).abs() < f64::EPSILON);
        assert!((base_confidence(FieldKind::Body) - 0.6).abs() < f64::EPSILON);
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
