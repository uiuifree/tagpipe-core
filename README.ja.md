# tagpipe-core

**辞書ベースの説明可能(explainable / auditable)な属性抽出・タグ付与パイプラインエンジン(Rust 製)**

複数ソースの雑多なテキストレコード(求人票・商品フィード・CSV など)に対して、
マスター正規化されたタグ(職種・施設形態・強みなど)を決定的に付与し、
**すべての付与に完全な出自ログ**を残します。

English README: [README.md](README.md)

> **ポジショニング**: 確率的な NER / NLP ライブラリではなく、その対極です。
> 中核は決定的な辞書マッチであり、全付与に同義語エントリ ID が紐づくため、
> 誤爆した 1 エントリだけを無効化して**影響レコードを機械的に再処理**できます。

## 特徴

- **精度優先・fail-closed** — 「誤付与 >> 付け漏れ」のコスト非対称を前提とした設計。
  閾値未達・不明な構成では付与しない
- **出自の完全記録(`Attribution`)** — どの欄・どのバイト位置・どの表現・どのルール・
  どの信頼度で付与されたかをレコード単位で監査可能
- **決定性と再処理** — `pipeline_version` = コードバージョン + 辞書全体の FNV-1a ハッシュ。
  辞書が変われば旧バージョンのレコードを機械的に特定できる
- **業界非依存の core** — 職種・施設形態などはすべて YAML で宣言する「軸(axis)」の実例。
  照合対象の欄(欄 ID・基礎点)も呼び出し側が `fields.yaml` で宣言し、core は
  「タイトル」「本文」すら知らない。API に業界語は現れず、辞書はコード変更なしで
  運用者が育てられる
- **日本語対応の正規化チェーン** — 1 文字単位 NFKC(全半角統一・半角カナ濁点合成)+
  ゼロ幅・書式文字の除去(ZWSP / BOM / ソフトハイフン等)→ 空白圧縮 →
  表記ゆれ置換テーブル(ルールは事前正規化・固定点まで反復適用)。offset map により
  正規化後の位置から元テキスト位置へ逆引きでき、正規化を挟んでも出自が失われない
- **高速** — 全軸・全パターンを 1 つの [daachorse](https://crates.io/crates/daachorse)
  (ダブル配列 Aho-Corasick)オートマトンに統合。重なりの解決は軸ごとの leftmost-longest で、
  軸同士が互いを潰さない

## パイプライン

```text
RawJob(統一入力スキーマ)
   │
   ▼
Normalize ── NFKC/書式文字除去 → 空白圧縮 → 置換テーブル(+ offset map)
   │
   ▼
Extract ──── 単一 Aho-Corasick オートマトン、軸内 leftmost-longest
   │
   ▼
Score ────── 欄別基礎点(呼び出し側が fields.yaml で宣言)
   │         文脈フィルタ(近傍±N文字で reject / ×0.3)→ 軸ごとの選抜:
   │         top_n(排他)| threshold(閾値以上を全採用)
   │         任意で priority_field / match_fields による限定
   ▼
ExtractedJob ── 付与 + 出自ログ + pipeline_version → JSONL
```

## クイックスタート

[README.md](README.md#quick-start) の Quick start、または
[API ドキュメント](https://docs.rs/tagpipe-core)を参照してください。
各モジュールにテスト済みの doctest が付属しています。

## 辞書は宣言的 YAML

```yaml
# axes.yaml — core は「職種」を知らない。ただの軸 ID
axes:
  - id: occupation
    selection: top_n      # スコア上位 N 件を排他選抜(max_count で 1:N 許容)
    max_count: 2
    min_confidence: 0.7
  - id: facility_type
    selection: threshold  # 閾値以上を全部採用
    min_confidence: 0.7
    # 宣言済みの facility 欄にヒットがあるとき、その欄由来の出自を持たない候補を
    # 選抜前に落とす(rule 型タグは対象外)。欄にヒットがなければ全候補から選抜
    priority_field: facility
  - id: employment
    selection: threshold
    min_confidence: 0.7
    match_fields: [employment]  # この軸は列挙した欄のヒットだけを候補にする
```

```yaml
# fields.yaml — 照合対象の欄と基礎点は呼び出し側が宣言。宣言外の欄は照合されない
fields:
  - {id: title, base_confidence: 0.9, collect_unmatched: true}
  - {id: facility, base_confidence: 1.0}
  - {id: employment, base_confidence: 1.0}
  - {id: body, base_confidence: 0.6}
```

```yaml
# occupations.yaml — 同義語 1 件ずつに一意 ID。enabled: false で論理削除 → 再処理
- id: care_manager
  label: ケアマネジャー
  synonyms:
    - {surface: ケアマネジャー, id: syn_010}
    - {surface: ケアマネ,       id: syn_012}
    - {surface: 介護支援専門員, id: syn_013}
```

YAML ローダーは任意ユーティリティであり、`DictionarySet::new` に Rust コードで直接
構築した辞書を渡すこともできます。

## 品質保証

- ロード時の意味検証(ID 重複・軸内表層重複〈正規化後の衝突を含む〉・値域・選抜ポリシー不整合)
- パイプライン構築時の検証: フィールド宣言(空・重複・予約 ID・値域)と軸の相互参照
  (`priority_field` / `match_fields` の未宣言欄参照)は `Pipeline::new` で拒否される
- offset map の proptest(char 境界を破らない・元位置へ必ず逆引きできる)
- insta によるゴールデンテスト(辞書変更の影響はスナップショット差分としてレビュー)
- CI 強制: `rustfmt` / `clippy -D warnings`(pedantic)/ `cargo doc`(rustdoc lint)/
  `cargo-machete` / `cargo llvm-cov --fail-under-functions 100 --fail-uncovered-lines 1`
  (関数カバレッジ 100%。1 行の猶予は複数テストバイナリ統合時の LLVM 集計アーティファクト分)
  に加え、宣言 MSRV(Rust 1.88)でのビルド・テストジョブ

## 文脈フィルタと explain

- **文脈フィルタ**: ヒット近傍(前後 N 文字)の否定・準備中・別施設・資格歓迎などの表現で
  棄却(reject)または減点(×0.3)。YAML(`context_filters.yaml`)で宣言し、軸単位で適用可能
- **`Pipeline::explain`**: 棄却分を含む全ヒットについて「ルール ID・一致表現・文脈スニペット・
  フィルタ発火・最終判定(付与 / フィルタ棄却 / 優先欄除外 / 照合対象外 / 閾値未達 /
  top_n 落ち)」を返す。辞書移行の検証・誤爆調査用

## rule 型タグ・未マッチキュー・再処理

- **rule 型タグ**: 呼び出し側が渡す構造化値(ファクト)への宣言的な数値条件
  (`walk_minutes_from_station <= 10`)。ファクトが無ければ付与しない(推測禁止)。
  式は比較 + 四則演算のみで、ロード時に構文検証される
- **未マッチキュー**: `collect_unmatched` 軸が、`collect_unmatched: true` を宣言した欄から
  未知の候補表現を収集(Sudachi 導入まではサフィックス・ヒューリスティック)。
  `queue` モジュールで頻度集計とレビュー用 CSV 出力
- **再処理**: `queue::reprocess` が旧 `pipeline_version` のレコードだけを処理し直す

## ロードマップ

- 検証段(`Verifier` trait): ローカル ONNX 分類器 → LLM エスカレーション
- Sudachi 正規化形照合(正規化チェーン手順 4)

## MSRV・ライセンス

Rust 1.88+(edition 2024)。

以下のいずれかのライセンスを選択できます(デュアルライセンス):

- Apache License, Version 2.0([LICENSE-APACHE](LICENSE-APACHE) または
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license([LICENSE-MIT](LICENSE-MIT) または
  <https://opensource.org/licenses/MIT>)

明示的な表明がない限り、本プロジェクトへ意図的に提出されたコントリビューションは
(Apache-2.0 ライセンスの定義に従い)追加条件なしに上記のデュアルライセンスで
提供されるものとします。
