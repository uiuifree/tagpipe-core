//! 文脈フィルタの適用(§4.4)。
//!
//! 辞書ヒット位置の近傍(前後 N 文字、フィルタごとに指定可・デフォルト
//! [`DEFAULT_FILTER_WINDOW_CHARS`])にフィルタパターンが現れた場合、
//! `reject`(即棄却)または `penalize`(信頼度に
//! [`super::CONTEXT_PENALIZE_FACTOR`] を乗算)を適用する。
//!
//! フィルタパターンも辞書表層と同じ正規化チェーンを通してから照合する。

use crate::actrie;
use crate::dictionaries::{
    ContextFilter, DEFAULT_FILTER_WINDOW_CHARS, FilterAction, validate_context_filters,
};
use crate::error::DictionaryError;
use crate::models::{AxisId, RuleId};
use crate::normalize::NormalizeChain;
use daachorse::CharwiseDoubleArrayAhoCorasick;
use std::collections::BTreeMap;

/// テキスト内で見つかったフィルタパターンの 1 一致(ヒットとの近傍判定前)。
#[derive(Debug, Clone)]
pub struct FilterMatch {
    /// 一致したフィルタのインデックス(`FilterSet` 内部)。
    filter_index: usize,
    /// 一致したパターン(正規化後)。
    pattern: String,
    /// 照合対象テキスト内のバイト位置(半開区間)。
    span: (usize, usize),
}

/// 辞書ヒット 1 件に適用された文脈フィルタの記録(出自・explain 用)。
#[derive(Debug, Clone)]
pub struct FilterEvent {
    /// 発火したフィルタの ID。
    pub filter_id: RuleId,
    /// フィルタの動作。
    pub action: FilterAction,
    /// 近傍で一致したパターン(正規化後)。
    pub matched_pattern: String,
    /// パターンの一致位置(正規化後テキスト内のバイト位置)。
    pub span: (usize, usize),
}

/// 構築済みの文脈フィルタ集合。
pub struct FilterSet {
    filters: Vec<ContextFilter>,
    pma: Option<CharwiseDoubleArrayAhoCorasick<u32>>,
    /// パターン値 → (正規化後パターン, 該当フィルタのインデックス一覧)。
    patterns: Vec<(String, Vec<usize>)>,
}

impl std::fmt::Debug for FilterSet {
    // オートマトン(daachorse)が Debug 未実装のため要約のみ出す
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterSet")
            .field("filters", &self.filters.len())
            .field("patterns", &self.patterns.len())
            .finish_non_exhaustive()
    }
}

impl FilterSet {
    /// フィルタ定義から照合器を構築する。パターンは正規化チェーンを通してから登録する。
    ///
    /// # Errors
    ///
    /// フィルタ定義の検証違反、または正規化後にパターンが空になる場合は
    /// [`DictionaryError::Validation`] を返す。
    pub fn build(
        filters: &[ContextFilter],
        chain: &NormalizeChain,
    ) -> Result<Self, DictionaryError> {
        validate_context_filters(filters)?;
        if filters.is_empty() {
            return Ok(Self {
                filters: Vec::new(),
                pma: None,
                patterns: Vec::new(),
            });
        }
        let mut pattern_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, filter) in filters.iter().enumerate() {
            for pattern in &filter.patterns {
                let normalized = chain.normalize(pattern).text().to_string();
                if normalized.is_empty() {
                    return Err(DictionaryError::Validation(format!(
                        "文脈フィルタ {} のパターンが正規化後に空になります: {pattern}",
                        filter.id
                    )));
                }
                pattern_map.entry(normalized).or_default().push(index);
            }
        }
        let mut patvals = Vec::with_capacity(pattern_map.len());
        let mut patterns = Vec::with_capacity(pattern_map.len());
        for (pattern, indices) in pattern_map {
            patvals.push((pattern.clone(), actrie::u32_index(patterns.len())?));
            patterns.push((pattern, indices));
        }
        let pma = actrie::build_overlapping(patvals)?;
        Ok(Self {
            filters: filters.to_vec(),
            pma: Some(pma),
            patterns,
        })
    }

    /// 正規化後テキスト全体を 1 回走査し、フィルタパターンの全一致を返す。
    #[must_use]
    pub fn scan(&self, text: &str) -> Vec<FilterMatch> {
        let Some(pma) = &self.pma else {
            return Vec::new();
        };
        let mut matches = Vec::new();
        for hit in pma.find_overlapping_iter(text) {
            let (pattern, indices) = &self.patterns[actrie::usize_value(hit.value())];
            for &filter_index in indices {
                matches.push(FilterMatch {
                    filter_index,
                    pattern: pattern.clone(),
                    span: (hit.start(), hit.end()),
                });
            }
        }
        matches
    }

    /// 辞書ヒット 1 件に対して、近傍窓・適用軸の条件を満たすフィルタ発火を返す。
    #[must_use]
    pub fn events_for_hit(
        &self,
        text: &str,
        hit_span: (usize, usize),
        axis: &AxisId,
        matches: &[FilterMatch],
    ) -> Vec<FilterEvent> {
        matches
            .iter()
            .filter_map(|found| {
                let filter = &self.filters[found.filter_index];
                if !filter.applies_to.is_empty() && !filter.applies_to.contains(axis) {
                    return None;
                }
                // ヒット表層自身に完全に含まれるパターンは「文脈」ではない
                // (例: 表層「残業なし」内の「なし」で自分自身を棄却しない)
                if found.span.0 >= hit_span.0 && found.span.1 <= hit_span.1 {
                    return None;
                }
                let window = filter.window_chars.unwrap_or(DEFAULT_FILTER_WINDOW_CHARS);
                let (start, end) = expand_span_by_chars(text, hit_span, window);
                let overlaps = found.span.0 < end && found.span.1 > start;
                overlaps.then(|| FilterEvent {
                    filter_id: filter.id.clone(),
                    action: filter.action,
                    matched_pattern: found.pattern.clone(),
                    span: found.span,
                })
            })
            .collect()
    }
}

/// バイト span を前後 `n` 文字ずつ広げた span を返す(char 境界を保証)。
#[must_use]
pub(crate) fn expand_span_by_chars(text: &str, span: (usize, usize), n: usize) -> (usize, usize) {
    if n == 0 {
        return span;
    }
    let start = text[..span.0]
        .char_indices()
        .rev()
        .nth(n - 1)
        .map_or_else(|| 0, |(index, _)| index);
    let end = text[span.1..]
        .char_indices()
        .nth(n)
        .map_or_else(|| text.len(), |(index, _)| span.1 + index);
    (start, end)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::chain;

    fn filter(id: &str, patterns: &[&str], action: FilterAction) -> ContextFilter {
        ContextFilter {
            id: RuleId(id.to_string()),
            patterns: patterns.iter().map(ToString::to_string).collect(),
            action,
            applies_to: Vec::new(),
            window_chars: None,
        }
    }

    fn axis_id(id: &str) -> AxisId {
        AxisId(id.to_string())
    }

    #[test]
    fn empty_filters_scan_nothing() {
        let set = FilterSet::build(&[], &chain()).unwrap();
        assert!(set.scan("なんでも").is_empty());
        assert!(format!("{set:?}").contains("FilterSet"));
    }

    #[test]
    fn scan_finds_all_pattern_matches() {
        let set = FilterSet::build(
            &[filter("f1", &["準備中", "予定"], FilterAction::Reject)],
            &chain(),
        )
        .unwrap();
        let matches = set.scan("開設予定で、託児所は準備中です");
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn event_fires_only_within_window() {
        let mut near = filter("f1", &["なし"], FilterAction::Reject);
        near.window_chars = Some(3);
        let set = FilterSet::build(&[near], &chain()).unwrap();
        // ヒット「託児所」(0..9) の直後に「なし」 → 窓 3 文字以内で発火
        let text = "託児所なし";
        let matches = set.scan(text);
        let events = set.events_for_hit(text, (0, 9), &axis_id("a"), &matches);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].filter_id.0, "f1");
        assert_eq!(events[0].matched_pattern, "なし");

        // 窓 1 文字 + 距離 2 文字 → 発火しない
        let mut far = filter("f2", &["なし"], FilterAction::Reject);
        far.window_chars = Some(1);
        let set = FilterSet::build(&[far], &chain()).unwrap();
        let text = "託児所ですなし";
        let matches = set.scan(text);
        assert!(
            set.events_for_hit(text, (0, 9), &axis_id("a"), &matches)
                .is_empty()
        );
    }

    #[test]
    fn pattern_before_hit_fires_within_window() {
        let set =
            FilterSet::build(&[filter("f1", &["ご遠慮"], FilterAction::Reject)], &chain()).unwrap();
        let text = "未経験の方はご遠慮ください。介護職員の求人です";
        let matches = set.scan(text);
        let hit_start = "未経験の方はご遠慮ください。".len();
        let hit_span = (hit_start, hit_start + "介護職員".len());
        let events = set.events_for_hit(text, hit_span, &axis_id("a"), &matches);
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn applies_to_limits_axes() {
        let mut scoped = filter("f1", &["歓迎"], FilterAction::Penalize);
        scoped.applies_to = vec![axis_id("occupation")];
        let set = FilterSet::build(&[scoped], &chain()).unwrap();
        let text = "資格歓迎";
        let matches = set.scan(text);
        assert_eq!(
            set.events_for_hit(text, (0, 6), &axis_id("occupation"), &matches)
                .len(),
            1
        );
        assert!(
            set.events_for_hit(text, (0, 6), &axis_id("facility_type"), &matches)
                .is_empty()
        );
    }

    #[test]
    fn patterns_are_normalized_before_matching() {
        // 全角パターンでも正規化済みテキストに一致する
        let set =
            FilterSet::build(&[filter("f1", &["NG"], FilterAction::Reject)], &chain()).unwrap();
        let text = chain().normalize("採用NG").text().to_string();
        assert_eq!(set.scan(&text).len(), 1);
    }

    #[test]
    fn pattern_normalizing_to_empty_is_rejected() {
        let err = FilterSet::build(&[filter("f1", &["　 "], FilterAction::Reject)], &chain())
            .unwrap_err();
        assert!(err.to_string().contains("正規化後に空"));
    }

    #[test]
    fn shared_pattern_across_filters_fires_both() {
        let set = FilterSet::build(
            &[
                filter("f1", &["なし"], FilterAction::Reject),
                filter("f2", &["なし"], FilterAction::Penalize),
            ],
            &chain(),
        )
        .unwrap();
        let text = "託児所なし";
        let matches = set.scan(text);
        let events = set.events_for_hit(text, (0, 9), &axis_id("a"), &matches);
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn pattern_inside_hit_surface_is_not_context() {
        // 表層「残業なし」自身に含まれる「なし」は文脈として発火しない
        let set =
            FilterSet::build(&[filter("f1", &["なし"], FilterAction::Reject)], &chain()).unwrap();
        let text = "残業なし";
        let matches = set.scan(text);
        assert_eq!(matches.len(), 1);
        assert!(
            set.events_for_hit(text, (0, 12), &axis_id("a"), &matches)
                .is_empty()
        );
        // 表層の外側にある「なし」は発火する
        let text = "託児所なし";
        let matches = set.scan(text);
        assert_eq!(
            set.events_for_hit(text, (0, 9), &axis_id("a"), &matches)
                .len(),
            1
        );
    }

    #[test]
    fn expand_span_clamps_at_text_bounds() {
        let text = "あいうえお";
        assert_eq!(expand_span_by_chars(text, (6, 9), 1), (3, 12));
        assert_eq!(expand_span_by_chars(text, (6, 9), 10), (0, 15));
        assert_eq!(expand_span_by_chars(text, (6, 9), 0), (6, 9));
    }
}
