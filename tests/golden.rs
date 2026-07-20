//! ゴールデンテスト(§8)。
//!
//! 固定入力 → 固定出力 JSONL を insta スナップショットで固定する。
//! 辞書フィクスチャの変更時は差分が意図通りかを `cargo insta review` で確認する。
#![allow(clippy::unwrap_used)]

mod common;

use tagpipe_core::models::{ExtractedJob, RawJob, SourceId};
use tagpipe_core::pipeline::Pipeline;
use tagpipe_core::publish;

fn pipeline() -> Pipeline {
    common::load_pipeline("golden-test")
}

fn job(external_id: &str, title: &str, job_field: Option<&str>, body: &str) -> RawJob {
    RawJob {
        source_id: SourceId("csv:golden-fixture".to_string()),
        external_id: external_id.to_string(),
        fetched_at: chrono::DateTime::parse_from_rfc3339("2026-07-15T09:00:00Z")
            .unwrap()
            .to_utc(),
        title: title.to_string(),
        job_field: job_field.map(str::to_string),
        facility_field: None,
        salary_field: None,
        location_field: None,
        body: body.to_string(),
        raw_payload: serde_json::json!({"external_id": external_id}),
    }
}

fn tags_of<'a>(extracted: &'a ExtractedJob, axis: &str) -> Vec<&'a str> {
    extracted
        .assignments
        .iter()
        .filter(|a| a.axis.0 == axis)
        .map(|a| a.tag.0.as_str())
        .collect()
}

#[test]
fn pipeline_output_matches_golden_snapshot() {
    let pipeline = pipeline();
    let jobs = vec![
        // 半角カナ・全角括弧・複数職ヒット(top_n=2 の排他選抜)
        job(
            "J001",
            "工場のエンジニア募集(ﾏﾈｼﾞｬｰ歓迎)",
            Some("技師"),
            "大手工場でのお仕事です。",
        ),
        // 置換テーブル(マネジャ → マネジャー)経由のヒット + 本文のみの低信頼ヒットの棄却
        job("J002", "マネジャ候補募集", None, "在宅勤務は準備中です。"),
        // 無効化済み同義語(助手)は付与されない
        job("J003", "アシスタント/助手", None, ""),
        // 辞書に無い表現のみ → 付与ゼロ
        job("J004", "一般事務のお仕事", None, "特記事項なし"),
        // 文脈フィルタ: 否定(reject)と資格歓迎(penalize)の誤爆抑止
        job(
            "J005",
            "マネジャーの募集ではありません",
            None,
            "エンジニア資格をお持ちの方歓迎。",
        ),
    ];
    let extracted: Vec<ExtractedJob> = jobs.into_iter().map(|j| pipeline.process(j)).collect();

    // スナップショットに依存しない構造検証
    // J001: タイトルの「ﾏﾈｼﾞｬｰ歓迎」は歓迎文脈(penalize)で抑止され、
    // 職種欄+タイトル由来の engineer のみが付与される
    assert_eq!(tags_of(&extracted[0], "role"), vec!["engineer"]);
    assert_eq!(tags_of(&extracted[0], "venue"), vec!["factory"]);
    assert_eq!(tags_of(&extracted[1], "role"), vec!["manager"]);
    assert_eq!(tags_of(&extracted[1], "venue"), Vec::<&str>::new());
    assert_eq!(tags_of(&extracted[2], "role"), vec!["assistant"]);
    assert_eq!(tags_of(&extracted[3], "role"), Vec::<&str>::new());
    assert!(extracted[3].assignments.is_empty());
    // J005: 否定文脈の reject と歓迎文脈の penalize で付与ゼロ
    assert!(extracted[4].assignments.is_empty());

    let mut buf = Vec::new();
    publish::write_jsonl(&mut buf, &extracted).unwrap();
    insta::assert_snapshot!("pipeline_jsonl", String::from_utf8(buf).unwrap());
}
