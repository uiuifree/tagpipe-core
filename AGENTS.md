# AGENTS.md — tagpipe-core 開発ガイド(人間・AI エージェント共通)

業界非依存の「辞書ベース・説明可能タグ付与パイプライン」エンジン。単体クレート構成
(Cargo workspace にしない)。業界実装(アダプタ・辞書 YAML・パーサー)は別リポジトリの責務。

## コマンド

```bash
cargo test                                   # 単体 + 統合 + doctest
cargo fmt --check                            # フォーマット検査
cargo clippy --all-targets -- -D warnings    # pedantic 有効、警告ゼロ必須
cargo machete                                # 未使用依存の検査
# 行 100% 相当のゲート。「1」は複数テストバイナリ統合時の LLVM 集計アーティファクト分
# (HTML レポートで全行 covered を確認済み)。実未カバー行の増加は検出される
cargo llvm-cov --fail-under-functions 100 --fail-uncovered-lines 1
cargo doc --no-deps                          # rustdoc(broken link は deny)
```

すべて CI(.github/workflows/ci.yaml)で強制される。PR 前に全部通すこと。

## 絶対規約(コードレビューで落ちる項目)

- `unwrap()` / `expect()` は本番パス禁止(テストのみ `#[allow(clippy::unwrap_used)]`)
- `unsafe` 禁止、デッドコード禁止(`dead_code` / `unused` は deny)
- 公開 API に doc コメント必須(`missing_docs` deny)。ドキュメントは日本語、識別子は原語
- マジックナンバー禁止(定数化)。エラーは thiserror でステージ別に型付け(anyhow 禁止)
- 依存追加は原則禁止。追加する場合は Cargo.toml のコメントと PR で理由を明記
- 過剰実装の抑制: 要求されたフェーズの機能以外(将来要件の先取り・未使用の抽象)を足さない

## 設計不変条件(壊してはいけない性質)

- **fail-closed**: 閾値が定まらない構成・確信の持てない候補には何も付与しない
- **決定性**: 同じ入力 + 同じ辞書 → バイト単位で同じ出力。順序はすべて明示的にソート
- **出自の完全性**: 付与には必ず 1 件以上の `Attribution`(欄・span・表現・rule ID・信頼度)
- **業界非依存**: core のコード・API・テスト共通部に業界語(職種等)を入れない。軸 ID のみ。
  照合対象フィールド(名前・基礎点)も呼び出し側が `FieldConfig` で宣言し、core は欄を知らない
- **正規化の整合**: 辞書表層と入力は必ず同一の `NormalizeChain` を通す。offset map の
  char 境界保証(proptest)を維持する
- **軸内 leftmost-longest / 軸間独立**: extract の重なり解決の意味論を変えない

## テスト運用

- ゴールデンテスト: `tests/golden.rs`(insta)。辞書 fixture 変更時は差分を確認して
  `INSTA_UPDATE=always cargo test` または `cargo insta review` でスナップショット更新
- 誤爆パターンが見つかったら、修正と同時に回帰テストケースを追加する
- カバレッジ 100% が落ちたら、未カバー行は `cargo llvm-cov --show-missing-lines` で特定

## モジュール地図

| パス | 役割 |
|---|---|
| `src/models.rs` | 入出力モデル・newtype ID 群 |
| `src/normalize/` | NFKC/書式文字除去 + 空白圧縮 + 置換テーブル(事前正規化・固定点反復)、OffsetMap 逆引き |
| `src/dictionaries/` | 軸/タグ/同義語/フィールド宣言スキーマ、YAML ローダー、意味検証 |
| `src/extract/` | daachorse 統合オートマトン、軸内 leftmost-longest |
| `src/score/` | top_n / threshold 選抜、文脈フィルタ適用(context.rs)。基礎点は呼び出し側宣言 |
| `src/audit/` | explain レポート型(全ヒット・rule 評価の判定内訳) |
| `src/queue/` | 未マッチ候補の収集・集計 CSV・reprocess(§5.7) |
| `src/extract/rule_engine.rs` | rule 式評価器(比較 + 四則演算のみ、Facts は呼び出し側供給) |
| `src/publish/` | JSONL 出力、pipeline_version(FNV-1a 辞書ハッシュ) |
| `src/pipeline.rs` | 上記の組み立て(Normalize → Extract → Score) |
| `src/ingest.rs` | SourceAdapter trait(レコード単位エラー隔離) |
| `src/actrie.rs` | daachorse 構築の内部ヘルパー(pub(crate)) |
| `src/testutil.rs` | テスト専用ビルダー(cfg(test)) |
