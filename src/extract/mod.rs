//! Aho-Corasick 辞書マッチ(§5.3)。
//!
//! 全軸・全タグのパターンを 1 つのオートマトンに統合し(パターン値 → 軸のルックアップ表で区別)、
//! 照合結果は軸ごとに leftmost-longest で解決する。これにより:
//!
//! - 同一軸内では最長一致が勝ち、部分文字列の誤爆(「ケアマネジャー」内の「ケアマネ」)を防ぐ
//! - 異なる軸同士は互いに影響せず、軸を跨いで重なる一致は両方採用される
//!
//! 辞書表層はオートマトン構築時に入力と同じ [`NormalizeChain`] で正規化するため、
//! 表記ゆれ(全半角など)は照合前に吸収される。
//!
//! # 例
//!
//! ```
//! use tagpipe_core::dictionaries::{self, DictionarySet};
//! use tagpipe_core::extract::Matcher;
//! use tagpipe_core::models::AxisId;
//! use tagpipe_core::normalize::NormalizeChain;
//!
//! # fn main() -> Result<(), tagpipe_core::error::DictionaryError> {
//! # let axes = dictionaries::parse_axes(
//! #     "axes:\n  - {id: role, selection: top_n, max_count: 1, min_confidence: 0.7}",
//! #     "axes.yaml",
//! # )?;
//! # let tags = dictionaries::parse_tags(
//! #     "- id: care_manager\n  label: ケアマネジャー\n  synonyms:\n    - {surface: ケアマネ, id: s_1}\n    - {surface: ケアマネジャー, id: s_2}",
//! #     "tags.yaml",
//! # )?;
//! # let dicts = DictionarySet::new(axes, vec![(AxisId("role".into()), tags)])?;
//! let chain = NormalizeChain::new(&[])?;
//! let matcher = Matcher::build(&dicts, &chain)?;
//!
//! // 軸内は最長一致が勝つ: 「ケアマネジャー」の中で「ケアマネ」は発火しない
//! let normalized = chain.normalize("ケアマネジャー募集");
//! let hits = matcher.find(normalized.text());
//! assert_eq!(hits.len(), 1);
//! assert_eq!(hits[0].rule.0, "s_2");
//! # Ok(())
//! # }
//! ```

pub mod rule_engine;

use crate::actrie;
use crate::dictionaries::DictionarySet;
use crate::error::DictionaryError;
use crate::models::{AxisId, RuleId, TagId};
use crate::normalize::NormalizeChain;
use daachorse::CharwiseDoubleArrayAhoCorasick;
use std::collections::BTreeMap;

/// 照合の 1 ヒット。span は照合対象(正規化後テキスト)内のバイト位置。
#[derive(Debug, Clone)]
pub struct MatchHit {
    /// ヒットしたパターンが属する軸。
    pub axis: AxisId,
    /// ヒットしたパターンが属するタグ。
    pub tag: TagId,
    /// ヒットした同義語エントリの ID。
    pub rule: RuleId,
    /// 照合対象テキスト内のバイト位置(半開区間)。
    pub span: (usize, usize),
    /// 実際にヒットした表現(正規化後)。
    pub surface: String,
}

/// パターン値から逆引きする付与先。
#[derive(Debug, Clone)]
struct Target {
    axis: AxisId,
    tag: TagId,
    rule: RuleId,
}

/// 軸内の解決前ヒット一覧(span と付与先の組)。
type SpannedTargets<'a> = Vec<((usize, usize), &'a Target)>;

/// 辞書マッチャ。起動時に辞書から構築する(§5.3)。
pub struct Matcher {
    pma: CharwiseDoubleArrayAhoCorasick<u32>,
    /// パターン値 → 付与先一覧(同一表層が複数軸に登録されている場合は複数)。
    targets: Vec<Vec<Target>>,
    /// 軸 → 登録済み(正規化後)表層集合。未マッチ候補収集の既知語除外に使う(§5.4)。
    surfaces_by_axis: BTreeMap<AxisId, std::collections::BTreeSet<String>>,
}

impl std::fmt::Debug for Matcher {
    // オートマトン(daachorse)が Debug 未実装のため要約のみ出す
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Matcher")
            .field("patterns", &self.targets.len())
            .finish_non_exhaustive()
    }
}

impl Matcher {
    /// 検証済み辞書からオートマトンを構築する。
    /// 無効化(`enabled: false`)されたタグ・同義語は照合対象に含めない。
    ///
    /// # Errors
    ///
    /// 正規化後の表層形が空になる場合、同一軸内で正規化後の表層形が衝突する場合、
    /// 有効なパターンが 1 つもない場合は [`DictionaryError::Validation`] を返す。
    pub fn build(dicts: &DictionarySet, chain: &NormalizeChain) -> Result<Self, DictionaryError> {
        let mut pattern_map: BTreeMap<String, Vec<Target>> = BTreeMap::new();
        let mut surfaces_by_axis: BTreeMap<AxisId, std::collections::BTreeSet<String>> =
            BTreeMap::new();
        for (axis, tags) in dicts.iter_axes() {
            let mut seen_in_axis: BTreeMap<String, RuleId> = BTreeMap::new();
            for tag in tags.iter().filter(|tag| tag.enabled) {
                for synonym in tag.synonyms.iter().filter(|synonym| synonym.enabled) {
                    let normalized = chain.normalize(&synonym.surface).text().to_string();
                    if normalized.is_empty() {
                        return Err(DictionaryError::Validation(format!(
                            "軸 {}: 表層形が正規化後に空になります(同義語 ID: {})",
                            axis.id, synonym.id
                        )));
                    }
                    if let Some(existing) = seen_in_axis.get(&normalized) {
                        return Err(DictionaryError::Validation(format!(
                            "軸 {}: 正規化後の表層形が重複: {}(同義語 ID: {} と {})",
                            axis.id, normalized, existing, synonym.id
                        )));
                    }
                    seen_in_axis.insert(normalized.clone(), synonym.id.clone());
                    surfaces_by_axis
                        .entry(axis.id.clone())
                        .or_default()
                        .insert(normalized.clone());
                    pattern_map.entry(normalized).or_default().push(Target {
                        axis: axis.id.clone(),
                        tag: tag.id.clone(),
                        rule: synonym.id.clone(),
                    });
                }
            }
        }
        if pattern_map.is_empty() {
            return Err(DictionaryError::Validation(
                "有効な照合パターンが 1 つもありません".to_string(),
            ));
        }
        let mut patvals = Vec::with_capacity(pattern_map.len());
        let mut targets = Vec::with_capacity(pattern_map.len());
        for (pattern, target_list) in pattern_map {
            patvals.push((pattern, actrie::u32_index(targets.len())?));
            targets.push(target_list);
        }
        let pma = actrie::build_overlapping(patvals)?;
        Ok(Self {
            pma,
            targets,
            surfaces_by_axis,
        })
    }

    /// 指定軸に(正規化後の)表層として登録済みかどうか。
    pub(crate) fn is_known_surface(&self, axis: &AxisId, surface: &str) -> bool {
        self.surfaces_by_axis
            .get(axis)
            .is_some_and(|surfaces| surfaces.contains(surface))
    }

    /// 正規化後テキストに対して照合し、軸ごとに leftmost-longest で解決したヒットを返す。
    /// 結果は (開始位置, 軸) 順で決定的に整列される
    /// (解決後のヒットは同一軸内で重ならないため、この 2 つのキーで全順序になる)。
    #[must_use]
    pub fn find(&self, text: &str) -> Vec<MatchHit> {
        let mut per_axis: BTreeMap<&AxisId, SpannedTargets<'_>> = BTreeMap::new();
        for hit in self.pma.find_overlapping_iter(text) {
            let span = (hit.start(), hit.end());
            for target in &self.targets[actrie::usize_value(hit.value())] {
                per_axis
                    .entry(&target.axis)
                    .or_default()
                    .push((span, target));
            }
        }
        let mut hits = Vec::new();
        for (_, mut candidates) in per_axis {
            // 開始位置昇順・同位置なら長い一致優先(leftmost-longest)
            candidates.sort_by(|a, b| a.0.0.cmp(&b.0.0).then_with(|| b.0.1.cmp(&a.0.1)));
            let mut occupied_until = 0;
            for (span, target) in candidates {
                if span.0 < occupied_until {
                    continue;
                }
                occupied_until = span.1;
                hits.push(MatchHit {
                    axis: target.axis.clone(),
                    tag: target.tag.clone(),
                    rule: target.rule.clone(),
                    span,
                    surface: text[span.0..span.1].to_string(),
                });
            }
        }
        hits.sort_by(|a, b| a.span.0.cmp(&b.span.0).then_with(|| a.axis.cmp(&b.axis)));
        hits
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dictionaries::SelectionPolicy;
    use crate::testutil::{axis, chain, synonym, tag};

    fn dicts(
        tags_a: Vec<crate::dictionaries::TagDef>,
        tags_b: Vec<crate::dictionaries::TagDef>,
    ) -> DictionarySet {
        DictionarySet::new(
            vec![
                axis("axis_a", SelectionPolicy::TopN { max_count: 2 }, Some(0.7)),
                axis("axis_b", SelectionPolicy::Threshold, Some(0.7)),
            ],
            vec![
                (AxisId("axis_a".to_string()), tags_a),
                (AxisId("axis_b".to_string()), tags_b),
            ],
        )
        .unwrap()
    }

    #[test]
    fn find_reports_span_surface_and_rule() {
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("エンジニア", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("工場", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let hits = matcher.find("工場のエンジニア募集");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].axis.0, "axis_b");
        assert_eq!(hits[0].span, (0, "工場".len()));
        assert_eq!(hits[0].surface, "工場");
        assert_eq!(hits[0].rule.0, "s_010");
        assert_eq!(hits[1].axis.0, "axis_a");
        assert_eq!(hits[1].tag.0, "t1");
        assert_eq!(hits[1].surface, "エンジニア");
    }

    #[test]
    fn longest_match_wins_within_axis() {
        let set = dicts(
            vec![tag(
                "t1",
                "T1",
                vec![synonym("マネ", "s_001"), synonym("マネジャー", "s_002")],
            )],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let hits = matcher.find("マネジャー");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule.0, "s_002");
        assert_eq!(hits[0].span, (0, "マネジャー".len()));
    }

    #[test]
    fn leftmost_match_wins_within_axis() {
        let set = dicts(
            vec![tag(
                "t1",
                "T1",
                vec![synonym("介護職", "s_001"), synonym("護職員", "s_002")],
            )],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let hits = matcher.find("介護職員");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule.0, "s_001");
    }

    #[test]
    fn overlapping_hits_across_axes_are_both_kept() {
        // 軸 A の「介護職員」と軸 B の「訪問介護」が重なっても、軸が異なれば両方採用
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("介護職員", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("訪問介護", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let hits = matcher.find("訪問介護職員");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].axis.0, "axis_b");
        assert_eq!(hits[0].span, (0, "訪問介護".len()));
        assert_eq!(hits[1].axis.0, "axis_a");
        assert_eq!(hits[1].span, ("訪問".len(), "訪問介護職員".len()));
    }

    #[test]
    fn same_surface_across_axes_hits_both() {
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("デイサービス", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("デイサービス", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let hits = matcher.find("デイサービス");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].axis.0, "axis_a");
        assert_eq!(hits[1].axis.0, "axis_b");
    }

    #[test]
    fn surfaces_are_normalized_before_matching() {
        // 辞書表層が全角、入力が半角カナでも一致する(双方が同一チェーンを通るため)
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("エンジニア", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let normalized = chain().normalize("ｴﾝｼﾞﾆｱ急募");
        let hits = matcher.find(normalized.text());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].surface, "エンジニア");
    }

    #[test]
    fn disabled_tag_and_synonym_are_excluded() {
        let mut disabled_tag = tag("t2", "T2", vec![synonym("設計士", "s_003")]);
        disabled_tag.enabled = false;
        let mut half = tag("t1", "T1", vec![synonym("エンジニア", "s_001")]);
        half.synonyms.push(crate::dictionaries::Synonym {
            surface: "技師".to_string(),
            id: crate::models::RuleId("s_002".to_string()),
            enabled: false,
        });
        let set = dicts(
            vec![half, disabled_tag],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        assert!(matcher.find("設計士と技師").is_empty());
        assert_eq!(matcher.find("エンジニア").len(), 1);
    }

    #[test]
    fn no_hits_on_empty_or_unrelated_text() {
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("エンジニア", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        assert!(matcher.find("").is_empty());
        assert!(matcher.find("無関係の文").is_empty());
    }

    #[test]
    fn surface_normalizing_to_empty_is_rejected() {
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("　 ", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let err = Matcher::build(&set, &chain()).unwrap_err();
        assert!(err.to_string().contains("正規化後に空"));
    }

    #[test]
    fn normalized_surface_collision_within_axis_is_rejected() {
        // 「ＡＢ」と「AB」は正規化後に衝突する(生の表層検証はすり抜けるケース)
        let set = dicts(
            vec![
                tag("t1", "T1", vec![synonym("ＡＢ", "s_001")]),
                tag("t2", "T2", vec![synonym("AB", "s_002")]),
            ],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let err = Matcher::build(&set, &chain()).unwrap_err();
        assert!(err.to_string().contains("正規化後の表層形が重複"));
        assert!(err.to_string().contains("s_001"));
        assert!(err.to_string().contains("s_002"));
    }

    #[test]
    fn debug_output_summarizes_matcher() {
        let set = dicts(
            vec![tag("t1", "T1", vec![synonym("エンジニア", "s_001")])],
            vec![tag("v1", "V1", vec![synonym("事務所", "s_010")])],
        );
        let matcher = Matcher::build(&set, &chain()).unwrap();
        let rendered = format!("{matcher:?}");
        assert!(rendered.contains("Matcher"));
        assert!(rendered.contains("patterns: 2"));
    }

    #[test]
    fn all_disabled_patterns_are_rejected() {
        let mut t = tag("t1", "T1", vec![synonym("エンジニア", "s_001")]);
        t.enabled = false;
        let mut v = tag("v1", "V1", vec![synonym("事務所", "s_010")]);
        v.synonyms[0].enabled = false;
        let set = dicts(vec![t], vec![v]);
        let err = Matcher::build(&set, &chain()).unwrap_err();
        assert!(
            err.to_string()
                .contains("有効な照合パターンが 1 つもありません")
        );
    }
}
