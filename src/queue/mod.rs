//! 未マッチ表現の収集・集計と再処理。
//!
//! - 収集: `collect_unmatched: true` の軸で 1 件も付与されなかったレコードから、
//!   `unmatched_suffixes` に基づく候補表現を拾う(パイプラインが
//!   [`crate::models::ExtractedJob::unmatched`] に格納する)。
//!   形態素解析(Sudachi)導入までは「漢字・カタカナの連続 + サフィックス」の
//!   ヒューリスティックで代替する。
//! - 集計: 候補表現を頻度順に集計し、人手確認用の CSV を出力する。
//! - 再処理: 旧 `pipeline_version` のレコードだけを現行パイプラインで処理し直す。

use crate::error::PublishError;
use crate::extract::rule_engine::Facts;
use crate::models::ExtractedJob;
use crate::pipeline::Pipeline;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::Write;

/// 候補表現のサフィックス前に許容する語幹の最大文字数。
pub const MAX_CANDIDATE_PREFIX_CHARS: usize = 10;

/// 候補語幹として許容する文字(漢字・カタカナ)。
/// ひらがなは助詞などを巻き込みやすいため対象外(Sudachi 導入時に名詞句へ置換予定)。
fn is_candidate_char(ch: char) -> bool {
    matches!(ch, '\u{4E00}'..='\u{9FFF}' | '\u{30A0}'..='\u{30FF}')
}

/// テキストからサフィックス終わりの候補表現を収集する(重複排除・昇順)。
///
/// 例: サフィックス `員` とテキスト「一般事務員を募集」 → `事務員`。
#[must_use]
pub fn collect_candidates(text: &str, suffixes: &[String]) -> Vec<String> {
    let mut candidates = BTreeSet::new();
    for suffix in suffixes.iter().filter(|suffix| !suffix.is_empty()) {
        for (position, _) in text.match_indices(suffix.as_str()) {
            let mut start = position;
            for (taken, (index, ch)) in text[..position].char_indices().rev().enumerate() {
                if taken >= MAX_CANDIDATE_PREFIX_CHARS || !is_candidate_char(ch) {
                    break;
                }
                start = index;
            }
            if start < position {
                candidates.insert(text[start..position + suffix.len()].to_string());
            }
        }
    }
    candidates.into_iter().collect()
}

/// 複数レコードの未マッチ表現を頻度順(同数は表現の昇順)に集計する。
#[must_use]
pub fn aggregate_unmatched<'a>(
    jobs: impl IntoIterator<Item = &'a ExtractedJob>,
) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for job in jobs {
        for expression in &job.unmatched {
            *counts.entry(expression).or_insert(0) += 1;
        }
    }
    let mut aggregated: Vec<(String, usize)> = counts
        .into_iter()
        .map(|(expression, count)| (expression.to_string(), count))
        .collect();
    aggregated.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    aggregated
}

/// 集計結果を人手確認用 CSV(`expression,count`)で書き出す。
/// 候補表現は漢字・カタカナのみで構成されるため、CSV エスケープは不要。
///
/// # Errors
///
/// 書き込み失敗は [`PublishError::Io`] を返す。
pub fn write_unmatched_report<W: Write>(
    writer: &mut W,
    aggregated: &[(String, usize)],
) -> Result<(), PublishError> {
    writeln!(writer, "expression,count").map_err(PublishError::Io)?;
    for (expression, count) in aggregated {
        writeln!(writer, "{expression},{count}").map_err(PublishError::Io)?;
    }
    Ok(())
}

/// 旧 `pipeline_version` のレコードだけを現行パイプラインで処理し直す。
/// 現行バージョンのレコードはそのまま返す。
///
/// `facts_for` は rule 型タグ用のファクトをレコードごとに引き直すためのフック
/// (rule 型タグを使わない場合は `|_| Facts::new()` を渡す)。
pub fn reprocess<F>(pipeline: &Pipeline, jobs: Vec<ExtractedJob>, facts_for: F) -> Vec<ExtractedJob>
where
    F: Fn(&ExtractedJob) -> Facts,
{
    jobs.into_iter()
        .map(|job| {
            if job.pipeline_version == pipeline.version() {
                job
            } else {
                let facts = facts_for(&job);
                pipeline.process_with_facts(job.raw, &facts)
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn suffixes(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn collects_kanji_katakana_stems_with_suffix() {
        let candidates = collect_candidates("一般事務員を募集", &suffixes(&["員"]));
        assert_eq!(candidates, vec!["一般事務員"]);
    }

    #[test]
    fn collects_multiple_suffixes_and_dedupes() {
        let candidates = collect_candidates(
            "調理スタッフと清掃スタッフ、調理スタッフ",
            &suffixes(&["スタッフ"]),
        );
        assert_eq!(candidates, vec!["清掃スタッフ", "調理スタッフ"]);
    }

    #[test]
    fn suffix_without_stem_is_ignored() {
        // サフィックスの直前が語幹文字でなければ候補にしない
        assert_eq!(
            collect_candidates("員を募集", &suffixes(&["員"])),
            [] as [String; 0]
        );
        assert_eq!(
            collect_candidates("スタッフ急募", &suffixes(&["スタッフ"])),
            [] as [String; 0]
        );
        assert_eq!(
            collect_candidates("なんでも", &suffixes(&[""])),
            [] as [String; 0]
        );
    }

    #[test]
    fn stem_is_capped_at_max_chars() {
        let long = "あ".to_string() + &"介".repeat(MAX_CANDIDATE_PREFIX_CHARS + 5) + "員";
        let candidates = collect_candidates(&long, &suffixes(&["員"]));
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].chars().count(),
            MAX_CANDIDATE_PREFIX_CHARS + 1
        );
    }

    #[test]
    fn hiragana_breaks_the_stem() {
        let candidates = collect_candidates("やさしい介護員", &suffixes(&["員"]));
        assert_eq!(candidates, vec!["介護員"]);
    }

    #[test]
    fn aggregation_orders_by_count_then_expression() {
        let job = |unmatched: &[&str]| ExtractedJob {
            raw: crate::testutil::raw_job("t", None, None, ""),
            assignments: Vec::new(),
            unmatched: unmatched.iter().map(ToString::to_string).collect(),
            pipeline_version: "v1".to_string(),
        };
        let jobs = vec![
            job(&["事務員", "警備員"]),
            job(&["事務員"]),
            job(&["調理師"]),
        ];
        let aggregated = aggregate_unmatched(&jobs);
        assert_eq!(
            aggregated,
            vec![
                ("事務員".to_string(), 2),
                ("調理師".to_string(), 1),
                ("警備員".to_string(), 1),
            ]
        );

        let mut report = Vec::new();
        write_unmatched_report(&mut report, &aggregated).unwrap();
        let text = String::from_utf8(report).unwrap();
        assert!(text.starts_with("expression,count\n"));
        assert!(text.contains("事務員,2"));
    }

    #[test]
    fn reprocess_updates_only_stale_records() {
        use crate::dictionaries::{DictionarySet, SelectionPolicy};
        use crate::models::AxisId;
        use crate::pipeline::{Pipeline, PipelineConfig};
        use crate::testutil::{axis, field_configs, raw_job, synonym, tag};

        let dicts = DictionarySet::new(
            vec![axis(
                "role",
                SelectionPolicy::TopN { max_count: 1 },
                Some(0.7),
            )],
            vec![(
                AxisId("role".to_string()),
                vec![tag("t1", "T1", vec![synonym("エンジニア", "s_001")])],
            )],
        )
        .unwrap();
        let fields = field_configs();
        let build = |code_version: &str| {
            Pipeline::new(&PipelineConfig {
                dictionaries: &dicts,
                fields: &fields,
                replacement_rules: &[],
                context_filters: &[],
                rule_tags: &[],
                code_version,
            })
            .unwrap()
        };
        let old_pipeline = build("v1");
        let new_pipeline = build("v2");

        let stale = old_pipeline.process(raw_job("エンジニア募集", None, None, ""));
        let fresh = new_pipeline.process(raw_job("タイトルのみ", None, None, ""));
        assert_ne!(stale.pipeline_version, new_pipeline.version());

        let reprocessed = reprocess(&new_pipeline, vec![stale, fresh], |_| Facts::new());
        // 旧バージョンのレコードだけが現行バージョンで再処理される
        assert_eq!(reprocessed[0].pipeline_version, new_pipeline.version());
        assert_eq!(reprocessed[0].assignments.len(), 1);
        assert_eq!(reprocessed[1].pipeline_version, new_pipeline.version());
    }

    #[test]
    fn report_write_failure_is_io_error() {
        struct Failing;
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut failing = Failing;
        assert!(failing.flush().is_ok());
        let err = write_unmatched_report(&mut failing, &[]).unwrap_err();
        assert!(matches!(err, PublishError::Io(_)));
    }
}
