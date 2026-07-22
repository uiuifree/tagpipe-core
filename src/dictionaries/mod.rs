//! 軸・タグ・同義語のスキーマと YAML ローダー(§4)。
//!
//! core が定義するのはスキーマ(軸 + タグ + 同義語の構造)のみで、
//! 「職種」等の業界概念は一切持たない(§11)。
//!
//! YAML ローダーは任意ユーティリティであり、アプリケーションが
//! [`AxisConfig`] / [`TagDef`] を Rust コードで直接構築して
//! [`DictionarySet::new`] に渡すこともできる(§11.2)。
//! 型・必須欄検証は serde、ID 重複等の意味検証は [`DictionarySet::new`] が行う(§7)。
//!
//! # 例
//!
//! YAML を使わず Rust コードで直接構築する場合:
//!
//! ```
//! use tagpipe_core::dictionaries::{
//!     AxisConfig, DictionarySet, SelectionPolicy, Synonym, TagDef,
//! };
//! use tagpipe_core::models::{AxisId, RuleId, TagId};
//!
//! # fn main() -> Result<(), tagpipe_core::error::DictionaryError> {
//! let axis = AxisConfig {
//!     id: AxisId("role".into()),
//!     selection: SelectionPolicy::TopN { max_count: 2 },
//!     min_confidence: Some(0.7),
//!     collect_unmatched: false,
//!     unmatched_suffixes: Vec::new(),
//!     priority_field: None,
//!     match_fields: Vec::new(),
//! };
//! let tag = TagDef {
//!     id: TagId("engineer".into()),
//!     label: "エンジニア".into(),
//!     synonyms: vec![Synonym {
//!         surface: "エンジニア".into(),
//!         id: RuleId("r_001".into()),
//!         enabled: true,
//!     }],
//!     enabled: true,
//!     min_confidence: None,
//! };
//! let set = DictionarySet::new(vec![axis], vec![(AxisId("role".into()), vec![tag])])?;
//! assert_eq!(set.axes().len(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! YAML から読み込む場合は [`load_axes`] / [`load_tags`] / [`load_fields`] /
//! [`load_normalize_table`] を、文字列からは [`parse_axes`] / [`parse_tags`] /
//! [`parse_fields`] / [`parse_normalize_table`] を使う。

use crate::error::DictionaryError;
use crate::models::{AxisId, FieldId, RuleId, TagId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// 軸ごとの選抜ポリシー(§4.0)。種別は `top_n` と `threshold` の 2 つのみ。
/// 追加したくなったら抽象の見直しサイン(安易に増やさない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionPolicy {
    /// スコア上位 N 件を排他選抜する(例: 主職種の決定)。
    TopN {
        /// 同時に付与できる最大件数(1 以上)。
        max_count: usize,
    },
    /// 閾値以上を全部採用する。
    Threshold,
}

/// 軸定義(§4.0 `axes.yaml` の 1 エントリ)。
#[derive(Debug, Clone)]
pub struct AxisConfig {
    /// 軸 ID。core はこの ID しか知らない。
    pub id: AxisId,
    /// 選抜ポリシー。
    pub selection: SelectionPolicy,
    /// 軸全体の信頼度下限。`Threshold` 軸ではタグ個別の
    /// [`TagDef::min_confidence`] があればそちらを優先する(§5.4)。
    pub min_confidence: Option<f64>,
    /// 未マッチ候補表現を収集して人手確認キューへ送るか(§5.4、P2 で使用)。
    pub collect_unmatched: bool,
    /// 未マッチ候補抽出に使うサフィックス一覧(§4.0、P2 で使用)。
    pub unmatched_suffixes: Vec<String>,
    /// 優先フィールド。指定フィールド由来のヒットを持つ候補が 1 つでもあるとき、
    /// そのフィールド由来の出自を持たない候補を選抜前に落とす
    /// (例: 施設欄にヒットがあるときはタイトル由来の施設ヒットを採用しない)。
    /// 指定フィールドにヒットがなければ通常どおり全候補から選抜する。
    ///
    /// rule 型タグ([`crate::models::FIELD_FACTS`] 出自)由来の候補はテキスト欄の
    /// 出自を持たないため、この制限の対象外(落とさない)。指定フィールドのヒットが
    /// 閾値未達(penalize 減点後等)でも「ヒットあり」として扱われ、他欄由来の候補への
    /// フォールバックはしない(fail-closed)。
    /// 宣言済みフィールド([`FieldConfig`])に実在するかは
    /// [`crate::pipeline::Pipeline::new`] で検証される。
    pub priority_field: Option<FieldId>,
    /// この軸が照合対象にするフィールドの限定(空 = 宣言済み全フィールドを対象)。
    /// 非空のとき、列挙されていない欄のヒットはこの軸の候補にならない
    /// (例: 雇用形態軸を雇用形態欄のみに限定し、本文の将来形言及を拾わない)。
    /// rule 型タグ([`crate::models::FIELD_FACTS`] 出自)はテキスト照合ではないため
    /// この限定の対象外。列挙 ID の実在と `priority_field` との整合は
    /// [`crate::pipeline::Pipeline::new`] で検証される。
    pub match_fields: Vec<FieldId>,
}

/// 照合対象フィールドの宣言(1 欄分)。欄の集合・基礎点は呼び出し側が宣言し、
/// core は欄の意味を知らない。検証([`crate::pipeline::Pipeline::new`])を通った
/// フィールドのみが照合走査の対象になる。
#[derive(Debug, Clone)]
pub struct FieldConfig {
    /// 欄 ID([`crate::models::RawJob::fields`] のキーと突き合わせる)。
    /// 予約 ID [`crate::models::FIELD_FACTS`] は宣言できない。
    pub id: FieldId,
    /// この欄でヒットしたときの基礎点(§5.4)。0.0..=1.0。
    pub base_confidence: f64,
    /// 未マッチ候補の収集(§5.4)でこの欄を走査対象にするか。
    pub collect_unmatched: bool,
}

/// 同義語エントリ(§4.1)。一意 ID を持ち、誤爆発覚時はこの ID 単位で無効化 → 再処理する。
#[derive(Debug, Clone)]
pub struct Synonym {
    /// 照合する表層形。
    pub surface: String,
    /// 同義語エントリの一意 ID(全辞書を通して一意)。
    pub id: RuleId,
    /// `false` で論理削除(照合対象から除外)。
    pub enabled: bool,
}

/// タグ定義(軸内のマスター 1 項目、§4.1)。
#[derive(Debug, Clone)]
pub struct TagDef {
    /// タグ ID(軸内で一意)。
    pub id: TagId,
    /// 表示名。
    pub label: String,
    /// 同義語一覧。
    pub synonyms: Vec<Synonym>,
    /// `false` で論理削除(タグごと照合対象から除外、§5.8 の自動無効化にも使用)。
    pub enabled: bool,
    /// タグ個別の信頼度下限。`Threshold` 軸で軸設定より優先される(§4.3)。
    pub min_confidence: Option<f64>,
}

/// rule 型タグの定義(§4.3 `type: rule`)。
/// keyword 型([`TagDef`])と異なり同義語を持たず、呼び出し側が渡す構造化値
/// ([`crate::extract::rule_engine::Facts`])への宣言的な条件式で付与を判定する。
/// 成立時の信頼度は常に 1.0(構造化値由来)。
#[derive(Debug, Clone)]
pub struct RuleTagDef {
    /// タグ ID(同一軸の keyword 型タグとも重複不可)。
    pub id: TagId,
    /// 表示名。
    pub label: String,
    /// 条件式(例: `walk_minutes_from_station <= 10`)。
    /// 構文は [`crate::extract::rule_engine::RuleExpr`] を参照。
    pub rule: String,
    /// `false` で論理削除。
    pub enabled: bool,
}

/// rule 型タグ一覧の意味検証(ID・label)。
/// 式の構文検証は YAML ロード時([`parse_rule_tags`])とパイプライン構築時に行われる。
///
/// # Errors
///
/// 検証違反は [`DictionaryError::Validation`] を返す。
pub fn validate_rule_tags(rule_tags: &[RuleTagDef]) -> Result<(), DictionaryError> {
    let mut ids = BTreeSet::new();
    for tag in rule_tags {
        if tag.id.0.is_empty() {
            return Err(DictionaryError::Validation(
                "rule 型タグの ID が空です".to_string(),
            ));
        }
        if !ids.insert(tag.id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "rule 型タグの ID が重複: {}",
                tag.id
            )));
        }
        if tag.label.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "rule 型タグ {} の label が空です",
                tag.id
            )));
        }
    }
    Ok(())
}

/// 文脈フィルタの動作(§4.4)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterAction {
    /// ヒットを即棄却する。
    Reject,
    /// ヒットの信頼度に係数([`crate::score::CONTEXT_PENALIZE_FACTOR`])を掛けて減点する。
    Penalize,
}

/// 文脈フィルタ(§4.4)。辞書ヒット位置の近傍(前後 `window_chars` 文字)に
/// いずれかのパターンが現れた場合、`action` に従って棄却または減点する。
#[derive(Debug, Clone)]
pub struct ContextFilter {
    /// フィルタの一意 ID(出自・explain に記録される)。
    pub id: RuleId,
    /// 近傍に探すパターン(照合前に正規化チェーンを通る)。
    pub patterns: Vec<String>,
    /// 発火時の動作。
    pub action: FilterAction,
    /// 適用対象の軸 ID。空なら全軸に適用(§4.4 `applies_to`)。
    pub applies_to: Vec<AxisId>,
    /// 近傍とみなす前後の文字数。未指定は [`DEFAULT_FILTER_WINDOW_CHARS`]。
    pub window_chars: Option<usize>,
}

/// 文脈フィルタの近傍窓のデフォルト(前後 N 文字、§4.4)。
pub const DEFAULT_FILTER_WINDOW_CHARS: usize = 30;

/// 文脈フィルタ一覧の意味検証(ID 重複・空パターン・値域)。
///
/// `applies_to` の軸 ID 実在チェックは軸定義と突き合わせられる
/// [`crate::pipeline::Pipeline::new`] で行う。
///
/// # Errors
///
/// 検証違反は [`DictionaryError::Validation`] を返す。
pub fn validate_context_filters(filters: &[ContextFilter]) -> Result<(), DictionaryError> {
    let mut ids = BTreeSet::new();
    for filter in filters {
        if filter.id.0.is_empty() {
            return Err(DictionaryError::Validation(
                "文脈フィルタの ID が空です".to_string(),
            ));
        }
        if !ids.insert(filter.id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "文脈フィルタの ID が重複: {}",
                filter.id
            )));
        }
        if filter.patterns.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "文脈フィルタ {} にパターンが 1 つもありません",
                filter.id
            )));
        }
        if filter.patterns.iter().any(String::is_empty) {
            return Err(DictionaryError::Validation(format!(
                "文脈フィルタ {} に空のパターンがあります",
                filter.id
            )));
        }
        if filter.window_chars == Some(0) {
            return Err(DictionaryError::Validation(format!(
                "文脈フィルタ {} の window_chars は 1 以上が必要です",
                filter.id
            )));
        }
    }
    Ok(())
}

/// 検証済みの辞書一式。軸定義と、軸ごとのタグ定義を保持する。
#[derive(Debug, Clone)]
pub struct DictionarySet {
    axes: Vec<AxisConfig>,
    /// `axes` と同順のタグ定義。
    tags: Vec<Vec<TagDef>>,
}

impl DictionarySet {
    /// 軸定義と軸ごとのタグ定義から辞書一式を構築し、意味検証を行う。
    ///
    /// # Errors
    ///
    /// ID 重複・値域逸脱・軸とタグ定義の不整合などの検証違反は
    /// [`DictionaryError::Validation`] を返す。
    pub fn new(
        axes: Vec<AxisConfig>,
        tags_by_axis: Vec<(AxisId, Vec<TagDef>)>,
    ) -> Result<Self, DictionaryError> {
        validate_axes(&axes)?;
        let tags = align_tags(&axes, tags_by_axis)?;
        for (axis, axis_tags) in axes.iter().zip(&tags) {
            validate_axis_tags(axis, axis_tags)?;
        }
        validate_global_synonym_ids(&tags)?;
        Ok(Self { axes, tags })
    }

    /// 軸定義一覧(宣言順)。
    #[must_use]
    pub fn axes(&self) -> &[AxisConfig] {
        &self.axes
    }

    /// 軸とそのタグ定義の組を宣言順に列挙する。
    pub fn iter_axes(&self) -> impl Iterator<Item = (&AxisConfig, &[TagDef])> {
        self.axes.iter().zip(self.tags.iter().map(Vec::as_slice))
    }
}

/// 軸単体の検証。
fn validate_axes(axes: &[AxisConfig]) -> Result<(), DictionaryError> {
    if axes.is_empty() {
        return Err(DictionaryError::Validation(
            "軸が 1 つも定義されていません".to_string(),
        ));
    }
    let mut seen = BTreeSet::new();
    for axis in axes {
        if axis.id.0.is_empty() {
            return Err(DictionaryError::Validation("軸 ID が空です".to_string()));
        }
        if !seen.insert(axis.id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "軸 ID が重複: {}",
                axis.id
            )));
        }
        if let Some(min) = axis.min_confidence {
            validate_confidence(min, &format!("軸 {}: min_confidence", axis.id))?;
        }
        match axis.selection {
            SelectionPolicy::TopN { max_count } => {
                if max_count == 0 {
                    return Err(DictionaryError::Validation(format!(
                        "軸 {}: top_n の max_count は 1 以上が必要です",
                        axis.id
                    )));
                }
                if axis.min_confidence.is_none() {
                    return Err(DictionaryError::Validation(format!(
                        "軸 {}: top_n には min_confidence が必要です",
                        axis.id
                    )));
                }
            }
            SelectionPolicy::Threshold => {}
        }
    }
    Ok(())
}

/// タグ定義を軸の宣言順に並べ替え、過不足を検証する。
fn align_tags(
    axes: &[AxisConfig],
    tags_by_axis: Vec<(AxisId, Vec<TagDef>)>,
) -> Result<Vec<Vec<TagDef>>, DictionaryError> {
    let mut remaining: Vec<(AxisId, Vec<TagDef>)> = tags_by_axis;
    let mut aligned = Vec::with_capacity(axes.len());
    for axis in axes {
        let position = remaining.iter().position(|(id, _)| *id == axis.id);
        let Some(position) = position else {
            return Err(DictionaryError::Validation(format!(
                "軸 {} のタグ定義がありません",
                axis.id
            )));
        };
        let (_, tags) = remaining.swap_remove(position);
        aligned.push(tags);
    }
    if let Some((id, _)) = remaining.first() {
        return Err(DictionaryError::Validation(format!(
            "未宣言の軸へのタグ定義、または軸の重複指定: {id}"
        )));
    }
    Ok(aligned)
}

/// 軸内のタグ定義の検証。
fn validate_axis_tags(axis: &AxisConfig, tags: &[TagDef]) -> Result<(), DictionaryError> {
    if tags.is_empty() {
        return Err(DictionaryError::Validation(format!(
            "軸 {} にタグが 1 つも定義されていません",
            axis.id
        )));
    }
    let mut tag_ids = BTreeSet::new();
    let mut surfaces = BTreeSet::new();
    for tag in tags {
        if tag.id.0.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: タグ ID が空です",
                axis.id
            )));
        }
        if !tag_ids.insert(tag.id.clone()) {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: タグ ID が重複: {}",
                axis.id, tag.id
            )));
        }
        if tag.label.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: タグ {} の label が空です",
                axis.id, tag.id
            )));
        }
        if let Some(min) = tag.min_confidence {
            validate_confidence(
                min,
                &format!("軸 {} のタグ {}: min_confidence", axis.id, tag.id),
            )?;
        }
        // top_n の選抜は軸の min_confidence のみを用いる(§5.4)。タグ個別指定は
        // 黙って無視される誤設定(fail-open)になるため、ロード時に拒否して顕在化させる
        if matches!(axis.selection, SelectionPolicy::TopN { .. }) && tag.min_confidence.is_some() {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: top_n 軸のタグ {} に min_confidence は指定できません(top_n は軸の min_confidence を用いる)",
                axis.id, tag.id
            )));
        }
        if matches!(axis.selection, SelectionPolicy::Threshold)
            && axis.min_confidence.is_none()
            && tag.min_confidence.is_none()
        {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: threshold 選抜には軸またはタグ {} の min_confidence が必要です",
                axis.id, tag.id
            )));
        }
        if tag.synonyms.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "軸 {}: タグ {} に同義語が 1 つも定義されていません",
                axis.id, tag.id
            )));
        }
        for synonym in &tag.synonyms {
            if synonym.surface.is_empty() {
                return Err(DictionaryError::Validation(format!(
                    "軸 {}: タグ {} に空の表層形があります(同義語 ID: {})",
                    axis.id, tag.id, synonym.id
                )));
            }
            // 無効化(論理削除)されたタグ・同義語は照合対象外のため重複判定から除外する。
            // 誤爆エントリを enabled:false で残したまま同じ表層を別タグへ付け直す
            // 運用(§5.7)を妨げないため
            if tag.enabled && synonym.enabled && !surfaces.insert(synonym.surface.clone()) {
                return Err(DictionaryError::Validation(format!(
                    "軸 {}: 表層形が重複: {}(同義語 ID: {})",
                    axis.id, synonym.surface, synonym.id
                )));
            }
        }
    }
    Ok(())
}

/// 同義語 ID の全辞書横断での一意性検証。
fn validate_global_synonym_ids(tags: &[Vec<TagDef>]) -> Result<(), DictionaryError> {
    let mut ids = BTreeSet::new();
    for tag in tags.iter().flatten() {
        for synonym in &tag.synonyms {
            if synonym.id.0.is_empty() {
                return Err(DictionaryError::Validation(format!(
                    "タグ {} に空の同義語 ID があります",
                    tag.id
                )));
            }
            if !ids.insert(synonym.id.clone()) {
                return Err(DictionaryError::Validation(format!(
                    "同義語 ID が重複: {}",
                    synonym.id
                )));
            }
        }
    }
    Ok(())
}

/// 信頼度の値域検証(0.0..=1.0)。NaN・±∞ は範囲比較で自然に弾かれる。
/// `context` にはエラーメッセージの主語(欄名まで)を渡す。
pub(crate) fn validate_confidence(value: f64, context: &str) -> Result<(), DictionaryError> {
    if !(0.0..=1.0).contains(&value) {
        return Err(DictionaryError::Validation(format!(
            "{context} は 0.0..=1.0 が必要です(実際: {value})"
        )));
    }
    Ok(())
}

// ---- YAML スキーマ(§4.0, §4.1)----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AxesFileYaml {
    axes: Vec<AxisYaml>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AxisYaml {
    id: String,
    selection: SelectionKindYaml,
    max_count: Option<usize>,
    min_confidence: Option<f64>,
    #[serde(default)]
    collect_unmatched: bool,
    #[serde(default)]
    unmatched_suffixes: Vec<String>,
    /// 任意のフィールド ID 文字列を受ける。宣言済みフィールドに実在するかの検証は
    /// [`crate::pipeline::Pipeline::new`] が行う。
    priority_field: Option<String>,
    /// 任意のフィールド ID 文字列を受ける(検証は同上)。
    #[serde(default)]
    match_fields: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldsFileYaml {
    fields: Vec<FieldYaml>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldYaml {
    id: String,
    base_confidence: f64,
    #[serde(default)]
    collect_unmatched: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SelectionKindYaml {
    TopN,
    Threshold,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TagYaml {
    id: String,
    label: String,
    synonyms: Vec<SynonymYaml>,
    #[serde(default = "default_true")]
    enabled: bool,
    min_confidence: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SynonymYaml {
    surface: String,
    id: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormalizeTableYaml {
    replacements: Vec<crate::normalize::ReplacementRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextFilterYaml {
    id: String,
    patterns: Vec<String>,
    action: FilterActionYaml,
    #[serde(default)]
    applies_to: Vec<String>,
    window_chars: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FilterActionYaml {
    Reject,
    Penalize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleTagYaml {
    id: String,
    label: String,
    rule: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 軸定義 YAML(§4.0)を解析する。`origin` はエラーメッセージ用のファイル名等。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`]、
/// 選抜ポリシーの形の違反(`top_n` に `max_count` がない等)は
/// [`DictionaryError::Validation`] を返す。
pub fn parse_axes(yaml: &str, origin: &str) -> Result<Vec<AxisConfig>, DictionaryError> {
    let file: AxesFileYaml = parse_yaml(yaml, origin)?;
    file.axes
        .into_iter()
        .map(|axis| {
            let selection = match (axis.selection, axis.max_count) {
                (SelectionKindYaml::TopN, Some(max_count)) => SelectionPolicy::TopN { max_count },
                (SelectionKindYaml::TopN, None) => {
                    return Err(DictionaryError::Validation(format!(
                        "{origin}: 軸 {}: top_n には max_count が必要です",
                        axis.id
                    )));
                }
                (SelectionKindYaml::Threshold, None) => SelectionPolicy::Threshold,
                (SelectionKindYaml::Threshold, Some(_)) => {
                    return Err(DictionaryError::Validation(format!(
                        "{origin}: 軸 {}: threshold に max_count は指定できません",
                        axis.id
                    )));
                }
            };
            Ok(AxisConfig {
                id: AxisId(axis.id),
                selection,
                min_confidence: axis.min_confidence,
                collect_unmatched: axis.collect_unmatched,
                unmatched_suffixes: axis.unmatched_suffixes,
                priority_field: axis.priority_field.map(FieldId),
                match_fields: axis.match_fields.into_iter().map(FieldId).collect(),
            })
        })
        .collect()
}

/// 照合対象フィールド宣言 YAML(`fields.yaml`)を解析する。
/// `origin` はエラーメッセージ用のファイル名等。
///
/// 形式(`collect_unmatched` 省略時は `false`):
///
/// ```yaml
/// fields:
///   - {id: title, base_confidence: 0.9, collect_unmatched: true}
///   - {id: body, base_confidence: 0.6}
/// ```
///
/// ID の重複・値域・予約 ID などの意味検証は [`crate::pipeline::Pipeline::new`] が行う。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`] を返す。
pub fn parse_fields(yaml: &str, origin: &str) -> Result<Vec<FieldConfig>, DictionaryError> {
    let file: FieldsFileYaml = parse_yaml(yaml, origin)?;
    Ok(file
        .fields
        .into_iter()
        .map(|field| FieldConfig {
            id: FieldId(field.id),
            base_confidence: field.base_confidence,
            collect_unmatched: field.collect_unmatched,
        })
        .collect())
}

/// タグ定義 YAML(§4.1)を解析する。`origin` はエラーメッセージ用のファイル名等。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`] を返す。
pub fn parse_tags(yaml: &str, origin: &str) -> Result<Vec<TagDef>, DictionaryError> {
    let tags: Vec<TagYaml> = parse_yaml(yaml, origin)?;
    Ok(tags
        .into_iter()
        .map(|tag| TagDef {
            id: TagId(tag.id),
            label: tag.label,
            synonyms: tag
                .synonyms
                .into_iter()
                .map(|synonym| Synonym {
                    surface: synonym.surface,
                    id: RuleId(synonym.id),
                    enabled: synonym.enabled,
                })
                .collect(),
            enabled: tag.enabled,
            min_confidence: tag.min_confidence,
        })
        .collect())
}

/// 表記ゆれ置換テーブル YAML(§5.2 `normalize_table.yaml`)を解析する。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`] を返す。
pub fn parse_normalize_table(
    yaml: &str,
    origin: &str,
) -> Result<Vec<crate::normalize::ReplacementRule>, DictionaryError> {
    let table: NormalizeTableYaml = parse_yaml(yaml, origin)?;
    Ok(table.replacements)
}

/// 文脈フィルタ YAML(§4.4 `context_filters.yaml`)を解析する。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`]、
/// 意味検証違反は [`DictionaryError::Validation`] を返す。
pub fn parse_context_filters(
    yaml: &str,
    origin: &str,
) -> Result<Vec<ContextFilter>, DictionaryError> {
    let raw: Vec<ContextFilterYaml> = parse_yaml(yaml, origin)?;
    let filters: Vec<ContextFilter> = raw
        .into_iter()
        .map(|filter| ContextFilter {
            id: RuleId(filter.id),
            patterns: filter.patterns,
            action: match filter.action {
                FilterActionYaml::Reject => FilterAction::Reject,
                FilterActionYaml::Penalize => FilterAction::Penalize,
            },
            applies_to: filter.applies_to.into_iter().map(AxisId).collect(),
            window_chars: filter.window_chars,
        })
        .collect();
    validate_context_filters(&filters)?;
    Ok(filters)
}

/// rule 型タグ YAML(§4.3 `type: rule` 相当)を解析する。
///
/// # Errors
///
/// YAML の型・必須欄違反は [`DictionaryError::Yaml`]、
/// ID 重複・式の構文エラーは [`DictionaryError::Validation`] を返す。
pub fn parse_rule_tags(yaml: &str, origin: &str) -> Result<Vec<RuleTagDef>, DictionaryError> {
    let raw: Vec<RuleTagYaml> = parse_yaml(yaml, origin)?;
    let rule_tags: Vec<RuleTagDef> = raw
        .into_iter()
        .map(|tag| RuleTagDef {
            id: TagId(tag.id),
            label: tag.label,
            rule: tag.rule,
            enabled: tag.enabled,
        })
        .collect();
    validate_rule_tags(&rule_tags)?;
    // 構文検証(§5.3: 不正な式は起動エラー)。無効化中のタグも対象
    for tag in &rule_tags {
        crate::extract::rule_engine::RuleExpr::parse(&tag.rule).map_err(|error| {
            DictionaryError::Validation(format!("rule 型タグ {}: {error}", tag.id))
        })?;
    }
    Ok(rule_tags)
}

/// rule 型タグ YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_rule_tags`] に準じる。
pub fn load_rule_tags(path: &Path) -> Result<Vec<RuleTagDef>, DictionaryError> {
    parse_rule_tags(&read_file(path)?, &path.display().to_string())
}

/// 文脈フィルタ YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_context_filters`] に準じる。
pub fn load_context_filters(path: &Path) -> Result<Vec<ContextFilter>, DictionaryError> {
    parse_context_filters(&read_file(path)?, &path.display().to_string())
}

/// 軸定義 YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_axes`] に準じる。
pub fn load_axes(path: &Path) -> Result<Vec<AxisConfig>, DictionaryError> {
    parse_axes(&read_file(path)?, &path.display().to_string())
}

/// タグ定義 YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_tags`] に準じる。
pub fn load_tags(path: &Path) -> Result<Vec<TagDef>, DictionaryError> {
    parse_tags(&read_file(path)?, &path.display().to_string())
}

/// 照合対象フィールド宣言 YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_fields`] に準じる。
pub fn load_fields(path: &Path) -> Result<Vec<FieldConfig>, DictionaryError> {
    parse_fields(&read_file(path)?, &path.display().to_string())
}

/// 表記ゆれ置換テーブル YAML ファイルを読み込む。
///
/// # Errors
///
/// 読み込み失敗は [`DictionaryError::Io`]、解析失敗は [`parse_normalize_table`] に準じる。
pub fn load_normalize_table(
    path: &Path,
) -> Result<Vec<crate::normalize::ReplacementRule>, DictionaryError> {
    parse_normalize_table(&read_file(path)?, &path.display().to_string())
}

fn read_file(path: &Path) -> Result<String, DictionaryError> {
    std::fs::read_to_string(path).map_err(|source| DictionaryError::Io {
        path: path.display().to_string(),
        source,
    })
}

fn parse_yaml<'de, T: Deserialize<'de>>(
    yaml: &'de str,
    origin: &str,
) -> Result<T, DictionaryError> {
    serde_yaml_ng::from_str(yaml).map_err(|source| DictionaryError::Yaml {
        path: origin.to_string(),
        source,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::{axis, synonym, tag};

    fn topn_axis(id: &str) -> AxisConfig {
        axis(id, SelectionPolicy::TopN { max_count: 2 }, Some(0.7))
    }

    fn tags_for(axis_id: &str, tags: Vec<TagDef>) -> (AxisId, Vec<TagDef>) {
        (AxisId(axis_id.to_string()), tags)
    }

    #[test]
    fn valid_set_is_accepted_and_iterable() {
        let set = DictionarySet::new(
            vec![
                topn_axis("axis_a"),
                axis("axis_b", SelectionPolicy::Threshold, Some(0.7)),
            ],
            vec![
                // 軸宣言と逆順で渡しても宣言順に整列される
                tags_for(
                    "axis_b",
                    vec![tag("t_b", "B", vec![synonym("ビー", "s_b1")])],
                ),
                tags_for(
                    "axis_a",
                    vec![tag("t_a", "A", vec![synonym("エー", "s_a1")])],
                ),
            ],
        )
        .unwrap();
        assert_eq!(set.axes().len(), 2);
        let collected: Vec<(&str, usize)> = set
            .iter_axes()
            .map(|(axis, tags)| (axis.id.0.as_str(), tags.len()))
            .collect();
        assert_eq!(collected, vec![("axis_a", 1), ("axis_b", 1)]);
    }

    #[test]
    fn empty_axes_are_rejected() {
        let err = DictionarySet::new(vec![], vec![]).unwrap_err();
        assert!(err.to_string().contains("軸が 1 つも"));
    }

    #[test]
    fn empty_axis_id_is_rejected() {
        let err = DictionarySet::new(vec![topn_axis("")], vec![]).unwrap_err();
        assert!(err.to_string().contains("軸 ID が空"));
    }

    #[test]
    fn duplicate_axis_id_is_rejected() {
        let err = DictionarySet::new(vec![topn_axis("a"), topn_axis("a")], vec![]).unwrap_err();
        assert!(err.to_string().contains("軸 ID が重複"));
    }

    #[test]
    fn axis_min_confidence_out_of_range_is_rejected() {
        let err = DictionarySet::new(
            vec![axis("a", SelectionPolicy::TopN { max_count: 1 }, Some(1.5))],
            vec![],
        )
        .unwrap_err();
        assert!(err.to_string().contains("0.0..=1.0"));
    }

    #[test]
    fn nan_min_confidence_is_rejected() {
        let err = DictionarySet::new(
            vec![axis(
                "a",
                SelectionPolicy::TopN { max_count: 1 },
                Some(f64::NAN),
            )],
            vec![],
        )
        .unwrap_err();
        assert!(err.to_string().contains("0.0..=1.0"));
    }

    #[test]
    fn zero_max_count_is_rejected() {
        let err = DictionarySet::new(
            vec![axis("a", SelectionPolicy::TopN { max_count: 0 }, Some(0.7))],
            vec![],
        )
        .unwrap_err();
        assert!(err.to_string().contains("max_count は 1 以上"));
    }

    #[test]
    fn top_n_without_min_confidence_is_rejected() {
        let err = DictionarySet::new(
            vec![axis("a", SelectionPolicy::TopN { max_count: 1 }, None)],
            vec![],
        )
        .unwrap_err();
        assert!(err.to_string().contains("top_n には min_confidence"));
    }

    #[test]
    fn missing_tags_for_axis_is_rejected() {
        let err = DictionarySet::new(vec![topn_axis("a")], vec![]).unwrap_err();
        assert!(err.to_string().contains("軸 a のタグ定義がありません"));
    }

    #[test]
    fn tags_for_undeclared_axis_are_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![
                tags_for("a", vec![tag("t", "T", vec![synonym("表層", "s1")])]),
                tags_for(
                    "ghost",
                    vec![tag("g", "G", vec![synonym("ゴースト", "s2")])],
                ),
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("ghost"));
    }

    #[test]
    fn duplicate_axis_tag_entries_are_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![
                tags_for("a", vec![tag("t1", "T1", vec![synonym("イチ", "s1")])]),
                tags_for("a", vec![tag("t2", "T2", vec![synonym("ニ", "s2")])]),
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("軸の重複指定"));
    }

    #[test]
    fn empty_tag_list_is_rejected() {
        let err =
            DictionarySet::new(vec![topn_axis("a")], vec![tags_for("a", vec![])]).unwrap_err();
        assert!(err.to_string().contains("タグが 1 つも"));
    }

    #[test]
    fn empty_tag_id_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![tag("", "T", vec![synonym("表層", "s1")])],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("タグ ID が空"));
    }

    #[test]
    fn duplicate_tag_id_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![
                    tag("t", "T1", vec![synonym("イチ", "s1")]),
                    tag("t", "T2", vec![synonym("ニ", "s2")]),
                ],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("タグ ID が重複"));
    }

    #[test]
    fn empty_label_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![tag("t", "", vec![synonym("表層", "s1")])],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("label が空"));
    }

    #[test]
    fn tag_min_confidence_out_of_range_is_rejected() {
        let mut bad = tag("t", "T", vec![synonym("表層", "s1")]);
        bad.min_confidence = Some(-0.1);
        let err =
            DictionarySet::new(vec![topn_axis("a")], vec![tags_for("a", vec![bad])]).unwrap_err();
        assert!(err.to_string().contains("0.0..=1.0"));
    }

    #[test]
    fn threshold_axis_requires_some_min_confidence() {
        let err = DictionarySet::new(
            vec![axis("a", SelectionPolicy::Threshold, None)],
            vec![tags_for(
                "a",
                vec![tag("t", "T", vec![synonym("表層", "s1")])],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("threshold 選抜には"));
    }

    #[test]
    fn threshold_axis_accepts_per_tag_min_confidence_only() {
        let mut per_tag = tag("t", "T", vec![synonym("表層", "s1")]);
        per_tag.min_confidence = Some(0.9);
        let set = DictionarySet::new(
            vec![axis("a", SelectionPolicy::Threshold, None)],
            vec![tags_for("a", vec![per_tag])],
        );
        assert!(set.is_ok());
    }

    #[test]
    fn empty_synonym_list_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for("a", vec![tag("t", "T", vec![])])],
        )
        .unwrap_err();
        assert!(err.to_string().contains("同義語が 1 つも"));
    }

    #[test]
    fn empty_surface_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for("a", vec![tag("t", "T", vec![synonym("", "s1")])])],
        )
        .unwrap_err();
        assert!(err.to_string().contains("空の表層形"));
    }

    #[test]
    fn duplicate_surface_within_axis_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![
                    tag("t1", "T1", vec![synonym("同じ", "s1")]),
                    tag("t2", "T2", vec![synonym("同じ", "s2")]),
                ],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("表層形が重複"));
    }

    #[test]
    fn disabled_synonym_surface_can_be_remapped_to_another_tag() {
        // 論理削除(enabled:false)した表層を別タグへ付け直しても辞書はロードできる(§5.7)
        let mut retired = tag("t1", "T1", vec![synonym("同じ", "s1")]);
        retired.synonyms[0].enabled = false;
        let set = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![retired, tag("t2", "T2", vec![synonym("同じ", "s2")])],
            )],
        );
        assert!(set.is_ok());
    }

    #[test]
    fn disabled_tag_surface_can_be_remapped_to_another_tag() {
        let mut retired = tag("t1", "T1", vec![synonym("同じ", "s1")]);
        retired.enabled = false;
        let set = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![retired, tag("t2", "T2", vec![synonym("同じ", "s2")])],
            )],
        );
        assert!(set.is_ok());
    }

    #[test]
    fn top_n_axis_rejects_per_tag_min_confidence() {
        // top_n では黙って無視される誤設定になるためロード時に拒否する
        let mut strict = tag("t", "T", vec![synonym("表層", "s1")]);
        strict.min_confidence = Some(0.95);
        let err = DictionarySet::new(vec![topn_axis("a")], vec![tags_for("a", vec![strict])])
            .unwrap_err();
        assert!(err.to_string().contains("top_n 軸のタグ"));
    }

    #[test]
    fn same_surface_across_axes_is_allowed() {
        let set = DictionarySet::new(
            vec![topn_axis("a"), topn_axis("b")],
            vec![
                tags_for("a", vec![tag("t1", "T1", vec![synonym("同じ", "s1")])]),
                tags_for("b", vec![tag("t2", "T2", vec![synonym("同じ", "s2")])]),
            ],
        );
        assert!(set.is_ok());
    }

    #[test]
    fn empty_synonym_id_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a")],
            vec![tags_for(
                "a",
                vec![tag("t", "T", vec![synonym("表層", "")])],
            )],
        )
        .unwrap_err();
        assert!(err.to_string().contains("空の同義語 ID"));
    }

    #[test]
    fn duplicate_synonym_id_across_axes_is_rejected() {
        let err = DictionarySet::new(
            vec![topn_axis("a"), topn_axis("b")],
            vec![
                tags_for("a", vec![tag("t1", "T1", vec![synonym("イチ", "dup")])]),
                tags_for("b", vec![tag("t2", "T2", vec![synonym("ニ", "dup")])]),
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("同義語 ID が重複"));
    }

    // ---- YAML パース ----

    const AXES_YAML: &str = r"
axes:
  - id: axis_a
    selection: top_n
    max_count: 2
    min_confidence: 0.7
    collect_unmatched: true
    unmatched_suffixes: [員, スタッフ]
  - id: axis_b
    selection: threshold
    min_confidence: 0.8
    priority_field: facility_field
";

    #[test]
    fn parse_axes_accepts_valid_yaml() {
        let axes = parse_axes(AXES_YAML, "axes.yaml").unwrap();
        assert_eq!(axes.len(), 2);
        assert_eq!(axes[0].id.0, "axis_a");
        assert_eq!(axes[0].selection, SelectionPolicy::TopN { max_count: 2 });
        assert!(axes[0].collect_unmatched);
        assert_eq!(axes[0].unmatched_suffixes, vec!["員", "スタッフ"]);
        assert_eq!(axes[0].priority_field, None);
        assert_eq!(axes[1].selection, SelectionPolicy::Threshold);
        assert_eq!(axes[1].min_confidence, Some(0.8));
        assert!(!axes[1].collect_unmatched);
        assert_eq!(
            axes[1].priority_field,
            Some(FieldId("facility_field".to_string()))
        );
    }

    #[test]
    fn parse_axes_accepts_all_priority_field_variants() {
        // 任意のフィールド ID 文字列を受ける(実在検証は Pipeline::new)
        let yaml = "axes:\n  - id: a\n    selection: threshold\n    priority_field: title\n\
                    \x20 - id: b\n    selection: threshold\n    priority_field: job\n\
                    \x20 - id: c\n    selection: threshold\n    priority_field: employment\n";
        let axes = parse_axes(yaml, "axes.yaml").unwrap();
        assert_eq!(axes[0].priority_field, Some(FieldId("title".to_string())));
        assert_eq!(axes[1].priority_field, Some(FieldId("job".to_string())));
        assert_eq!(
            axes[2].priority_field,
            Some(FieldId("employment".to_string()))
        );
    }

    #[test]
    fn parse_axes_accepts_match_fields() {
        let yaml = "axes:\n  - id: a\n    selection: threshold\n    match_fields: [employment, title]\n\
                    \x20 - id: b\n    selection: threshold\n";
        let axes = parse_axes(yaml, "axes.yaml").unwrap();
        assert_eq!(
            axes[0].match_fields,
            vec![
                FieldId("employment".to_string()),
                FieldId("title".to_string())
            ]
        );
        // 省略時は空 = 宣言済み全フィールドを照合対象にする
        assert!(axes[1].match_fields.is_empty());
    }

    #[test]
    fn parse_axes_rejects_top_n_without_max_count() {
        let yaml = "axes:\n  - id: a\n    selection: top_n\n    min_confidence: 0.7\n";
        let err = parse_axes(yaml, "axes.yaml").unwrap_err();
        assert!(err.to_string().contains("top_n には max_count"));
    }

    #[test]
    fn parse_axes_rejects_threshold_with_max_count() {
        let yaml = "axes:\n  - id: a\n    selection: threshold\n    max_count: 3\n";
        let err = parse_axes(yaml, "axes.yaml").unwrap_err();
        assert!(err.to_string().contains("threshold に max_count"));
    }

    #[test]
    fn parse_axes_rejects_unknown_fields_and_bad_yaml() {
        let unknown =
            "axes:\n  - id: a\n    selection: top_n\n    max_count: 1\n    typo_field: 1\n";
        assert!(matches!(
            parse_axes(unknown, "axes.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
        assert!(matches!(
            parse_axes(": not yaml :", "axes.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
    }

    #[test]
    fn parse_fields_accepts_valid_yaml() {
        let yaml = "fields:\n  - {id: title, base_confidence: 0.9, collect_unmatched: true}\n\
                    \x20 - {id: body, base_confidence: 0.6}\n";
        let fields = parse_fields(yaml, "fields.yaml").unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].id.0, "title");
        assert!((fields[0].base_confidence - 0.9).abs() < f64::EPSILON);
        assert!(fields[0].collect_unmatched);
        assert_eq!(fields[1].id.0, "body");
        // collect_unmatched 省略時は false
        assert!(!fields[1].collect_unmatched);
    }

    #[test]
    fn parse_fields_rejects_unknown_fields_and_bad_yaml() {
        let unknown = "fields:\n  - {id: title, base_confidence: 0.9, typo: 1}\n";
        assert!(matches!(
            parse_fields(unknown, "fields.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
        assert!(matches!(
            parse_fields(": not yaml :", "fields.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
    }

    const TAGS_YAML: &str = r"
- id: tag_a
  label: タグA
  synonyms:
    - {surface: 表層A, id: s_001}
    - {surface: 表層A2, id: s_002, enabled: false}
- id: tag_b
  label: タグB
  min_confidence: 0.9
  enabled: false
  synonyms:
    - {surface: 表層B, id: s_010}
";

    #[test]
    fn parse_tags_accepts_valid_yaml() {
        let tags = parse_tags(TAGS_YAML, "tags.yaml").unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].id.0, "tag_a");
        assert_eq!(tags[0].label, "タグA");
        assert!(tags[0].enabled);
        assert_eq!(tags[0].min_confidence, None);
        assert_eq!(tags[0].synonyms.len(), 2);
        assert!(tags[0].synonyms[0].enabled);
        assert!(!tags[0].synonyms[1].enabled);
        assert!(!tags[1].enabled);
        assert_eq!(tags[1].min_confidence, Some(0.9));
    }

    #[test]
    fn parse_tags_rejects_missing_required_field() {
        let err = parse_tags("- id: t\n  synonyms: []\n", "tags.yaml").unwrap_err();
        assert!(matches!(err, DictionaryError::Yaml { .. }));
        assert!(err.to_string().contains("tags.yaml"));
    }

    // ---- 文脈フィルタ(§4.4) ----

    fn context_filter(id: &str) -> ContextFilter {
        ContextFilter {
            id: RuleId(id.to_string()),
            patterns: vec!["準備中".to_string()],
            action: FilterAction::Reject,
            applies_to: Vec::new(),
            window_chars: None,
        }
    }

    #[test]
    fn parse_context_filters_accepts_valid_yaml() {
        let yaml = r"
- id: negation
  patterns: [ご遠慮, 不可]
  action: reject
- id: qualification_welcome
  patterns: [歓迎]
  action: penalize
  applies_to: [occupation]
  window_chars: 20
";
        let filters = parse_context_filters(yaml, "context_filters.yaml").unwrap();
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0].id.0, "negation");
        assert_eq!(filters[0].action, FilterAction::Reject);
        assert!(filters[0].applies_to.is_empty());
        assert_eq!(filters[0].window_chars, None);
        assert_eq!(filters[1].action, FilterAction::Penalize);
        assert_eq!(
            filters[1].applies_to,
            vec![AxisId("occupation".to_string())]
        );
        assert_eq!(filters[1].window_chars, Some(20));
    }

    #[test]
    fn parse_context_filters_rejects_unknown_action_and_fields() {
        assert!(matches!(
            parse_context_filters("- {id: a, patterns: [x], action: boost}", "f.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
        assert!(matches!(
            parse_context_filters(
                "- {id: a, patterns: [x], action: reject, typo: 1}",
                "f.yaml"
            )
            .unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
    }

    #[test]
    fn context_filter_validation_rejects_empty_id() {
        let err = validate_context_filters(&[context_filter("")]).unwrap_err();
        assert!(err.to_string().contains("ID が空"));
    }

    #[test]
    fn context_filter_validation_rejects_duplicate_id() {
        let err =
            validate_context_filters(&[context_filter("dup"), context_filter("dup")]).unwrap_err();
        assert!(err.to_string().contains("ID が重複"));
    }

    #[test]
    fn context_filter_validation_rejects_empty_patterns() {
        let mut empty = context_filter("f1");
        empty.patterns = Vec::new();
        let err = validate_context_filters(&[empty]).unwrap_err();
        assert!(err.to_string().contains("パターンが 1 つも"));
    }

    #[test]
    fn context_filter_validation_rejects_blank_pattern() {
        let mut blank = context_filter("f1");
        blank.patterns = vec![String::new()];
        let err = validate_context_filters(&[blank]).unwrap_err();
        assert!(err.to_string().contains("空のパターン"));
    }

    #[test]
    fn context_filter_validation_rejects_zero_window() {
        let mut zero = context_filter("f1");
        zero.window_chars = Some(0);
        let err = validate_context_filters(&[zero]).unwrap_err();
        assert!(err.to_string().contains("window_chars は 1 以上"));
    }

    // ---- rule 型タグ(§4.3 type: rule) ----

    fn rule_tag_def(id: &str, rule: &str) -> RuleTagDef {
        RuleTagDef {
            id: TagId(id.to_string()),
            label: "ラベル".to_string(),
            rule: rule.to_string(),
            enabled: true,
        }
    }

    #[test]
    fn parse_rule_tags_accepts_valid_yaml() {
        let yaml = r"
- id: eki_chika
  label: 駅チカ
  rule: walk_minutes_from_station <= 10
- id: kokyuyo
  label: 高給与
  rule: monthly_salary_yen >= regional_median_yen * 1.15
  enabled: false
";
        let tags = parse_rule_tags(yaml, "rules.yaml").unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].id.0, "eki_chika");
        assert!(tags[0].enabled);
        assert!(!tags[1].enabled);
    }

    #[test]
    fn parse_rule_tags_rejects_bad_yaml_and_syntax() {
        assert!(matches!(
            parse_rule_tags("- {id: a, label: A, rule: 1, typo: x}", "r.yaml").unwrap_err(),
            DictionaryError::Yaml { .. }
        ));
        let err = parse_rule_tags("- {id: a, label: A, rule: 'x >='}", "r.yaml").unwrap_err();
        assert!(err.to_string().contains("rule 式が不正"));
    }

    #[test]
    fn rule_tag_validation_rejects_empty_id() {
        let err = validate_rule_tags(&[rule_tag_def("", "x >= 1")]).unwrap_err();
        assert!(err.to_string().contains("ID が空"));
    }

    #[test]
    fn rule_tag_validation_rejects_duplicate_id() {
        let err =
            validate_rule_tags(&[rule_tag_def("dup", "x >= 1"), rule_tag_def("dup", "x >= 1")])
                .unwrap_err();
        assert!(err.to_string().contains("ID が重複"));
    }

    #[test]
    fn rule_tag_validation_rejects_empty_label() {
        let mut blank = rule_tag_def("t", "x >= 1");
        blank.label = String::new();
        let err = validate_rule_tags(&[blank]).unwrap_err();
        assert!(err.to_string().contains("label が空"));
    }

    #[test]
    fn parse_normalize_table_accepts_valid_yaml() {
        let yaml = "replacements:\n  - {from: サーバ, to: サーバー}\n";
        let rules = parse_normalize_table(yaml, "normalize_table.yaml").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].from, "サーバ");
        assert_eq!(rules[0].to, "サーバー");
    }

    #[test]
    fn parse_normalize_table_rejects_unknown_fields() {
        let err = parse_normalize_table("rules: []\n", "normalize_table.yaml").unwrap_err();
        assert!(matches!(err, DictionaryError::Yaml { .. }));
    }
}
