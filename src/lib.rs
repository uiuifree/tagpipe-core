//! # tagpipe-core
//!
//! **Dictionary-based, explainable / auditable tagging & attribute-extraction
//! pipeline engine.** — deterministic Aho-Corasick matching over normalized
//! (Japanese-aware) text, with full provenance for every assignment.
//!
//! 辞書ベースの説明可能な(explainable / auditable)属性抽出・タグ付与パイプラインの
//! 業界非依存エンジン。
//!
//! 中核は決定的な辞書マッチであり、確率的 NER の代替ではなく対極に立つ:
//! すべての付与に出自 ID([`models::RuleId`])があり、ID 単位で無効化 → 再処理できる。
//!
//! ## 設計原則
//!
//! - **精度優先の非対称設計**: 全属性で「誤付与 >> 付け漏れ」のコスト非対称を前提とする。
//!   確信がなければ付与しない(閾値未達・検証不能な構成は fail-closed)
//! - **出自の完全記録**: すべての付与は「どの入力欄の・どの位置の・どの表現から・
//!   どのルールで」を [`models::Attribution`] として保存し、遡及再処理を可能にする
//! - **決定性**: 同じ入力 + 同じ辞書からは常に同じ出力が得られる。辞書内容は
//!   `pipeline_version` にハッシュとして埋め込まれ、辞書変更時の再処理対象を機械的に判定できる
//!
//! ## 構成
//!
//! | モジュール | 役割 |
//! |---|---|
//! | [`ingest`][] | ソース別アダプタのプロトコル(実装はアプリケーション側) |
//! | [`normalize`][] | 文字正規化チェーン + 元位置への逆引き表 |
//! | [`dictionaries`][] | 軸・タグ・同義語のスキーマと YAML ローダー |
//! | [`extract`][] | Aho-Corasick 辞書マッチ |
//! | [`score`][] | 信頼度算出と軸ごとの選抜ポリシー |
//! | [`publish`][] | JSONL 出力と `pipeline_version` 算出 |
//! | [`audit`][] | explain レポート(どのルールがどの文章に一致し、どう判定されたか) |
//! | [`queue`][] | 未マッチ表現の集計・再処理(§5.7) |
//! | [`pipeline`][] | 上記を貫通させる組み立て |
//! | [`models`][] | 入出力データモデルと newtype ID 群 |
//! | [`error`][] | ステージ別の型付きエラー |
//!
//! 職種・施設形態・強みタグといった業界概念は core には現れない。
//! それらはすべて「軸([`models::AxisId`])」の実例であり、辞書 YAML
//! (または Rust コードで直接構築した [`dictionaries::DictionarySet`])で宣言する。
//!
//! ## クイックスタート
//!
//! YAML から辞書を読み込み、1 レコードを処理する最小例:
//!
//! ```
//! use tagpipe_core::dictionaries::{self, DictionarySet};
//! use tagpipe_core::models::{AxisId, FieldId, RawJob, SourceId};
//! use tagpipe_core::pipeline::{Pipeline, PipelineConfig};
//!
//! # fn main() -> Result<(), tagpipe_core::error::DictionaryError> {
//! let axes = dictionaries::parse_axes(
//!     r"
//! axes:
//!   - id: role
//!     selection: top_n
//!     max_count: 2
//!     min_confidence: 0.7
//! ",
//!     "axes.yaml",
//! )?;
//! let tags = dictionaries::parse_tags(
//!     r"
//! - id: engineer
//!   label: エンジニア
//!   synonyms:
//!     - {surface: エンジニア, id: r_001}
//!     - {surface: 技師, id: r_002}
//! ",
//!     "roles.yaml",
//! )?;
//! // 照合対象フィールド(欄 ID と基礎点)は呼び出し側が宣言する。core は欄を知らない
//! let fields = dictionaries::parse_fields(
//!     r"
//! fields:
//!   - {id: title, base_confidence: 0.9}
//!   - {id: body, base_confidence: 0.6}
//! ",
//!     "fields.yaml",
//! )?;
//! let dicts = DictionarySet::new(axes, vec![(AxisId("role".into()), tags)])?;
//! let pipeline = Pipeline::new(&PipelineConfig {
//!     dictionaries: &dicts,
//!     fields: &fields,        // 照合対象フィールドの宣言
//!     replacement_rules: &[], // 表記ゆれ置換テーブル(§5.2)
//!     context_filters: &[],   // 文脈フィルタ(§4.4)
//!     rule_tags: &[],         // rule 型タグ(§4.3)
//!     // code_version にはデプロイ単位を特定できる版(アプリの git commit hash 等)。
//!     // 正規化挙動は依存クレートにも左右されるため Cargo.lock の変更も反映される版が望ましい
//!     code_version: "git-0123abcd",
//! })?;
//!
//! let job = RawJob {
//!     source_id: SourceId("csv:example".into()),
//!     external_id: "J001".into(),
//!     fetched_at: chrono::Utc::now(),
//!     fields: std::collections::BTreeMap::from([
//!         // 半角カナも正規化されて照合される
//!         (FieldId("title".into()), "ｴﾝｼﾞﾆｱ募集".to_string()),
//!     ]),
//!     raw_payload: serde_json::Value::Null,
//! };
//! let extracted = pipeline.process(job);
//!
//! let assignment = &extracted.assignments[0];
//! assert_eq!(assignment.tag.0, "engineer");
//! // 付与には必ず出自(どの欄・どの位置・どの表現・どのルール)が残る
//! assert_eq!(assignment.attributions[0].field.0, "title");
//! assert_eq!(assignment.attributions[0].matched_surface, "エンジニア");
//! assert_eq!(assignment.attributions[0].rule_id.0, "r_001");
//! # Ok(())
//! # }
//! ```

mod actrie;
pub mod audit;
pub mod dictionaries;
pub mod error;
pub mod extract;
pub mod ingest;
pub mod models;
pub mod normalize;
pub mod pipeline;
pub mod publish;
pub mod queue;
pub mod score;
#[cfg(test)]
pub(crate) mod testutil;
