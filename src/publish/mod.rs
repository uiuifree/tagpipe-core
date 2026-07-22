//! 確定属性 + 出自ログの出力(§5.6)。
//!
//! 出力は JSONL(1 行 = 1 [`ExtractedJob`]、出自込み)。DB 投入は別プロセスの責務。
//!
//! `pipeline_version` はコードのバージョン + 全辞書内容のハッシュ。
//! 辞書が変わればバージョンが変わり、旧バージョンのレコードを再処理対象と機械的に判定できる。
//! フィンガープリントは永続化され後日・別環境で比較されるため、`std` の `Hash` トレイト
//! (バイト列がエンディアン・ポインタ幅・処理系バージョン依存)には依存せず、
//! 全数値を u64 リトルエンディアン固定の正準エンコードでハッシュする。
//!
//! # 例
//!
//! ```
//! use tagpipe_core::publish;
//! # use tagpipe_core::dictionaries::{self, DictionarySet};
//! # use tagpipe_core::models::AxisId;
//! # fn main() -> Result<(), tagpipe_core::error::DictionaryError> {
//! # let axes = dictionaries::parse_axes(
//! #     "axes:\n  - {id: role, selection: top_n, max_count: 1, min_confidence: 0.7}",
//! #     "axes.yaml",
//! # )?;
//! # let tags = dictionaries::parse_tags(
//! #     "- id: engineer\n  label: エンジニア\n  synonyms:\n    - {surface: エンジニア, id: r_001}",
//! #     "tags.yaml",
//! # )?;
//! # let dicts = DictionarySet::new(axes, vec![(AxisId("role".into()), tags)])?;
//! // 同一の辞書内容からは常に同一のバージョンが得られる(再処理判定の基盤)
//! let version = publish::pipeline_version("git-abc123", &dicts, &[], &[], &[], &[]);
//! assert!(version.starts_with("git-abc123+dict-"));
//! assert_eq!(
//!     version,
//!     publish::pipeline_version("git-abc123", &dicts, &[], &[], &[], &[])
//! );
//! # Ok(())
//! # }
//! ```

use crate::dictionaries::{
    AxisConfig, ContextFilter, DictionarySet, FieldConfig, FilterAction, RuleTagDef,
    SelectionPolicy, Synonym, TagDef,
};
use crate::error::PublishError;
use crate::models::AxisId;
use crate::models::ExtractedJob;
use crate::normalize::ReplacementRule;
use std::io::Write;

/// FNV-1a 64bit のオフセット基底。
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64bit の乗数。
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64bit ハッシャ。辞書フィンガープリント用。
/// 暗号強度は不要で、依存最小主義(§7)のため外部クレートを避けて自前実装する。
#[derive(Debug)]
struct FnvHasher(u64);

impl Default for FnvHasher {
    fn default() -> Self {
        Self(FNV_OFFSET_BASIS)
    }
}

impl FnvHasher {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

// ---- 辞書の正準エンコード ----
//
// プラットフォーム・処理系バージョンに依存しない固定エンコード:
// 整数は u64 リトルエンディアン、文字列は長さ前置 + UTF-8、Option/enum は判別タグ 1 バイト。
// 各構造体はフィールドを残さず分配束縛し、フィールド追加時にここがコンパイルエラーに
// なることで「内容が変わったのに指紋が変わらない」事故を防ぐ。

fn hash_u64(hasher: &mut FnvHasher, value: u64) {
    hasher.write(&value.to_le_bytes());
}

fn hash_str(hasher: &mut FnvHasher, value: &str) {
    hash_u64(hasher, value.len() as u64);
    hasher.write(value.as_bytes());
}

fn hash_bool(hasher: &mut FnvHasher, value: bool) {
    hasher.write(&[u8::from(value)]);
}

fn hash_opt_f64(hasher: &mut FnvHasher, value: Option<f64>) {
    match value {
        None => hasher.write(&[0]),
        Some(v) => {
            hasher.write(&[1]);
            hash_u64(hasher, v.to_bits());
        }
    }
}

fn hash_axis(hasher: &mut FnvHasher, axis: &AxisConfig) {
    let AxisConfig {
        id,
        selection,
        min_confidence,
        collect_unmatched,
        unmatched_suffixes,
        priority_field,
        match_fields,
    } = axis;
    hash_str(hasher, &id.0);
    match selection {
        SelectionPolicy::TopN { max_count } => {
            hasher.write(&[0]);
            hash_u64(hasher, *max_count as u64);
        }
        SelectionPolicy::Threshold => hasher.write(&[1]),
    }
    hash_opt_f64(hasher, *min_confidence);
    hash_bool(hasher, *collect_unmatched);
    hash_u64(hasher, unmatched_suffixes.len() as u64);
    for suffix in unmatched_suffixes {
        hash_str(hasher, suffix);
    }
    match priority_field {
        None => hasher.write(&[0]),
        Some(field) => {
            hasher.write(&[1]);
            hash_str(hasher, &field.0);
        }
    }
    hash_u64(hasher, match_fields.len() as u64);
    for field in match_fields {
        hash_str(hasher, &field.0);
    }
}

fn hash_field(hasher: &mut FnvHasher, field: &FieldConfig) {
    let FieldConfig {
        id,
        base_confidence,
        collect_unmatched,
    } = field;
    hash_str(hasher, &id.0);
    hash_u64(hasher, base_confidence.to_bits());
    hash_bool(hasher, *collect_unmatched);
}

fn hash_tag(hasher: &mut FnvHasher, tag: &TagDef) {
    let TagDef {
        id,
        label,
        synonyms,
        enabled,
        min_confidence,
    } = tag;
    hash_str(hasher, &id.0);
    hash_str(hasher, label);
    hash_u64(hasher, synonyms.len() as u64);
    for synonym in synonyms {
        let Synonym {
            surface,
            id: synonym_id,
            enabled: synonym_enabled,
        } = synonym;
        hash_str(hasher, surface);
        hash_str(hasher, &synonym_id.0);
        hash_bool(hasher, *synonym_enabled);
    }
    hash_bool(hasher, *enabled);
    hash_opt_f64(hasher, *min_confidence);
}

fn hash_filter(hasher: &mut FnvHasher, filter: &ContextFilter) {
    let ContextFilter {
        id,
        patterns,
        action,
        applies_to,
        window_chars,
    } = filter;
    hash_str(hasher, &id.0);
    hash_u64(hasher, patterns.len() as u64);
    for pattern in patterns {
        hash_str(hasher, pattern);
    }
    match action {
        FilterAction::Reject => hasher.write(&[0]),
        FilterAction::Penalize => hasher.write(&[1]),
    }
    hash_u64(hasher, applies_to.len() as u64);
    for axis in applies_to {
        hash_str(hasher, &axis.0);
    }
    match window_chars {
        None => hasher.write(&[0]),
        Some(window) => {
            hasher.write(&[1]);
            hash_u64(hasher, *window as u64);
        }
    }
}

fn hash_rule_tag(hasher: &mut FnvHasher, tag: &RuleTagDef) {
    let RuleTagDef {
        id,
        label,
        rule,
        enabled,
    } = tag;
    hash_str(hasher, &id.0);
    hash_str(hasher, label);
    hash_str(hasher, rule);
    hash_bool(hasher, *enabled);
}

/// 辞書一式・フィールド宣言・置換テーブル・文脈フィルタ・rule 型タグから決定的な
/// `pipeline_version` を算出する(§5.6)。
///
/// エンコードは正準(リトルエンディアン固定・長さ前置)のため、同一内容からは
/// プラットフォーム・Rust バージョンを跨いでも同一のバージョンが得られる。
/// フィールド宣言(欄 ID・基礎点・`collect_unmatched`)の変更もバージョンに反映される。
///
/// `code_version` にはコード側のバージョンを呼び出し側が渡す。正規化チェーンの挙動は
/// 依存クレート(unicode-normalization の Unicode 表など)にも左右されるため、
/// アプリの git commit hash など Cargo.lock の変更も反映される版を渡すこと。
/// 同義語 1 件の有効・無効の切り替えでもバージョンは変わる。
#[must_use]
pub fn pipeline_version(
    code_version: &str,
    dicts: &DictionarySet,
    fields: &[FieldConfig],
    rules: &[ReplacementRule],
    context_filters: &[ContextFilter],
    rule_tags: &[(AxisId, Vec<RuleTagDef>)],
) -> String {
    let mut hasher = FnvHasher::default();
    hash_u64(&mut hasher, dicts.axes().len() as u64);
    for (axis, tags) in dicts.iter_axes() {
        hash_axis(&mut hasher, axis);
        hash_u64(&mut hasher, tags.len() as u64);
        for tag in tags {
            hash_tag(&mut hasher, tag);
        }
    }
    hash_u64(&mut hasher, fields.len() as u64);
    for field in fields {
        hash_field(&mut hasher, field);
    }
    hash_u64(&mut hasher, rules.len() as u64);
    for rule in rules {
        let ReplacementRule { from, to } = rule;
        hash_str(&mut hasher, from);
        hash_str(&mut hasher, to);
    }
    hash_u64(&mut hasher, context_filters.len() as u64);
    for filter in context_filters {
        hash_filter(&mut hasher, filter);
    }
    hash_u64(&mut hasher, rule_tags.len() as u64);
    for (axis, tags) in rule_tags {
        hash_str(&mut hasher, &axis.0);
        hash_u64(&mut hasher, tags.len() as u64);
        for tag in tags {
            hash_rule_tag(&mut hasher, tag);
        }
    }
    format!("{code_version}+dict-{:016x}", hasher.finish())
}

/// `serde_json` のエラーをステージ別に分類する。
/// 下流 writer 由来の I/O 障害は [`PublishError::Io`]、それ以外(データ起因)は
/// [`PublishError::Serialize`] へ写す(監査ログのステージ分類を正確に保つため)。
fn classify_json_error(error: serde_json::Error) -> PublishError {
    if error.is_io() {
        PublishError::Io(std::io::Error::from(error))
    } else {
        PublishError::Serialize(error)
    }
}

/// [`ExtractedJob`] の列を JSONL(1 行 = 1 件、出自込み)で書き出す。
///
/// # Errors
///
/// 出力先への書き込み失敗は [`PublishError::Io`]、
/// シリアライズ失敗(データ起因)は [`PublishError::Serialize`] を返す。
pub fn write_jsonl<W: Write>(writer: &mut W, jobs: &[ExtractedJob]) -> Result<(), PublishError> {
    for job in jobs {
        serde_json::to_writer(&mut *writer, job).map_err(classify_json_error)?;
        writer.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dictionaries::SelectionPolicy;
    use crate::models::{AxisId, FieldId};
    use crate::testutil::{axis, field_configs, raw_job, synonym, tag};

    fn fnv64(bytes: &[u8]) -> u64 {
        let mut hasher = FnvHasher::default();
        hasher.write(bytes);
        hasher.finish()
    }

    #[test]
    fn fnv1a_matches_known_vectors() {
        // 既知のテストベクタ: FNV-1a 64bit
        assert_eq!(fnv64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    fn sample_set(surface: &str) -> DictionarySet {
        DictionarySet::new(
            vec![axis("a", SelectionPolicy::TopN { max_count: 1 }, Some(0.7))],
            vec![(
                AxisId("a".to_string()),
                vec![tag("t1", "T1", vec![synonym(surface, "s_001")])],
            )],
        )
        .unwrap()
    }

    fn threshold_set() -> DictionarySet {
        let mut axis = axis("b", SelectionPolicy::Threshold, None);
        axis.collect_unmatched = true;
        axis.unmatched_suffixes = vec!["員".to_string()];
        let mut strict = tag("t2", "T2", vec![synonym("表層", "s_010")]);
        strict.min_confidence = Some(0.9);
        DictionarySet::new(vec![axis], vec![(AxisId("b".to_string()), vec![strict])]).unwrap()
    }

    /// 優先フィールドを付けた 1 軸のセットを組み立てる。
    fn priority_set(priority: Option<&str>) -> DictionarySet {
        let mut axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
        axis.priority_field = priority.map(|field| FieldId(field.to_string()));
        DictionarySet::new(
            vec![axis],
            vec![(
                AxisId("a".to_string()),
                vec![tag("t1", "T1", vec![synonym("表層", "s_001")])],
            )],
        )
        .unwrap()
    }

    #[test]
    fn pipeline_version_encodes_priority_field_variants() {
        // 優先フィールドの有無・ID がすべて別バージョンになる(エンコード経路の一意性)
        let versions: Vec<String> = [
            None,
            Some("title"),
            Some("job"),
            Some("facility"),
            Some("employment"),
            Some("body"),
        ]
        .into_iter()
        .map(|priority| pipeline_version("code", &priority_set(priority), &[], &[], &[], &[]))
        .collect();
        let unique: std::collections::BTreeSet<&String> = versions.iter().collect();
        assert_eq!(unique.len(), versions.len());
    }

    #[test]
    fn pipeline_version_is_deterministic() {
        let rules = vec![];
        let v1 = pipeline_version("abc123", &sample_set("エンジニア"), &[], &rules, &[], &[]);
        let v2 = pipeline_version("abc123", &sample_set("エンジニア"), &[], &rules, &[], &[]);
        assert_eq!(v1, v2);
        assert!(v1.starts_with("abc123+dict-"));
    }

    #[test]
    fn pipeline_version_encoding_is_pinned() {
        // 正準エンコードの意図しない変更(=既存レコード全件の再処理化)を検知する固定値。
        // エンコード仕様を意図して変えた場合のみ、この期待値を更新する。
        // 入力は共有ヘルパーに依存せずここに固定し、フィクスチャ都合の変更でピン値が
        // 動かないようにする(collect_unmatched の真偽両枝をエンコードに通す)
        let rules = vec![ReplacementRule {
            from: "サーバ".to_string(),
            to: "サーバー".to_string(),
        }];
        let fields = vec![
            FieldConfig {
                id: FieldId("pinned_a".to_string()),
                base_confidence: 0.9,
                collect_unmatched: true,
            },
            FieldConfig {
                id: FieldId("pinned_b".to_string()),
                base_confidence: 0.6,
                collect_unmatched: false,
            },
        ];
        assert_eq!(
            pipeline_version("code", &sample_set("エンジニア"), &fields, &rules, &[], &[]),
            "code+dict-00845c1dbc3c5d09"
        );
    }

    #[test]
    fn pipeline_version_changes_with_match_fields() {
        // 軸の照合対象限定(match_fields)の有無・内容が別バージョンになる
        let restricted = {
            let mut axis = axis("a", SelectionPolicy::Threshold, Some(0.7));
            axis.match_fields = vec![FieldId("employment".to_string())];
            DictionarySet::new(
                vec![axis],
                vec![(
                    AxisId("a".to_string()),
                    vec![tag("t1", "T1", vec![synonym("表層", "s_001")])],
                )],
            )
            .unwrap()
        };
        let unrestricted = priority_set(None);
        assert_ne!(
            pipeline_version("code", &restricted, &[], &[], &[], &[]),
            pipeline_version("code", &unrestricted, &[], &[], &[], &[])
        );
    }

    #[test]
    fn pipeline_version_changes_when_fields_change() {
        // フィールド宣言(基礎点・collect_unmatched・id)が変わるとバージョンが変わる
        let set = sample_set("エンジニア");
        let base = field_configs();
        let mut renamed = field_configs();
        renamed[0].id = FieldId("headline".to_string());
        let mut rescored = field_configs();
        rescored[0].base_confidence = 0.8;
        let mut recollected = field_configs();
        recollected[0].collect_unmatched = false;
        let versions: Vec<String> = [base, renamed, rescored, recollected]
            .iter()
            .map(|fields| pipeline_version("code", &set, fields, &[], &[], &[]))
            .collect();
        let unique: std::collections::BTreeSet<&String> = versions.iter().collect();
        assert_eq!(unique.len(), versions.len());
    }

    #[test]
    fn pipeline_version_covers_threshold_axes_and_per_tag_settings() {
        // Threshold 枝・collect_unmatched・unmatched_suffixes・タグ個別 min_confidence の
        // エンコード経路を通す
        let v1 = pipeline_version("abc123", &threshold_set(), &[], &[], &[], &[]);
        assert!(v1.starts_with("abc123+dict-"));
        assert_eq!(
            v1,
            pipeline_version("abc123", &threshold_set(), &[], &[], &[], &[])
        );
    }

    #[test]
    fn pipeline_version_changes_when_dictionary_changes() {
        let rules = vec![];
        let v1 = pipeline_version("abc123", &sample_set("エンジニア"), &[], &rules, &[], &[]);
        let v2 = pipeline_version("abc123", &sample_set("技師"), &[], &rules, &[], &[]);
        assert_ne!(v1, v2);
    }

    #[test]
    fn pipeline_version_changes_when_rules_change() {
        let set = sample_set("エンジニア");
        let v1 = pipeline_version("abc123", &set, &[], &[], &[], &[]);
        let v2 = pipeline_version(
            "abc123",
            &set,
            &[],
            &[ReplacementRule {
                from: "サーバ".to_string(),
                to: "サーバー".to_string(),
            }],
            &[],
            &[],
        );
        assert_ne!(v1, v2);
    }

    #[test]
    fn pipeline_version_changes_when_filters_change() {
        use crate::models::{AxisId as Axis, RuleId};
        let set = sample_set("エンジニア");
        let filter = ContextFilter {
            id: RuleId("ctx_1".to_string()),
            patterns: vec!["準備中".to_string()],
            action: FilterAction::Reject,
            applies_to: vec![Axis("a".to_string())],
            window_chars: Some(10),
        };
        let v1 = pipeline_version("abc123", &set, &[], &[], &[], &[]);
        let v2 = pipeline_version("abc123", &set, &[], &[], std::slice::from_ref(&filter), &[]);
        let mut widened = filter;
        widened.window_chars = None;
        let v3 = pipeline_version("abc123", &set, &[], &[], &[widened], &[]);
        assert_ne!(v1, v2);
        assert_ne!(v2, v3);
    }

    fn sample_job() -> ExtractedJob {
        ExtractedJob {
            raw: raw_job("タイトル", None, None, "本文"),
            assignments: Vec::new(),
            unmatched: Vec::new(),
            pipeline_version: "test+dict-0000000000000000".to_string(),
        }
    }

    #[test]
    fn write_jsonl_emits_one_line_per_job() {
        let mut buf = Vec::new();
        write_jsonl(&mut buf, &[sample_job(), sample_job()]).unwrap();
        let text = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            let parsed: ExtractedJob = serde_json::from_str(line).unwrap();
            assert_eq!(
                parsed.raw.fields.get(&FieldId("title".to_string())),
                Some(&"タイトル".to_string())
            );
        }
        assert!(text.ends_with('\n'));
    }

    /// 指定バイト数まで受け付けて以後失敗する Writer(エラー経路テスト用)。
    struct FailAfter {
        budget: usize,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.len() > self.budget {
                return Err(std::io::Error::other("writer failed"));
            }
            self.budget -= buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn classify_json_error_separates_io_from_data_errors() {
        // データ起因(構文エラー)→ Serialize
        let syntax = serde_json::from_str::<ExtractedJob>("x").unwrap_err();
        assert!(matches!(
            classify_json_error(syntax),
            PublishError::Serialize(_)
        ));
        // writer 由来の I/O 障害 → Io
        let mut writer = FailAfter { budget: 0 };
        let io = serde_json::to_writer(&mut writer, &sample_job()).unwrap_err();
        assert!(matches!(classify_json_error(io), PublishError::Io(_)));
        assert!(writer.flush().is_ok());
    }

    #[test]
    fn write_jsonl_maps_body_write_io_failure_to_io() {
        // JSON 本体書き込み中の I/O 障害は Serialize ではなく Io として報告される
        let mut writer = FailAfter { budget: 0 };
        let err = write_jsonl(&mut writer, &[sample_job()]).unwrap_err();
        assert!(matches!(err, PublishError::Io(_)));
    }

    #[test]
    fn write_jsonl_maps_newline_write_failure() {
        let json_len = serde_json::to_vec(&sample_job()).unwrap().len();
        let mut writer = FailAfter { budget: json_len };
        let err = write_jsonl(&mut writer, &[sample_job()]).unwrap_err();
        assert!(matches!(err, PublishError::Io(_)));
    }
}
