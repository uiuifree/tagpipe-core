//! パイプライン骨格(§2)。② Normalize → ③ Extract → ④ Score(文脈フィルタ + 選抜)を
//! 1 レコード単位で貫通させる。
//!
//! [`Pipeline`] は共有可能(`Sync`)な純粋処理器であり、レコード単位の並列化
//! (rayon の `par_iter` 等)は呼び出し側の責務とする。
//! [`Pipeline::process`] が本番経路、[`Pipeline::explain`] は同一の判定を
//! 全ヒットの内訳([`crate::audit::ExplainReport`])付きで返す検証用経路。

use crate::audit::{
    EXPLAIN_CONTEXT_CHARS, ExplainReport, FieldExplain, FilterEventExplain, HitExplain, HitOutcome,
    RuleExplain, RuleOutcome,
};
use crate::dictionaries::{
    AxisConfig, ContextFilter, DictionarySet, FieldConfig, FilterAction, RuleTagDef,
    SelectionPolicy, validate_rule_tags,
};
use crate::error::DictionaryError;
use crate::extract::rule_engine::{Facts, RuleExpr};
use crate::extract::{MatchHit, Matcher};
use crate::models::RuleId;
use crate::models::{
    Assignment, Attribution, AxisId, ExtractedJob, FIELD_FACTS, FieldId, RawJob, TagId,
};
use crate::normalize::{NormalizeChain, NormalizedText};
use crate::publish;
use crate::score::context::{FilterEvent, FilterSet, expand_span_by_chars};
use crate::score::{self, Candidate};
use std::collections::{BTreeMap, BTreeSet};

/// パイプライン構築の入力一式。
///
/// フィールド追加はコンパイルエラーとして呼び出し側に伝わる(暗黙のデフォルトを持たない)。
pub struct PipelineConfig<'a> {
    /// 検証済みの辞書一式(軸 + keyword 型タグ)。
    pub dictionaries: &'a DictionarySet,
    /// 照合対象フィールドの宣言(欄 ID・基礎点、宣言順に走査)。
    /// 欄の集合と意味は呼び出し側が決め、core は欄を知らない。
    pub fields: &'a [FieldConfig],
    /// 表記ゆれ置換テーブル(§5.2 手順 3)。
    pub replacement_rules: &'a [crate::normalize::ReplacementRule],
    /// 文脈フィルタ(§4.4)。
    pub context_filters: &'a [ContextFilter],
    /// 軸ごとの rule 型タグ(§4.3 `type: rule`)。
    pub rule_tags: &'a [(AxisId, Vec<RuleTagDef>)],
    /// コード側バージョン(git hash 等)。
    pub code_version: &'a str,
}

/// コンパイル済み rule 型タグ。
struct CompiledRuleTag {
    axis: AxisId,
    tag: TagId,
    rule_id: RuleId,
    expr: RuleExpr,
}

/// rule 型タグ 1 件の評価結果(process / explain 共通の中間表現)。
struct RuleScan {
    axis: AxisId,
    tag: TagId,
    rule_id: RuleId,
    source: String,
    evaluated: String,
    result: Option<bool>,
}

/// 組み立て済みパイプライン。辞書からオートマトンと選抜設定を構築して保持する。
pub struct Pipeline {
    chain: NormalizeChain,
    matcher: Matcher,
    filters: FilterSet,
    rule_tags: Vec<CompiledRuleTag>,
    axes: Vec<AxisConfig>,
    /// 照合対象フィールドの宣言(宣言順に走査)。
    fields: Vec<FieldConfig>,
    /// 軸 → タグ → タグ個別の信頼度下限(個別指定を持つタグのみ保持)。
    tag_min_confidence: BTreeMap<AxisId, BTreeMap<TagId, f64>>,
    /// (軸, タグ) → 選抜で適用される信頼度下限(§5.4)。explain の判定用に構築時へ確定。
    /// 閾値が定まらない組(fail-closed で常に不選抜)は含まれない。
    applicable_min: BTreeMap<(AxisId, TagId), f64>,
    version: String,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("chain", &self.chain)
            .field("matcher", &self.matcher)
            .field("filters", &self.filters)
            .field("axes", &self.axes.len())
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// rule 型タグ由来の出自の信頼度。構造化値由来のため 1.0 固定。
const RULE_TAG_CONFIDENCE: f64 = 1.0;

/// 1 入力欄の走査結果(process / explain 共通の中間表現)。
/// `field_id` はパイプラインのフィールド宣言を借用し、出自の生成時のみ複製する。
struct ScannedField<'a> {
    field_id: &'a FieldId,
    collect_unmatched: bool,
    normalized: NormalizedText,
    hits: Vec<ScannedHit>,
}

/// 辞書ヒット 1 件 + 文脈フィルタ適用結果。
struct ScannedHit {
    hit: MatchHit,
    base_confidence: f64,
    events: Vec<FilterEvent>,
    rejected: bool,
    final_confidence: f64,
}

impl Pipeline {
    /// 構成一式([`PipelineConfig`])からパイプラインを組み立てる。
    ///
    /// # Errors
    ///
    /// フィールド宣言・置換テーブル・文脈フィルタ・rule 型タグの検証、オートマトン構築、
    /// 軸 ID の不整合は [`DictionaryError`] を返す。
    pub fn new(config: &PipelineConfig) -> Result<Self, DictionaryError> {
        let dicts = config.dictionaries;
        validate_fields(config.fields, dicts.axes())?;
        let chain = NormalizeChain::new(config.replacement_rules)?;
        let matcher = Matcher::build(dicts, &chain)?;
        for filter in config.context_filters {
            for axis in &filter.applies_to {
                if !dicts.axes().iter().any(|config| config.id == *axis) {
                    return Err(DictionaryError::Validation(format!(
                        "文脈フィルタ {} の applies_to に未宣言の軸: {axis}",
                        filter.id
                    )));
                }
            }
        }
        let filters = FilterSet::build(config.context_filters, &chain)?;
        let rule_tags = compile_rule_tags(dicts, config.rule_tags)?;
        let version = publish::pipeline_version(
            config.code_version,
            dicts,
            config.fields,
            config.replacement_rules,
            config.context_filters,
            config.rule_tags,
        );
        let mut tag_min_confidence: BTreeMap<AxisId, BTreeMap<TagId, f64>> = BTreeMap::new();
        let mut applicable_min: BTreeMap<(AxisId, TagId), f64> = BTreeMap::new();
        for (axis, tags) in dicts.iter_axes() {
            let entries: BTreeMap<TagId, f64> = tags
                .iter()
                .filter_map(|tag| tag.min_confidence.map(|min| (tag.id.clone(), min)))
                .collect();
            // 検証済み辞書では閾値は必ず定まるが、直構築の未検証設定では
            // None(fail-closed: 常に不選抜)になり得るため filter_map で除外する
            applicable_min.extend(tags.iter().filter_map(|tag| {
                let min = match axis.selection {
                    SelectionPolicy::TopN { .. } => axis.min_confidence,
                    SelectionPolicy::Threshold => tag.min_confidence.or(axis.min_confidence),
                };
                min.map(|min| ((axis.id.clone(), tag.id.clone()), min))
            }));
            if !entries.is_empty() {
                tag_min_confidence.insert(axis.id.clone(), entries);
            }
        }
        for compiled in &rule_tags {
            let min = dicts
                .axes()
                .iter()
                .find(|axis| axis.id == compiled.axis)
                .and_then(|axis| axis.min_confidence);
            if let Some(min) = min {
                applicable_min.insert((compiled.axis.clone(), compiled.tag.clone()), min);
            }
        }
        Ok(Self {
            chain,
            matcher,
            filters,
            rule_tags,
            axes: dicts.axes().to_vec(),
            fields: config.fields.to_vec(),
            tag_min_confidence,
            applicable_min,
            version,
        })
    }

    /// 辞書・コードのバージョン(§5.6)。出力の再処理判定に使う。
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// 1 レコードを正規化 → 照合 → 文脈フィルタ → 選抜し、出自付きの結果を返す。
    /// rule 型タグを使う場合は [`Pipeline::process_with_facts`] を使う。
    #[must_use]
    pub fn process(&self, raw: RawJob) -> ExtractedJob {
        self.process_with_facts(raw, &Facts::new())
    }

    /// 構造化値(ファクト)付きで 1 レコードを処理する。
    /// rule 型タグ(§4.3)は `facts` に対して評価され、成立時のみ付与される。
    #[must_use]
    pub fn process_with_facts(&self, raw: RawJob, facts: &Facts) -> ExtractedJob {
        let scanned = self.scan(&raw);
        let rule_scans = self.scan_rules(facts);
        let assignments = self.select_assignments(&scanned, &rule_scans);
        let unmatched = self.collect_unmatched(&scanned, &assignments);
        ExtractedJob {
            raw,
            assignments,
            unmatched,
            pipeline_version: self.version.clone(),
        }
    }

    /// [`Pipeline::process`] と同一の判定を、全ヒット(棄却分を含む)の内訳付きで返す。
    /// 辞書移行の検証・誤爆調査用(§5.8)。
    #[must_use]
    pub fn explain(&self, raw: &RawJob) -> ExplainReport {
        self.explain_with_facts(raw, &Facts::new())
    }

    /// 構造化値(ファクト)付きの explain。rule 型タグの評価内訳も含む。
    #[must_use]
    pub fn explain_with_facts(&self, raw: &RawJob, facts: &Facts) -> ExplainReport {
        let scanned = self.scan(raw);
        let rule_scans = self.scan_rules(facts);
        let assignments = self.select_assignments(&scanned, &rule_scans);
        let unmatched = self.collect_unmatched(&scanned, &assignments);
        let selected: BTreeSet<(AxisId, TagId)> = assignments
            .iter()
            .map(|assignment| (assignment.axis.clone(), assignment.tag.clone()))
            .collect();
        // 優先フィールド制限で選抜前に除外された候補(棄却理由の忠実な表示に使う、§5.8)
        let priority_dropped = self.priority_dropped(&scanned, &rule_scans);
        // タグ単位の候補信頼度(閾値未達か top_n 落ちかの判別に使う)
        let mut candidate_confidence: BTreeMap<(AxisId, TagId), f64> = BTreeMap::new();
        for field in &scanned {
            for scanned_hit in field.hits.iter().filter(|hit| !hit.rejected) {
                let key = (scanned_hit.hit.axis.clone(), scanned_hit.hit.tag.clone());
                let entry = candidate_confidence.entry(key).or_insert(f64::NEG_INFINITY);
                *entry = entry.max(scanned_hit.final_confidence);
            }
        }
        let fields = scanned
            .iter()
            .map(|field| {
                let text = field.normalized.text();
                FieldExplain {
                    field: field.field_id.clone(),
                    normalized_text: text.to_string(),
                    hits: field
                        .hits
                        .iter()
                        .map(|scanned_hit| {
                            self.explain_hit(
                                field.field_id,
                                scanned_hit,
                                text,
                                &selected,
                                &priority_dropped,
                                &candidate_confidence,
                            )
                        })
                        .collect(),
                }
            })
            .collect();
        let rules = rule_scans
            .into_iter()
            .map(|scan| {
                let outcome = match scan.result {
                    None => RuleOutcome::Unevaluable,
                    Some(false) => RuleOutcome::NotSatisfied,
                    Some(true) => {
                        if selected.contains(&(scan.axis.clone(), scan.tag.clone())) {
                            RuleOutcome::Assigned
                        } else {
                            let meets = self
                                .applicable_min(&scan.axis, &scan.tag)
                                .is_some_and(|min| RULE_TAG_CONFIDENCE >= min);
                            if meets {
                                RuleOutcome::NotSelected
                            } else {
                                RuleOutcome::BelowThreshold
                            }
                        }
                    }
                };
                RuleExplain {
                    axis: scan.axis,
                    tag: scan.tag,
                    rule_id: scan.rule_id,
                    rule: scan.source,
                    evaluated: scan.evaluated,
                    outcome,
                }
            })
            .collect();
        ExplainReport {
            assignments,
            fields,
            rules,
            unmatched,
            pipeline_version: self.version.clone(),
        }
    }

    /// rule 型タグを評価する(process / explain 共通)。
    fn scan_rules(&self, facts: &Facts) -> Vec<RuleScan> {
        self.rule_tags
            .iter()
            .map(|compiled| RuleScan {
                axis: compiled.axis.clone(),
                tag: compiled.tag.clone(),
                rule_id: compiled.rule_id.clone(),
                source: compiled.expr.source().to_string(),
                evaluated: compiled.expr.describe(facts),
                result: compiled.expr.evaluate(facts),
            })
            .collect()
    }

    /// `collect_unmatched: true` の軸で付与ゼロの場合、`collect_unmatched: true` を
    /// 宣言した欄([`FieldConfig`])から未知の候補表現を収集する
    /// (§5.4。Sudachi 導入まではサフィックス・ヒューリスティック)。
    fn collect_unmatched(
        &self,
        scanned: &[ScannedField<'_>],
        assignments: &[Assignment],
    ) -> Vec<String> {
        let mut collected = BTreeSet::new();
        for axis in self.axes.iter().filter(|axis| axis.collect_unmatched) {
            if assignments.iter().any(|a| a.axis == axis.id) {
                continue;
            }
            for field in scanned.iter().filter(|f| f.collect_unmatched) {
                for candidate in crate::queue::collect_candidates(
                    field.normalized.text(),
                    &axis.unmatched_suffixes,
                ) {
                    if !self.matcher.is_known_surface(&axis.id, &candidate) {
                        collected.insert(candidate);
                    }
                }
            }
        }
        collected.into_iter().collect()
    }

    /// 宣言済みフィールドを宣言順に走査し、辞書ヒットと文脈フィルタ適用結果を集める。
    /// 宣言外の欄([`RawJob::fields`] にあっても [`FieldConfig`] にない欄)は照合しない。
    fn scan(&self, raw: &RawJob) -> Vec<ScannedField<'_>> {
        let mut scanned = Vec::new();
        for field in &self.fields {
            let Some(content) = raw.fields.get(&field.id) else {
                continue;
            };
            let normalized = self.chain.normalize(content);
            let filter_matches = self.filters.scan(normalized.text());
            let base_confidence = field.base_confidence;
            let hits = self
                .matcher
                .find(normalized.text())
                .into_iter()
                .map(|hit| {
                    let events = self.filters.events_for_hit(
                        normalized.text(),
                        hit.span,
                        &hit.axis,
                        &filter_matches,
                    );
                    let rejected = events
                        .iter()
                        .any(|event| event.action == FilterAction::Reject);
                    let penalized = events
                        .iter()
                        .any(|event| event.action == FilterAction::Penalize);
                    let final_confidence = if penalized {
                        base_confidence * score::CONTEXT_PENALIZE_FACTOR
                    } else {
                        base_confidence
                    };
                    ScannedHit {
                        hit,
                        base_confidence,
                        events,
                        rejected,
                        final_confidence,
                    }
                })
                .collect();
            scanned.push(ScannedField {
                field_id: &field.id,
                collect_unmatched: field.collect_unmatched,
                normalized,
                hits,
            });
        }
        scanned
    }

    /// 走査結果と rule 評価から、軸ごとの選抜候補を束ねる(process / explain 共通)。
    fn candidates_by_axis(
        &self,
        scanned: &[ScannedField<'_>],
        rule_scans: &[RuleScan],
    ) -> BTreeMap<AxisId, Vec<Candidate>> {
        let mut grouped: BTreeMap<(AxisId, TagId), Vec<Attribution>> = BTreeMap::new();
        // rule 型タグ: 条件成立時のみ、構造化値由来(信頼度 1.0 固定)の出自として合流する
        for scan in rule_scans.iter().filter(|scan| scan.result == Some(true)) {
            grouped
                .entry((scan.axis.clone(), scan.tag.clone()))
                .or_default()
                .push(Attribution {
                    field: FieldId(FIELD_FACTS.to_string()),
                    span: (0, 0),
                    matched_surface: scan.evaluated.clone(),
                    rule_id: scan.rule_id.clone(),
                    confidence: RULE_TAG_CONFIDENCE,
                    context_filters: Vec::new(),
                });
        }
        for field in scanned {
            for scanned_hit in field.hits.iter().filter(|hit| !hit.rejected) {
                let hit = &scanned_hit.hit;
                // 軸の match_fields 限定(非空なら列挙欄のヒットのみ候補にする)
                if !self.axis_accepts_field(&hit.axis, field.field_id) {
                    continue;
                }
                let mut applied: Vec<_> = scanned_hit
                    .events
                    .iter()
                    .filter(|event| event.action == FilterAction::Penalize)
                    .map(|event| event.filter_id.clone())
                    .collect();
                applied.dedup();
                grouped
                    .entry((hit.axis.clone(), hit.tag.clone()))
                    .or_default()
                    .push(Attribution {
                        field: field.field_id.clone(),
                        span: hit.span,
                        matched_surface: hit.surface.clone(),
                        rule_id: hit.rule.clone(),
                        confidence: scanned_hit.final_confidence,
                        context_filters: applied,
                    });
            }
        }
        let mut by_axis: BTreeMap<AxisId, Vec<Candidate>> = BTreeMap::new();
        for ((axis_id, tag_id), attributions) in grouped {
            let tag_min = self
                .tag_min_confidence
                .get(&axis_id)
                .and_then(|tags| tags.get(&tag_id))
                .copied();
            by_axis.entry(axis_id).or_default().push(Candidate {
                tag: tag_id,
                tag_min_confidence: tag_min,
                attributions,
            });
        }
        by_axis
    }

    /// 走査結果から選抜を行い、確定した付与を返す(process / explain 共通)。
    fn select_assignments(
        &self,
        scanned: &[ScannedField<'_>],
        rule_scans: &[RuleScan],
    ) -> Vec<Assignment> {
        let mut by_axis = self.candidates_by_axis(scanned, rule_scans);
        let mut assignments: Vec<Assignment> = Vec::new();
        for axis in &self.axes {
            if let Some(candidates) = by_axis.remove(&axis.id) {
                assignments.extend(score::select(axis, candidates));
            }
        }
        assignments
    }

    /// 軸が指定フィールドのヒットを候補にするか(`match_fields` の限定判定)。
    /// 限定が空の軸(および未知の軸)は全宣言フィールドを対象にする。
    fn axis_accepts_field(&self, axis_id: &AxisId, field_id: &FieldId) -> bool {
        self.axes
            .iter()
            .find(|axis| axis.id == *axis_id)
            .is_none_or(|axis| axis.match_fields.is_empty() || axis.match_fields.contains(field_id))
    }

    /// 優先フィールド制限で選抜前に除外された (軸, タグ) の集合(explain の判定内訳用)。
    /// 除外判定は [`score::priority_excluded`] に一元化されており、
    /// [`Pipeline::select_assignments`] と同一の意味論で判定される。
    fn priority_dropped(
        &self,
        scanned: &[ScannedField<'_>],
        rule_scans: &[RuleScan],
    ) -> BTreeSet<(AxisId, TagId)> {
        let by_axis = self.candidates_by_axis(scanned, rule_scans);
        self.axes
            .iter()
            .filter_map(|axis| by_axis.get(&axis.id).map(|candidates| (axis, candidates)))
            .flat_map(|(axis, candidates)| {
                score::priority_excluded(axis, candidates)
                    .into_iter()
                    .map(|tag| (axis.id.clone(), tag))
            })
            .collect()
    }

    /// ヒット 1 件分の explain エントリを組み立てる。
    fn explain_hit(
        &self,
        field_id: &FieldId,
        scanned_hit: &ScannedHit,
        text: &str,
        selected: &BTreeSet<(AxisId, TagId)>,
        priority_dropped: &BTreeSet<(AxisId, TagId)>,
        candidate_confidence: &BTreeMap<(AxisId, TagId), f64>,
    ) -> HitExplain {
        let hit = &scanned_hit.hit;
        let key = (hit.axis.clone(), hit.tag.clone());
        let outcome = if !self.axis_accepts_field(&hit.axis, field_id) {
            // 軸の match_fields 限定により、この欄のヒットはそもそも候補にならない
            HitOutcome::FieldFiltered
        } else if scanned_hit.rejected {
            HitOutcome::RejectedByFilter
        } else if selected.contains(&key) {
            HitOutcome::Assigned
        } else if priority_dropped.contains(&key) {
            // 優先フィールド制限は閾値判定より前に適用される(select と同順)
            HitOutcome::PriorityFiltered
        } else {
            let confidence = candidate_confidence
                .get(&key)
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            let meets = self
                .applicable_min(&hit.axis, &hit.tag)
                .is_some_and(|min| confidence >= min);
            if meets {
                HitOutcome::NotSelected
            } else {
                HitOutcome::BelowThreshold
            }
        };
        let (snippet_start, snippet_end) =
            expand_span_by_chars(text, hit.span, EXPLAIN_CONTEXT_CHARS);
        HitExplain {
            axis: hit.axis.clone(),
            tag: hit.tag.clone(),
            rule_id: hit.rule.clone(),
            span: hit.span,
            matched_surface: hit.surface.clone(),
            context_snippet: text[snippet_start..snippet_end].to_string(),
            base_confidence: scanned_hit.base_confidence,
            filter_events: scanned_hit
                .events
                .iter()
                .map(|event| FilterEventExplain {
                    filter_id: event.filter_id.clone(),
                    action: event.action,
                    matched_pattern: event.matched_pattern.clone(),
                    span: event.span,
                })
                .collect(),
            final_confidence: (!scanned_hit.rejected).then_some(scanned_hit.final_confidence),
            outcome,
        }
    }

    /// (軸, タグ) に適用される信頼度下限(§5.4 の選抜ポリシーに準拠、構築時に確定)。
    fn applicable_min(&self, axis_id: &AxisId, tag_id: &TagId) -> Option<f64> {
        self.applicable_min
            .get(&(axis_id.clone(), tag_id.clone()))
            .copied()
    }
}

/// rule 型タグを検証してコンパイルする。
fn compile_rule_tags(
    dicts: &DictionarySet,
    rule_tags: &[(AxisId, Vec<RuleTagDef>)],
) -> Result<Vec<CompiledRuleTag>, DictionaryError> {
    let mut seen_axes = BTreeSet::new();
    let mut compiled = Vec::new();
    for (axis_id, tags) in rule_tags {
        if !seen_axes.insert(axis_id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "rule 型タグの軸が重複指定: {axis_id}"
            )));
        }
        let Some((_, keyword_tags)) = dicts.iter_axes().find(|(axis, _)| axis.id == *axis_id)
        else {
            return Err(DictionaryError::Validation(format!(
                "rule 型タグに未宣言の軸: {axis_id}"
            )));
        };
        validate_rule_tags(tags)?;
        for tag in tags {
            if keyword_tags.iter().any(|keyword| keyword.id == tag.id) {
                return Err(DictionaryError::Validation(format!(
                    "軸 {axis_id}: rule 型タグ {} が keyword 型タグと ID 重複",
                    tag.id
                )));
            }
            if !tag.enabled {
                continue;
            }
            let expr = RuleExpr::parse(&tag.rule)?;
            compiled.push(CompiledRuleTag {
                axis: axis_id.clone(),
                tag: tag.id.clone(),
                rule_id: RuleId(format!("rule:{}", tag.id)),
                expr,
            });
        }
    }
    Ok(compiled)
}

/// フィールド宣言と、各軸の優先フィールド参照の検証。
fn validate_fields(fields: &[FieldConfig], axes: &[AxisConfig]) -> Result<(), DictionaryError> {
    if fields.is_empty() {
        return Err(DictionaryError::Validation(
            "照合対象フィールドが 1 つも宣言されていません".to_string(),
        ));
    }
    let mut seen = BTreeSet::new();
    for field in fields {
        if field.id.0.is_empty() {
            return Err(DictionaryError::Validation(
                "フィールド ID が空です".to_string(),
            ));
        }
        if !seen.insert(field.id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "フィールド ID が重複: {}",
                field.id
            )));
        }
        if field.id.0 == FIELD_FACTS {
            return Err(DictionaryError::Validation(format!(
                "フィールド ID {FIELD_FACTS} は rule 型タグの出自用に予約されています"
            )));
        }
        crate::dictionaries::validate_confidence(
            field.base_confidence,
            &format!("フィールド {}: base_confidence", field.id),
        )?;
    }
    for axis in axes {
        if let Some(priority) = &axis.priority_field
            && !seen.contains(priority)
        {
            return Err(DictionaryError::Validation(format!(
                "軸 {} の priority_field が未宣言のフィールド: {priority}",
                axis.id
            )));
        }
        let mut listed = BTreeSet::new();
        for field in &axis.match_fields {
            if !seen.contains(field) {
                return Err(DictionaryError::Validation(format!(
                    "軸 {} の match_fields に未宣言のフィールド: {field}",
                    axis.id
                )));
            }
            if !listed.insert(field.clone()) {
                return Err(DictionaryError::Validation(format!(
                    "軸 {} の match_fields にフィールドが重複: {field}",
                    axis.id
                )));
            }
        }
        if let Some(priority) = &axis.priority_field
            && !axis.match_fields.is_empty()
            && !axis.match_fields.contains(priority)
        {
            return Err(DictionaryError::Validation(format!(
                "軸 {} の priority_field({priority})が match_fields に含まれていません",
                axis.id
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dictionaries::SelectionPolicy;
    use crate::models::RuleId;
    use crate::normalize::ReplacementRule;
    use crate::testutil::{axis, field_configs, raw_job, synonym, tag};

    fn field_id(id: &str) -> FieldId {
        FieldId(id.to_string())
    }

    fn sample_dicts() -> DictionarySet {
        let mut strict_tag = tag("v_strict", "厳格", vec![synonym("在宅", "s_020")]);
        strict_tag.min_confidence = Some(0.95);
        DictionarySet::new(
            vec![
                axis("role", SelectionPolicy::TopN { max_count: 2 }, Some(0.7)),
                axis("venue", SelectionPolicy::Threshold, Some(0.7)),
            ],
            vec![
                (
                    AxisId("role".to_string()),
                    vec![
                        tag(
                            "r_engineer",
                            "エンジニア",
                            vec![synonym("エンジニア", "s_001")],
                        ),
                        tag(
                            "r_manager",
                            "マネジャー",
                            vec![synonym("マネジャー", "s_002")],
                        ),
                        tag("r_writer", "ライター", vec![synonym("ライター", "s_003")]),
                    ],
                ),
                (
                    AxisId("venue".to_string()),
                    vec![
                        tag("v_office", "オフィス", vec![synonym("オフィス", "s_010")]),
                        strict_tag,
                    ],
                ),
            ],
        )
        .unwrap()
    }

    fn reject_filter() -> ContextFilter {
        ContextFilter {
            id: RuleId("ctx_negation".to_string()),
            patterns: vec!["ではありません".to_string(), "ご遠慮".to_string()],
            action: FilterAction::Reject,
            applies_to: Vec::new(),
            window_chars: None,
        }
    }

    fn penalize_filter() -> ContextFilter {
        ContextFilter {
            id: RuleId("ctx_welcome".to_string()),
            patterns: vec!["歓迎".to_string()],
            action: FilterAction::Penalize,
            applies_to: vec![AxisId("role".to_string())],
            window_chars: None,
        }
    }

    fn build(
        dicts: &DictionarySet,
        rules: &[ReplacementRule],
        filters: &[ContextFilter],
        rule_tags: &[(AxisId, Vec<RuleTagDef>)],
    ) -> Result<Pipeline, DictionaryError> {
        Pipeline::new(&PipelineConfig {
            dictionaries: dicts,
            fields: &field_configs(),
            replacement_rules: rules,
            context_filters: filters,
            rule_tags,
            code_version: "test-code",
        })
    }

    /// フィールド宣言だけ差し替えてパイプラインを組み立てる(検証テスト用)。
    fn build_with_fields(
        dicts: &DictionarySet,
        fields: &[FieldConfig],
    ) -> Result<Pipeline, DictionaryError> {
        Pipeline::new(&PipelineConfig {
            dictionaries: dicts,
            fields,
            replacement_rules: &[],
            context_filters: &[],
            rule_tags: &[],
            code_version: "test-code",
        })
    }

    fn pipeline() -> Pipeline {
        build(&sample_dicts(), &[], &[], &[]).unwrap()
    }

    fn filtered_pipeline() -> Pipeline {
        build(
            &sample_dicts(),
            &[],
            &[reject_filter(), penalize_filter()],
            &[],
        )
        .unwrap()
    }

    #[test]
    fn debug_output_summarizes_pipeline() {
        let rendered = format!("{:?}", pipeline());
        assert!(rendered.contains("Pipeline"));
        assert!(rendered.contains("axes: 2"));
        assert!(rendered.contains("test-code+dict-"));
    }

    #[test]
    fn version_embeds_code_version() {
        assert!(pipeline().version().starts_with("test-code+dict-"));
    }

    #[test]
    fn process_assigns_from_multiple_fields_and_merges_attributions() {
        let job = raw_job(
            "エンジニア募集",
            Some("エンジニア"),
            Some("オフィス"),
            "オフィスで働くエンジニア。",
        );
        let result = pipeline().process(job);
        assert_eq!(result.assignments.len(), 2);

        let role = &result.assignments[0];
        assert_eq!(role.axis.0, "role");
        assert_eq!(role.tag.0, "r_engineer");
        // title + job + body の 3 出自が 1 付与に束ねられる
        assert_eq!(role.attributions.len(), 3);
        let fields: Vec<&FieldId> = role.attributions.iter().map(|a| &a.field).collect();
        assert_eq!(
            fields,
            vec![&field_id("title"), &field_id("job"), &field_id("body")]
        );
        assert!((role.attributions[1].confidence - 1.0).abs() < f64::EPSILON);
        assert!(role.attributions[0].context_filters.is_empty());

        let venue = &result.assignments[1];
        assert_eq!(venue.axis.0, "venue");
        assert_eq!(venue.tag.0, "v_office");
        assert_eq!(venue.attributions.len(), 2);
    }

    #[test]
    fn process_records_span_and_surface_of_normalized_text() {
        let job = raw_job("  ｴﾝｼﾞﾆｱ募集 ", None, None, "");
        let result = pipeline().process(job);
        assert_eq!(result.assignments.len(), 1);
        let attribution = &result.assignments[0].attributions[0];
        // 正規化後テキスト「エンジニア募集」内の位置
        assert_eq!(attribution.span, (0, "エンジニア".len()));
        assert_eq!(attribution.matched_surface, "エンジニア");
        assert_eq!(attribution.rule_id.0, "s_001");
    }

    #[test]
    fn top_n_limits_role_axis_to_max_count() {
        let job = raw_job("エンジニア・マネジャー・ライター募集", None, None, "");
        let result = pipeline().process(job);
        let roles: Vec<&str> = result
            .assignments
            .iter()
            .filter(|a| a.axis.0 == "role")
            .map(|a| a.tag.0.as_str())
            .collect();
        // 3 職相当が同点 0.9 → タグ ID 昇順で 2 件に打ち切り
        assert_eq!(roles, vec!["r_engineer", "r_manager"]);
    }

    #[test]
    fn body_only_hit_below_threshold_is_not_assigned() {
        let job = raw_job("タイトル", None, None, "オフィス勤務です。");
        let result = pipeline().process(job);
        // Body 基礎点 0.6 < 閾値 0.7 → 付与しない(精度優先)
        assert!(result.assignments.is_empty());
    }

    #[test]
    fn per_tag_min_confidence_beats_axis_threshold() {
        let job = raw_job("在宅勤務", None, None, "");
        let result = pipeline().process(job);
        // Title 0.9 は軸閾値 0.7 を超えるが、タグ個別 0.95 に届かず棄却
        assert!(result.assignments.is_empty());

        let job = raw_job("タイトル", None, Some("在宅"), "");
        let result = pipeline().process(job);
        assert_eq!(result.assignments.len(), 1);
        assert_eq!(result.assignments[0].tag.0, "v_strict");
    }

    #[test]
    fn replacement_rules_flow_into_matching_and_version() {
        let rules = vec![ReplacementRule {
            from: "マネジャ".to_string(),
            to: "マネジャー".to_string(),
        }];
        let with_rules = build(&sample_dicts(), &rules, &[], &[]).unwrap();
        let job = raw_job("マネジャ募集", None, None, "");
        let result = with_rules.process(job);
        assert_eq!(result.assignments.len(), 1);
        assert_eq!(result.assignments[0].tag.0, "r_manager");
        assert_ne!(with_rules.version(), pipeline().version());
    }

    #[test]
    fn invalid_rules_fail_pipeline_construction() {
        let rules = vec![ReplacementRule {
            from: String::new(),
            to: "x".to_string(),
        }];
        assert!(build(&sample_dicts(), &rules, &[], &[]).is_err());
    }

    #[test]
    fn process_keeps_raw_and_version_and_empty_unmatched() {
        let job = raw_job("エンジニア", None, None, "");
        let pipeline = pipeline();
        let result = pipeline.process(job);
        assert_eq!(result.raw.external_id, "J001");
        assert_eq!(result.pipeline_version, pipeline.version());
        assert!(result.unmatched.is_empty());
    }

    // ---- 文脈フィルタ(§4.4) ----

    #[test]
    fn reject_filter_drops_hit_entirely() {
        let job = raw_job("マネジャーの求人ではありません", None, None, "");
        let result = filtered_pipeline().process(job);
        assert!(result.assignments.is_empty());
    }

    #[test]
    fn penalize_filter_drops_hit_below_threshold() {
        // Title 0.9 × 0.3 = 0.27 < 0.7 → 付与しない
        let job = raw_job("マネジャー資格歓迎", None, None, "");
        let result = filtered_pipeline().process(job);
        assert!(result.assignments.is_empty());
    }

    #[test]
    fn penalize_filter_respects_applies_to() {
        // ctx_welcome は role 軸のみ対象 → venue 軸のヒットは減点されない
        let job = raw_job("オフィス勤務歓迎", None, None, "");
        let result = filtered_pipeline().process(job);
        assert_eq!(result.assignments.len(), 1);
        assert_eq!(result.assignments[0].tag.0, "v_office");
    }

    #[test]
    fn penalized_attribution_records_filter_id() {
        // JobField(1.0)で選抜されつつ、Body ヒットは歓迎文脈で減点されて出自に記録される
        let job = raw_job(
            "タイトル",
            Some("エンジニア"),
            None,
            "エンジニア経験者歓迎。",
        );
        let result = filtered_pipeline().process(job);
        assert_eq!(result.assignments.len(), 1);
        let attributions = &result.assignments[0].attributions;
        assert_eq!(attributions.len(), 2);
        let body = attributions
            .iter()
            .find(|a| a.field == field_id("body"))
            .unwrap();
        // body 基礎点 0.6(field_configs)× penalize 係数
        assert!((body.confidence - 0.6 * score::CONTEXT_PENALIZE_FACTOR).abs() < f64::EPSILON);
        assert_eq!(
            body.context_filters,
            vec![RuleId("ctx_welcome".to_string())]
        );
    }

    #[test]
    fn filter_with_unknown_axis_fails_construction() {
        let mut bad = penalize_filter();
        bad.applies_to = vec![AxisId("ghost".to_string())];
        let err = build(&sample_dicts(), &[], &[bad], &[]).unwrap_err();
        assert!(err.to_string().contains("未宣言の軸"));
    }

    #[test]
    fn matcher_build_failure_fails_pipeline_construction() {
        // 全同義語が無効 → 照合パターンゼロで Matcher 構築に失敗する
        let mut disabled = tag("t1", "T1", vec![synonym("エンジニア", "s_001")]);
        disabled.enabled = false;
        let dicts = DictionarySet::new(
            vec![crate::testutil::axis(
                "role",
                SelectionPolicy::TopN { max_count: 1 },
                Some(0.7),
            )],
            vec![(AxisId("role".to_string()), vec![disabled])],
        )
        .unwrap();
        let err = build(&dicts, &[], &[], &[]).unwrap_err();
        assert!(err.to_string().contains("有効な照合パターン"));
    }

    #[test]
    fn filter_build_failure_fails_pipeline_construction() {
        // パターンが正規化後に空 → FilterSet 構築に失敗する
        let blank = ContextFilter {
            id: RuleId("ctx_blank".to_string()),
            patterns: vec!["　 ".to_string()],
            action: FilterAction::Reject,
            applies_to: Vec::new(),
            window_chars: None,
        };
        let err = build(&sample_dicts(), &[], &[blank], &[]).unwrap_err();
        assert!(err.to_string().contains("正規化後に空"));
    }

    #[test]
    fn context_filters_change_pipeline_version() {
        assert_ne!(pipeline().version(), filtered_pipeline().version());
    }

    // ---- フィールド宣言の検証 ----

    fn field_config(id: &str, base_confidence: f64) -> FieldConfig {
        FieldConfig {
            id: field_id(id),
            base_confidence,
            collect_unmatched: false,
        }
    }

    #[test]
    fn empty_fields_fail_pipeline_construction() {
        let err = build_with_fields(&sample_dicts(), &[]).unwrap_err();
        assert!(err.to_string().contains("フィールドが 1 つも"));
    }

    #[test]
    fn duplicate_field_id_fails_pipeline_construction() {
        let fields = vec![field_config("title", 0.9), field_config("title", 0.8)];
        let err = build_with_fields(&sample_dicts(), &fields).unwrap_err();
        assert!(err.to_string().contains("フィールド ID が重複"));
    }

    #[test]
    fn reserved_facts_field_id_fails_pipeline_construction() {
        let fields = vec![field_config(FIELD_FACTS, 1.0)];
        let err = build_with_fields(&sample_dicts(), &fields).unwrap_err();
        assert!(err.to_string().contains("予約"));
    }

    #[test]
    fn out_of_range_base_confidence_fails_pipeline_construction() {
        for bad in [-0.1, 1.5, f64::NAN, f64::INFINITY] {
            let fields = vec![field_config("title", bad)];
            let err = build_with_fields(&sample_dicts(), &fields).unwrap_err();
            assert!(err.to_string().contains("base_confidence は 0.0..=1.0"));
        }
    }

    #[test]
    fn empty_field_id_fails_pipeline_construction() {
        let fields = vec![field_config("", 0.5)];
        let err = build_with_fields(&sample_dicts(), &fields).unwrap_err();
        assert!(err.to_string().contains("フィールド ID が空"));
    }

    #[test]
    fn undeclared_priority_field_fails_pipeline_construction() {
        let mut ghost = axis("role", SelectionPolicy::TopN { max_count: 1 }, Some(0.7));
        ghost.priority_field = Some(field_id("ghost"));
        let dicts = DictionarySet::new(
            vec![ghost],
            vec![(
                AxisId("role".to_string()),
                vec![tag(
                    "r_engineer",
                    "エンジニア",
                    vec![synonym("エンジニア", "s_001")],
                )],
            )],
        )
        .unwrap();
        let err = build_with_fields(&dicts, &field_configs()).unwrap_err();
        assert!(err.to_string().contains("priority_field が未宣言"));
    }

    #[test]
    fn undeclared_raw_field_is_not_scanned() {
        // 宣言外の欄(RawJob.fields にだけある欄)は照合されず出自にもならない
        let mut job = raw_job("タイトル", None, None, "");
        job.fields
            .insert(field_id("memo"), "エンジニア".to_string());
        let result = pipeline().process(job);
        assert!(result.assignments.is_empty());
    }

    // ---- 優先フィールド(§4.0)のパイプライン貫通 ----

    /// 優先フィールド facility 付きの 1 軸(threshold)+ 2 タグのセット。
    fn priority_dicts() -> DictionarySet {
        let mut venue = axis("venue", SelectionPolicy::Threshold, Some(0.7));
        venue.priority_field = Some(field_id("facility"));
        DictionarySet::new(
            vec![venue],
            vec![(
                AxisId("venue".to_string()),
                vec![
                    tag("v_factory", "工場", vec![synonym("工場", "s_101")]),
                    tag("v_office", "オフィス", vec![synonym("オフィス", "s_102")]),
                ],
            )],
        )
        .unwrap()
    }

    #[test]
    fn priority_field_suppresses_other_field_candidates_through_pipeline() {
        let pipeline = build(&priority_dicts(), &[], &[], &[]).unwrap();
        // facility 欄に工場、title 欄にオフィス(0.9 ≥ 0.7 で単独なら付与される)
        let job = raw_job("オフィス", None, Some("工場"), "");
        let result = pipeline.process(job.clone());
        let tags: Vec<&str> = result
            .assignments
            .iter()
            .map(|a| a.tag.0.as_str())
            .collect();
        assert_eq!(tags, vec!["v_factory"]);

        // explain では優先フィールド除外が閾値未達・top_n 落ちと区別して表示される
        let report = pipeline.explain(&job);
        let title = report
            .fields
            .iter()
            .find(|field| field.field == field_id("title"))
            .unwrap();
        assert_eq!(title.hits[0].outcome, HitOutcome::PriorityFiltered);
        let facility = report
            .fields
            .iter()
            .find(|field| field.field == field_id("facility"))
            .unwrap();
        assert_eq!(facility.hits[0].outcome, HitOutcome::Assigned);

        // facility 欄にヒットがなければフォールバックして title 由来が付与される
        let fallback = pipeline.process(raw_job("オフィス", None, None, ""));
        let tags: Vec<&str> = fallback
            .assignments
            .iter()
            .map(|a| a.tag.0.as_str())
            .collect();
        assert_eq!(tags, vec!["v_office"]);
    }

    #[test]
    fn priority_field_keeps_rule_tag_assignments_through_pipeline() {
        // 優先フィールドにキーワードヒットがあっても rule 型タグ(facts 出自)は落ちない
        let rules = vec![(
            AxisId("venue".to_string()),
            vec![rule_tag("v_large", "headcount >= 100")],
        )];
        let pipeline = build(&priority_dicts(), &[], &[], &rules).unwrap();
        let job = raw_job("タイトル", None, Some("工場"), "");
        let result = pipeline.process_with_facts(job, &facts(&[("headcount", 150.0)]));
        let tags: Vec<&str> = result
            .assignments
            .iter()
            .map(|a| a.tag.0.as_str())
            .collect();
        assert_eq!(tags, vec!["v_factory", "v_large"]);
    }

    // ---- 照合対象限定(match_fields、§4.0)のパイプライン貫通 ----

    /// facility 欄のみを照合する 1 軸(threshold)のセット。
    fn restricted_dicts() -> DictionarySet {
        let mut work_style = axis("work_style", SelectionPolicy::Threshold, Some(0.6));
        work_style.match_fields = vec![field_id("facility")];
        DictionarySet::new(
            vec![work_style],
            vec![(
                AxisId("work_style".to_string()),
                vec![tag("w_fulltime", "常勤", vec![synonym("常勤", "s_201")])],
            )],
        )
        .unwrap()
    }

    #[test]
    fn match_fields_limits_axis_to_listed_fields() {
        let pipeline = build(&restricted_dicts(), &[], &[], &[]).unwrap();
        // 列挙欄(facility)のヒットだけが候補になり、title・body のヒットは出自にもならない
        let job = raw_job("常勤スタッフ募集", None, Some("常勤"), "常勤の職場です。");
        let result = pipeline.process(job.clone());
        assert_eq!(result.assignments.len(), 1);
        let fields: Vec<&str> = result.assignments[0]
            .attributions
            .iter()
            .map(|attribution| attribution.field.0.as_str())
            .collect();
        assert_eq!(fields, vec!["facility"]);

        // explain では対象外フィールドのヒットとして区別される
        let report = pipeline.explain(&job);
        let title = report
            .fields
            .iter()
            .find(|field| field.field == field_id("title"))
            .unwrap();
        assert_eq!(title.hits[0].outcome, HitOutcome::FieldFiltered);

        // 列挙欄にヒットが無ければ何も付与されない(他欄へフォールバックしない)
        let no_field =
            pipeline.process(raw_job("常勤スタッフ募集", None, None, "常勤の職場です。"));
        assert!(no_field.assignments.is_empty());
    }

    #[test]
    fn match_fields_validation_fails_fast() {
        let tags = |id: &str| {
            vec![(
                AxisId(id.to_string()),
                vec![tag("t_only", "タグ", vec![synonym("表層", "s_301")])],
            )]
        };
        // 未宣言フィールドの列挙
        let mut ghost = axis("a", SelectionPolicy::Threshold, Some(0.6));
        ghost.match_fields = vec![field_id("ghost")];
        let dicts = DictionarySet::new(vec![ghost], tags("a")).unwrap();
        let err = build_with_fields(&dicts, &field_configs()).unwrap_err();
        assert!(err.to_string().contains("match_fields に未宣言"));
        // 列挙の重複
        let mut duplicated = axis("a", SelectionPolicy::Threshold, Some(0.6));
        duplicated.match_fields = vec![field_id("title"), field_id("title")];
        let dicts = DictionarySet::new(vec![duplicated], tags("a")).unwrap();
        let err = build_with_fields(&dicts, &field_configs()).unwrap_err();
        assert!(err.to_string().contains("match_fields にフィールドが重複"));
        // priority_field が match_fields に含まれない矛盾設定
        let mut conflicted = axis("a", SelectionPolicy::Threshold, Some(0.6));
        conflicted.priority_field = Some(field_id("title"));
        conflicted.match_fields = vec![field_id("body")];
        let dicts = DictionarySet::new(vec![conflicted], tags("a")).unwrap();
        let err = build_with_fields(&dicts, &field_configs()).unwrap_err();
        assert!(err.to_string().contains("match_fields に含まれていません"));
    }

    // ---- explain(§5.8) ----

    #[test]
    fn explain_reports_all_outcomes() {
        let pipeline = filtered_pipeline();
        // Title: エンジニア/マネジャー/ライター 同点 → top_n 2 でライター落ち
        // Body: オフィス 0.6 → 閾値未達
        let job = raw_job(
            "エンジニア・マネジャー・ライター募集",
            None,
            None,
            "オフィスもあります。",
        );
        let report = pipeline.explain(&job);
        assert_eq!(report.pipeline_version, pipeline.version());
        // process と同一の付与結果
        assert_eq!(
            report.assignments.len(),
            pipeline.process(job).assignments.len()
        );

        let title = &report.fields[0];
        assert_eq!(title.field, field_id("title"));
        let outcomes: Vec<HitOutcome> = title.hits.iter().map(|hit| hit.outcome).collect();
        assert_eq!(
            outcomes,
            vec![
                HitOutcome::Assigned,
                HitOutcome::Assigned,
                HitOutcome::NotSelected
            ]
        );
        assert!(title.hits[0].filter_events.is_empty());
        assert_eq!(title.hits[0].final_confidence, Some(0.9));

        let body = &report.fields[1];
        assert_eq!(body.field, field_id("body"));
        assert_eq!(body.hits[0].outcome, HitOutcome::BelowThreshold);
        // 文脈スニペットに周辺テキストが入る
        assert!(body.hits[0].context_snippet.contains("オフィスもあります"));
    }

    #[test]
    fn explain_reports_rejected_hits_with_filter_events() {
        let pipeline = filtered_pipeline();
        let job = raw_job("マネジャーの求人ではありません", None, None, "");
        let report = pipeline.explain(&job);
        assert!(report.assignments.is_empty());
        let hit = &report.fields[0].hits[0];
        assert_eq!(hit.outcome, HitOutcome::RejectedByFilter);
        assert_eq!(hit.final_confidence, None);
        assert_eq!(hit.filter_events.len(), 1);
        assert_eq!(hit.filter_events[0].filter_id.0, "ctx_negation");
        assert_eq!(hit.filter_events[0].matched_pattern, "ではありません");
    }

    // ---- rule 型タグ(§4.3 / §5.3) ----

    fn rule_tag(id: &str, rule: &str) -> RuleTagDef {
        RuleTagDef {
            id: TagId(id.to_string()),
            label: id.to_string(),
            rule: rule.to_string(),
            enabled: true,
        }
    }

    fn venue_rules(tags: Vec<RuleTagDef>) -> Vec<(AxisId, Vec<RuleTagDef>)> {
        vec![(AxisId("venue".to_string()), tags)]
    }

    fn facts(entries: &[(&str, f64)]) -> Facts {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_string(), *value))
            .collect()
    }

    #[test]
    fn rule_tag_fires_only_when_facts_satisfy_it() {
        let rules = venue_rules(vec![rule_tag("v_large", "headcount >= 100")]);
        let pipeline = build(&sample_dicts(), &[], &[], &rules).unwrap();
        let job = raw_job("タイトル", None, None, "");

        // 条件成立 → 構造化値由来(信頼度 1.0)の出自付きで付与
        let result = pipeline.process_with_facts(job.clone(), &facts(&[("headcount", 150.0)]));
        assert_eq!(result.assignments.len(), 1);
        let assignment = &result.assignments[0];
        assert_eq!(assignment.tag.0, "v_large");
        let attribution = &assignment.attributions[0];
        assert_eq!(attribution.field, field_id(FIELD_FACTS));
        assert_eq!(attribution.span, (0, 0));
        assert_eq!(attribution.rule_id.0, "rule:v_large");
        assert!(attribution.matched_surface.contains("headcount(150)"));
        assert!((attribution.confidence - 1.0).abs() < f64::EPSILON);

        // 条件不成立・ファクト欠落(process はファクトなし)→ 付与しない
        assert!(
            pipeline
                .process_with_facts(job.clone(), &facts(&[("headcount", 50.0)]))
                .assignments
                .is_empty()
        );
        assert!(pipeline.process(job).assignments.is_empty());
    }

    #[test]
    fn rule_tags_compete_in_top_n_selection() {
        // top_n(max_count=1)の role 軸に rule 型タグ 2 件 → 同点 1.0 はタグ ID 昇順
        let rules = vec![(
            AxisId("role".to_string()),
            vec![rule_tag("r_a", "x >= 1"), rule_tag("r_b", "x >= 1")],
        )];
        let mut role_top1 =
            crate::testutil::axis("role", SelectionPolicy::TopN { max_count: 1 }, Some(0.7));
        role_top1.collect_unmatched = false;
        let dicts = DictionarySet::new(
            vec![role_top1],
            vec![(
                AxisId("role".to_string()),
                vec![tag(
                    "r_engineer",
                    "エンジニア",
                    vec![synonym("エンジニア", "s_001")],
                )],
            )],
        )
        .unwrap();
        let pipeline = build(&dicts, &[], &[], &rules).unwrap();
        let report = pipeline
            .explain_with_facts(&raw_job("タイトル", None, None, ""), &facts(&[("x", 1.0)]));
        assert_eq!(report.assignments.len(), 1);
        assert_eq!(report.assignments[0].tag.0, "r_a");
        let outcomes: Vec<RuleOutcome> = report.rules.iter().map(|r| r.outcome).collect();
        assert_eq!(
            outcomes,
            vec![RuleOutcome::Assigned, RuleOutcome::NotSelected]
        );
    }

    #[test]
    fn rule_explain_reports_all_outcomes() {
        let rules = venue_rules(vec![
            rule_tag("v_large", "headcount >= 100"),
            rule_tag("v_small", "headcount < 10"),
            rule_tag("v_remote", "remote_days >= 3"),
        ]);
        let pipeline = build(&sample_dicts(), &[], &[], &rules).unwrap();
        let report = pipeline.explain_with_facts(
            &raw_job("タイトル", None, None, ""),
            &facts(&[("headcount", 150.0)]),
        );
        let outcomes: Vec<(&str, RuleOutcome)> = report
            .rules
            .iter()
            .map(|rule| (rule.tag.0.as_str(), rule.outcome))
            .collect();
        assert_eq!(
            outcomes,
            vec![
                ("v_large", RuleOutcome::Assigned),
                ("v_small", RuleOutcome::NotSatisfied),
                ("v_remote", RuleOutcome::Unevaluable),
            ]
        );
        assert!(report.rules[2].evaluated.contains("remote_days(?)"));
        assert_eq!(report.rules[0].rule, "headcount >= 100");
    }

    #[test]
    fn rule_on_threshold_axis_without_any_min_fails_closed() {
        // 軸 min なし + keyword はタグ個別 min のみ → rule 候補は閾値が定まらず fail-closed
        let mut strict = tag("v_office", "オフィス", vec![synonym("オフィス", "s_010")]);
        strict.min_confidence = Some(0.7);
        let dicts = DictionarySet::new(
            vec![crate::testutil::axis(
                "venue",
                SelectionPolicy::Threshold,
                None,
            )],
            vec![(AxisId("venue".to_string()), vec![strict])],
        )
        .unwrap();
        let rules = venue_rules(vec![rule_tag("v_large", "headcount >= 100")]);
        let pipeline = build(&dicts, &[], &[], &rules).unwrap();
        let report = pipeline.explain_with_facts(
            &raw_job("タイトル", None, None, ""),
            &facts(&[("headcount", 150.0)]),
        );
        assert!(report.assignments.is_empty());
        assert_eq!(report.rules[0].outcome, RuleOutcome::BelowThreshold);
    }

    #[test]
    fn rule_tag_validation_errors() {
        // 未宣言の軸
        let rules = vec![(AxisId("ghost".to_string()), vec![rule_tag("r", "x >= 1")])];
        assert!(
            build(&sample_dicts(), &[], &[], &rules)
                .unwrap_err()
                .to_string()
                .contains("未宣言の軸")
        );
        // 軸の重複指定
        let rules = vec![
            (AxisId("venue".to_string()), vec![rule_tag("r1", "x >= 1")]),
            (AxisId("venue".to_string()), vec![rule_tag("r2", "x >= 1")]),
        ];
        assert!(
            build(&sample_dicts(), &[], &[], &rules)
                .unwrap_err()
                .to_string()
                .contains("軸が重複指定")
        );
        // keyword 型タグとの ID 重複
        let rules = venue_rules(vec![rule_tag("v_office", "x >= 1")]);
        assert!(
            build(&sample_dicts(), &[], &[], &rules)
                .unwrap_err()
                .to_string()
                .contains("keyword 型タグと ID 重複")
        );
        // rule 型タグ同士の ID 重複
        let rules = venue_rules(vec![
            rule_tag("v_dup", "x >= 1"),
            rule_tag("v_dup", "x >= 2"),
        ]);
        assert!(
            build(&sample_dicts(), &[], &[], &rules)
                .unwrap_err()
                .to_string()
                .contains("ID が重複")
        );
        // 式の構文エラー
        let rules = venue_rules(vec![rule_tag("v_bad", "x >=")]);
        assert!(
            build(&sample_dicts(), &[], &[], &rules)
                .unwrap_err()
                .to_string()
                .contains("rule 式が不正")
        );
    }

    #[test]
    fn disabled_rule_tag_is_skipped() {
        let mut disabled = rule_tag("v_large", "headcount >= 100");
        disabled.enabled = false;
        let pipeline = build(&sample_dicts(), &[], &[], &venue_rules(vec![disabled])).unwrap();
        let result = pipeline.process_with_facts(
            raw_job("タイトル", None, None, ""),
            &facts(&[("headcount", 150.0)]),
        );
        assert!(result.assignments.is_empty());
    }

    // ---- 未マッチ候補の収集(§5.4) ----

    #[test]
    fn unmatched_candidates_are_collected_when_axis_has_no_assignment() {
        let mut role =
            crate::testutil::axis("role", SelectionPolicy::TopN { max_count: 2 }, Some(0.95));
        role.collect_unmatched = true;
        role.unmatched_suffixes = vec!["員".to_string(), "スタッフ".to_string()];
        let dicts = DictionarySet::new(
            vec![role],
            vec![(
                AxisId("role".to_string()),
                vec![tag(
                    "r_jimu",
                    "事務スタッフ",
                    vec![synonym("事務スタッフ", "s_001")],
                )],
            )],
        )
        .unwrap();
        let pipeline = build(&dicts, &[], &[], &[]).unwrap();
        // タイトルヒット 0.9 < 0.95 → 付与ゼロ → 候補収集。既知表層は除外される
        let result = pipeline.process(raw_job(
            "事務スタッフと清掃スタッフ、警備員を募集",
            None,
            None,
            "本文の調理スタッフは対象外",
        ));
        assert!(result.assignments.is_empty());
        assert_eq!(result.unmatched, vec!["清掃スタッフ", "警備員"]);
    }

    #[test]
    fn unmatched_is_empty_when_axis_assigned_or_flag_off() {
        // sample_dicts の軸は collect_unmatched: false → 常に空
        let result = pipeline().process(raw_job("職員を募集", None, None, ""));
        assert!(result.unmatched.is_empty());
    }

    #[test]
    fn explain_report_is_serializable() {
        let pipeline = filtered_pipeline();
        let job = raw_job("マネジャー資格歓迎", None, None, "");
        let report = pipeline.explain(&job);
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("below_threshold"));
        assert!(json.contains("ctx_welcome"));
        let parsed: ExplainReport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.fields.len(), report.fields.len());
    }
}
