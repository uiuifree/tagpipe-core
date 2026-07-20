//! 文字正規化チェーン(§5.2)。
//!
//! 順序固定の正規化チェーン(順序が結果に影響するためテストで固定):
//!
//! 1. Unicode NFKC(全半角統一)+ ゼロ幅・書式文字(ZWSP / BOM / ソフトハイフン等)の除去
//! 2. 空白・改行の圧縮(前後トリム + 連続空白を半角スペース 1 個へ)
//! 3. 表記ゆれ置換テーブル(`normalize_table.yaml` 由来、例: サーバ → サーバー)。
//!    ルールの `from` / `to` は手順 1-2 で事前正規化して取り込み、
//!    置換は固定点に達するまで反復適用する(上限 [`MAX_REPLACEMENT_PASSES`] パス)
//!
//! NFKC は元位置への逆引き([`OffsetMap`])を正確に保つため 1 文字単位で適用し、
//! 半角カナの濁点・半濁点(U+3099 / U+309A)のみ直前文字と正準合成する。
//! 文字列全体への一括 NFKC と異なり結合文字の並べ替えは行わないが、
//! 辞書表層もパイプライン入力も同一チェーンを通すため照合は常に整合する。
//!
//! 出力は正規化後テキストと [`OffsetMap`] の組([`NormalizedText`])。
//! `OffsetMap` により正規化後の位置 → 元テキスト位置を逆引きできる(出自ログの正確さのため)。
//!
//! 形態素解析(Sudachi)による正規化形の併産は本チェーンの手順 4 として後続フェーズで追加する。
//!
//! # 例
//!
//! ```
//! use tagpipe_core::normalize::{NormalizeChain, ReplacementRule};
//!
//! # fn main() -> Result<(), tagpipe_core::error::DictionaryError> {
//! let chain = NormalizeChain::new(&[ReplacementRule {
//!     from: "サーバ".into(),
//!     to: "サーバー".into(),
//! }])?;
//!
//! let input = " ｻｰﾊﾞ 管理";
//! let normalized = chain.normalize(input);
//! assert_eq!(normalized.text(), "サーバー 管理");
//!
//! // 正規化後の位置(バイト span)から元テキストの位置へ逆引きできる
//! let span = normalized.map().to_original((0, "サーバー".len())).unwrap();
//! assert_eq!(&input[span.0..span.1], "ｻｰﾊﾞ");
//! # Ok(())
//! # }
//! ```

use crate::actrie;
use crate::error::DictionaryError;
use daachorse::CharwiseDoubleArrayAhoCorasick;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use unicode_normalization::UnicodeNormalization;

/// 濁点(結合文字)。半角カナ `ﾞ` の NFKC 分解で現れる。
const COMBINING_VOICED_MARK: char = '\u{3099}';
/// 半濁点(結合文字)。半角カナ `ﾟ` の NFKC 分解で現れる。
const COMBINING_SEMI_VOICED_MARK: char = '\u{309A}';

/// 置換テーブルの固定点反復の上限パス数。
/// 置換結果が周辺文脈と新たな置換元を構成する場合も正規形へ収束させるための反復で、
/// 病的なルール構成でも停止することを上限で保証する。
pub const MAX_REPLACEMENT_PASSES: usize = 8;

/// 照合を妨げるゼロ幅・書式文字(Unicode Cf 系)。NFKC でも空白圧縮でも消えないため
/// 明示的に除去する。Web/PDF/CSV 由来のテキストに混入しやすい
/// (U+00AD ソフトハイフン、U+200B..U+200F ゼロ幅類・方向制御、
/// U+202A..U+202E 双方向制御、U+2060..U+2064 語結合子等、U+FEFF BOM/ZWNBSP)。
fn is_removed_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{FEFF}'
    )
}

/// 表記ゆれ置換ルール(§5.2 手順 3)。`from` に一致した表現を `to` へ置換する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplacementRule {
    /// 置換元の表現。
    pub from: String,
    /// 置換先の表現。
    pub to: String,
}

/// 正規化後テキスト内の 1 文字が元テキストのどの範囲に対応するか。
#[derive(Debug, Clone, Copy)]
struct CharSpan {
    /// 正規化後テキスト内の開始バイト位置。
    norm_start: usize,
    /// 正規化後テキスト内の終了バイト位置(半開区間)。
    norm_end: usize,
    /// 元テキスト内の開始バイト位置。
    orig_start: usize,
    /// 元テキスト内の終了バイト位置(半開区間)。
    orig_end: usize,
}

/// 正規化後の位置 → 元テキスト位置の逆引き表。
///
/// 生成時に正規化後・元テキスト双方の char 境界に揃っていることが構成的に保証される
/// (span はバイト位置だが、マルチバイト境界を跨ぐ参照は [`OffsetMap::to_original`] が拒否する)。
#[derive(Debug, Clone)]
pub struct OffsetMap {
    entries: Vec<CharSpan>,
}

/// [`OffsetMap::to_original`] のエラー。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OffsetError {
    /// span が空(start >= end)。
    #[error("span が空: ({start}, {end})")]
    EmptySpan {
        /// 開始バイト位置。
        start: usize,
        /// 終了バイト位置。
        end: usize,
    },
    /// span が正規化後テキストの範囲外。
    #[error("span が正規化後テキストの範囲外: ({start}, {end}) / len {len}")]
    OutOfRange {
        /// 開始バイト位置。
        start: usize,
        /// 終了バイト位置。
        end: usize,
        /// 正規化後テキストのバイト長。
        len: usize,
    },
    /// span 端が文字境界に一致しない。
    #[error("span 端が文字境界ではない: {pos}")]
    NotCharBoundary {
        /// 境界に一致しなかったバイト位置。
        pos: usize,
    },
}

impl OffsetMap {
    /// 正規化後テキスト内のバイト span を元テキスト内のバイト span へ逆引きする。
    ///
    /// # Errors
    ///
    /// span が空・範囲外・文字境界不一致の場合は [`OffsetError`] を返す。
    pub fn to_original(&self, span: (usize, usize)) -> Result<(usize, usize), OffsetError> {
        let (start, end) = span;
        if start >= end {
            return Err(OffsetError::EmptySpan { start, end });
        }
        let len = self.entries.last().map_or(0, |e| e.norm_end);
        if end > len {
            return Err(OffsetError::OutOfRange { start, end, len });
        }
        let first_idx = self.entries.partition_point(|e| e.norm_start < start);
        let first = self
            .entries
            .get(first_idx)
            .filter(|e| e.norm_start == start)
            .ok_or(OffsetError::NotCharBoundary { pos: start })?;
        let last = self.entries[first_idx..]
            .iter()
            .take_while(|e| e.norm_end <= end)
            .last()
            .filter(|e| e.norm_end == end)
            .ok_or(OffsetError::NotCharBoundary { pos: end })?;
        Ok((first.orig_start, last.orig_end))
    }
}

/// 正規化結果。正規化後テキストと逆引き表の組。
#[derive(Debug, Clone)]
pub struct NormalizedText {
    text: String,
    map: OffsetMap,
}

impl NormalizedText {
    /// 正規化後テキスト。
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 正規化後 → 元テキスト位置の逆引き表。
    #[must_use]
    pub fn map(&self) -> &OffsetMap {
        &self.map
    }
}

/// 正規化中の 1 文字と、その元テキスト内バイト範囲。
#[derive(Debug, Clone, Copy)]
struct Mapped {
    ch: char,
    orig: (usize, usize),
}

/// 置換テーブルの実行器。leftmost-longest 一致で置換する。
///
/// 置換先(`to`)の表現も恒等パターンとして登録することで、
/// 「サーバー」の中の「サーバ」に再置換して「サーバーー」化する事故を防ぐ。
struct Replacer {
    pma: CharwiseDoubleArrayAhoCorasick<u32>,
    /// パターン値 → 置換先。`None` は恒等(置換しない)パターン。
    outputs: Vec<Option<String>>,
}

/// 順序固定の正規化チェーン(§5.2)。
pub struct NormalizeChain {
    replacer: Option<Replacer>,
}

impl std::fmt::Debug for NormalizeChain {
    // オートマトン(daachorse)が Debug 未実装のため要約のみ出す
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NormalizeChain")
            .field(
                "replacement_patterns",
                &self.replacer.as_ref().map_or(0, |r| r.outputs.len()),
            )
            .finish()
    }
}

impl NormalizeChain {
    /// 置換テーブルから正規化チェーンを構築する。ルールが空なら置換段はスキップされる。
    /// ルールの `from` / `to` は手順 1-2(NFKC + 空白圧縮)で事前正規化して取り込む。
    ///
    /// # Errors
    ///
    /// 事前正規化後のルール検証(空文字・自己置換・重複・置換元と置換先の衝突)に
    /// 失敗した場合は [`DictionaryError::Validation`] を返す。
    pub fn new(rules: &[ReplacementRule]) -> Result<Self, DictionaryError> {
        if rules.is_empty() {
            return Ok(Self { replacer: None });
        }
        // 置換段は手順 1-2 適用後のテキストに走るため、ルールも同じ形へ事前正規化する
        let rules: Vec<ReplacementRule> = rules
            .iter()
            .map(|rule| ReplacementRule {
                from: prenormalize(&rule.from),
                to: prenormalize(&rule.to),
            })
            .collect();
        validate_rules(&rules)?;
        let mut patvals = Vec::new();
        let mut outputs = Vec::new();
        for rule in &rules {
            patvals.push((rule.from.clone(), actrie::u32_index(outputs.len())?));
            outputs.push(Some(rule.to.clone()));
        }
        let identity_patterns: BTreeSet<&str> = rules.iter().map(|r| r.to.as_str()).collect();
        for to in identity_patterns {
            patvals.push((to.to_string(), actrie::u32_index(outputs.len())?));
            outputs.push(None);
        }
        let pma = actrie::build_leftmost_longest(patvals)?;
        Ok(Self {
            replacer: Some(Replacer { pma, outputs }),
        })
    }

    /// 入力テキストを正規化し、逆引き表付きで返す。
    /// 置換段は固定点(それ以上置換が発火しない状態)に達するまで反復適用する。
    #[must_use]
    pub fn normalize(&self, input: &str) -> NormalizedText {
        let mut mapped = compress_whitespace(nfkc_map(input));
        if let Some(replacer) = &self.replacer {
            for _ in 0..MAX_REPLACEMENT_PASSES {
                match replacer.apply(&mapped) {
                    Some(next) => mapped = next,
                    None => break,
                }
            }
        }
        assemble(&mapped)
    }
}

/// 手順 1-2(NFKC + 空白圧縮)のみを適用した文字列。置換ルールの事前正規化に使う。
/// 置換段は正規化済みテキストに対して走るため、ルール側も同じ形へ揃えないと
/// 半角カナ等の `from` が決して発火しない・非正規形の `to` が出力へ混入する。
fn prenormalize(input: &str) -> String {
    compress_whitespace(nfkc_map(input))
        .iter()
        .map(|m| m.ch)
        .collect()
}

/// 置換ルールの意味検証。
fn validate_rules(rules: &[ReplacementRule]) -> Result<(), DictionaryError> {
    let mut froms = BTreeSet::new();
    for rule in rules {
        if rule.from.is_empty() {
            return Err(DictionaryError::Validation(
                "置換ルールの from が空です".to_string(),
            ));
        }
        if rule.to.is_empty() {
            return Err(DictionaryError::Validation(format!(
                "置換ルールの to が空です(from: {})",
                rule.from
            )));
        }
        if rule.from == rule.to {
            return Err(DictionaryError::Validation(format!(
                "置換ルールが自己置換です: {}",
                rule.from
            )));
        }
        if !froms.insert(rule.from.as_str()) {
            return Err(DictionaryError::Validation(format!(
                "置換ルールの from が重複: {}",
                rule.from
            )));
        }
    }
    for rule in rules {
        if froms.contains(rule.to.as_str()) {
            return Err(DictionaryError::Validation(format!(
                "置換先が別ルールの置換元と衝突: {}(from: {})",
                rule.to, rule.from
            )));
        }
    }
    Ok(())
}

/// 手順 1: 1 文字単位の NFKC + 濁点・半濁点の正準合成 + ゼロ幅・書式文字の除去。
fn nfkc_map(input: &str) -> Vec<Mapped> {
    let mut out: Vec<Mapped> = Vec::new();
    for (pos, ch) in input.char_indices() {
        let orig = (pos, pos + ch.len_utf8());
        for normalized in std::iter::once(ch).nfkc() {
            if is_removed_format_char(normalized) {
                continue;
            }
            if matches!(
                normalized,
                COMBINING_VOICED_MARK | COMBINING_SEMI_VOICED_MARK
            ) && let Some(prev) = out.last()
                && let Some(composed) = unicode_normalization::char::compose(prev.ch, normalized)
            {
                let start = prev.orig.0;
                out.pop();
                out.push(Mapped {
                    ch: composed,
                    orig: (start, orig.1),
                });
                continue;
            }
            out.push(Mapped {
                ch: normalized,
                orig,
            });
        }
    }
    out
}

/// 手順 2: 空白・改行の圧縮。連続する空白類を半角スペース 1 個に圧縮し、前後はトリムする。
fn compress_whitespace(mapped: Vec<Mapped>) -> Vec<Mapped> {
    let mut out: Vec<Mapped> = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    for m in mapped {
        if m.ch.is_whitespace() {
            run = Some(run.map_or(m.orig, |(start, _)| (start, m.orig.1)));
            continue;
        }
        if let Some(range) = run.take()
            && !out.is_empty()
        {
            out.push(Mapped {
                ch: ' ',
                orig: range,
            });
        }
        out.push(m);
    }
    out
}

impl Replacer {
    /// 手順 3: 置換テーブルの 1 パス適用。置換で生じた各文字は置換元領域全体の元範囲を
    /// 引き継ぐ。置換(恒等パターン以外)が 1 件も発火しなかった場合は `None` を返し、
    /// 呼び出し側の固定点反復を終了させる。
    fn apply(&self, mapped: &[Mapped]) -> Option<Vec<Mapped>> {
        if mapped.is_empty() {
            return None;
        }
        let text: String = mapped.iter().map(|m| m.ch).collect();
        let mut hits = self.pma.leftmost_find_iter(&text).peekable();
        hits.peek()?;
        let mut char_starts = Vec::with_capacity(mapped.len() + 1);
        let mut byte_pos = 0;
        for m in mapped {
            char_starts.push(byte_pos);
            byte_pos += m.ch.len_utf8();
        }
        char_starts.push(byte_pos);

        let mut out: Vec<Mapped> = Vec::new();
        let mut next_char = 0;
        let mut replaced = false;
        for hit in hits {
            let start_char = char_starts.partition_point(|&p| p < hit.start());
            let end_char = char_starts.partition_point(|&p| p < hit.end());
            out.extend_from_slice(&mapped[next_char..start_char]);
            match &self.outputs[actrie::usize_value(hit.value())] {
                Some(replacement) => {
                    replaced = true;
                    let region = (mapped[start_char].orig.0, mapped[end_char - 1].orig.1);
                    out.extend(replacement.chars().map(|ch| Mapped { ch, orig: region }));
                }
                None => out.extend_from_slice(&mapped[start_char..end_char]),
            }
            next_char = end_char;
        }
        out.extend_from_slice(&mapped[next_char..]);
        replaced.then_some(out)
    }
}

/// 正規化済み文字列と逆引き表を組み立てる。
fn assemble(mapped: &[Mapped]) -> NormalizedText {
    let mut text = String::new();
    let mut entries = Vec::with_capacity(mapped.len());
    for m in mapped {
        let norm_start = text.len();
        text.push(m.ch);
        entries.push(CharSpan {
            norm_start,
            norm_end: text.len(),
            orig_start: m.orig.0,
            orig_end: m.orig.1,
        });
    }
    NormalizedText {
        text,
        map: OffsetMap { entries },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::chain;
    use proptest::prelude::*;

    fn rule(from: &str, to: &str) -> ReplacementRule {
        ReplacementRule {
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    #[test]
    fn nfkc_unifies_fullwidth_ascii() {
        assert_eq!(chain().normalize("ＡＢＣ１２３").text(), "ABC123");
    }

    #[test]
    fn nfkc_expands_compatibility_char_and_maps_to_same_origin() {
        let normalized = chain().normalize("㈱");
        assert_eq!(normalized.text(), "(株)");
        // 展開後の全文字が同一の元文字(3 バイト)へ逆引きされる
        assert_eq!(normalized.map().to_original((0, 1)).unwrap(), (0, 3));
        assert_eq!(normalized.map().to_original((1, 4)).unwrap(), (0, 3));
        assert_eq!(normalized.map().to_original((4, 5)).unwrap(), (0, 3));
    }

    #[test]
    fn halfwidth_katakana_is_normalized_and_voiced_mark_composed() {
        let normalized = chain().normalize("ｹｱﾏﾈｼﾞｬｰ");
        assert_eq!(normalized.text(), "ケアマネジャー");
        // ｼ + ﾞ の 2 文字(6 バイト)が「ジ」1 文字へ合成され、元範囲は結合される
        let ji_start = "ケアマネ".len();
        let ji_end = ji_start + "ジ".len();
        let orig_shi_start = "ｹｱﾏﾈ".len();
        let orig_ji_end = orig_shi_start + "ｼﾞ".len();
        assert_eq!(
            normalized.map().to_original((ji_start, ji_end)).unwrap(),
            (orig_shi_start, orig_ji_end)
        );
    }

    #[test]
    fn semi_voiced_mark_is_composed() {
        assert_eq!(chain().normalize("ﾊﾟｰﾄ").text(), "パート");
    }

    #[test]
    fn voiced_mark_without_composable_base_is_kept() {
        // 先頭の半角濁点は合成先がないため単独で残る(一括 NFKC と同じ挙動)
        assert_eq!(chain().normalize("ﾞア").text(), "\u{3099}ア");
    }

    #[test]
    fn whitespace_runs_are_compressed_and_trimmed() {
        assert_eq!(chain().normalize("  a\n\n b\t c  ").text(), "a b c");
        assert_eq!(chain().normalize("a　b").text(), "a b");
        assert_eq!(chain().normalize("   ").text(), "");
        assert_eq!(chain().normalize("").text(), "");
    }

    #[test]
    fn whitespace_span_maps_to_whole_run() {
        let normalized = chain().normalize("a \n b");
        assert_eq!(normalized.text(), "a b");
        assert_eq!(normalized.map().to_original((1, 2)).unwrap(), (1, 4));
    }

    #[test]
    fn replacement_rewrites_and_identity_protects_longer_form() {
        let chain = NormalizeChain::new(&[rule("サーバ", "サーバー")]).unwrap();
        assert_eq!(chain.normalize("サーバ管理").text(), "サーバー管理");
        assert_eq!(chain.normalize("サーバー管理").text(), "サーバー管理");
    }

    #[test]
    fn replacement_output_maps_to_source_region() {
        let chain = NormalizeChain::new(&[rule("サーバ", "サーバー")]).unwrap();
        let normalized = chain.normalize("旧サーバ室");
        assert_eq!(normalized.text(), "旧サーバー室");
        let rep_start = "旧".len();
        let rep_end = rep_start + "サーバー".len();
        // 置換後の各文字は置換元「サーバ」領域全体へ逆引きされる
        assert_eq!(
            normalized.map().to_original((rep_start, rep_end)).unwrap(),
            ("旧".len(), "旧サーバ".len())
        );
    }

    #[test]
    fn replacement_applies_after_nfkc_and_whitespace() {
        // 全角「サーバ」も NFKC 後に置換対象となる(チェーン順序の固定をテストで保証)
        let chain = NormalizeChain::new(&[rule("サーバ", "サーバー")]).unwrap();
        assert_eq!(chain.normalize(" ｻｰﾊﾞ ").text(), "サーバー");
    }

    #[test]
    fn zero_width_and_format_chars_are_removed() {
        assert_eq!(chain().normalize("エンジ\u{200B}ニア").text(), "エンジニア");
        assert_eq!(chain().normalize("エン\u{00AD}ジニア").text(), "エンジニア");
        assert_eq!(chain().normalize("エンジ\u{200D}ニア").text(), "エンジニア");
        assert_eq!(chain().normalize("\u{FEFF}abc").text(), "abc");
        // BOM 除去後も逆引きは元位置を指す
        let normalized = chain().normalize("\u{FEFF}abc");
        assert_eq!(normalized.map().to_original((0, 1)).unwrap(), (3, 4));
    }

    #[test]
    fn rules_are_prenormalized_before_matching() {
        // 半角カナの from も NFKC 済み入力に対して発火する
        let chain = NormalizeChain::new(&[rule("ｻｰﾊﾞ", "サーバー")]).unwrap();
        assert_eq!(chain.normalize("サーバ室").text(), "サーバー室");
        assert_eq!(chain.normalize("ｻｰﾊﾞ室").text(), "サーバー室");
    }

    #[test]
    fn non_canonical_replacement_target_is_normalized() {
        // 非正規形の to が正規化済みテキストへ混入しない
        let chain = NormalizeChain::new(&[rule("略称", "ｻｰﾊﾞ")]).unwrap();
        let once = chain.normalize("略称管理");
        assert_eq!(once.text(), "サーバ管理");
        assert_eq!(chain.normalize(once.text()).text(), "サーバ管理");
    }

    #[test]
    fn whitespace_only_from_is_rejected_after_prenormalization() {
        let err = NormalizeChain::new(&[rule("　 ", "x")]).unwrap_err();
        assert!(err.to_string().contains("from が空"));
    }

    #[test]
    fn replacement_reaches_fixpoint_across_rule_interactions() {
        // 置換結果 + 周辺文脈が別ルールの置換元を構成しても固定点まで反復して収束する
        let chain = NormalizeChain::new(&[rule("サーバ", "サーバー"), rule("ヴァ", "バ")]).unwrap();
        let normalized = chain.normalize("サーヴァ");
        assert_eq!(normalized.text(), "サーバー");
        // 逆引きは元テキスト全域(置換元領域の結合)を指す
        assert_eq!(
            normalized.map().to_original((0, "サーバー".len())).unwrap(),
            (0, "サーヴァ".len())
        );
        // 固定点到達後は冪等
        assert_eq!(chain.normalize(normalized.text()).text(), "サーバー");
    }

    #[test]
    fn replacement_passes_are_capped() {
        // 9 段の連鎖(パス上限 8 を超える)でも停止し、決定的な途中結果を返す
        let mut rules_vec = vec![rule("ba", "z1")];
        for i in 1..9 {
            rules_vec.push(rule(&format!("bz{i}"), &format!("z{}", i + 1)));
        }
        let chain = NormalizeChain::new(&rules_vec).unwrap();
        // b × 9 + a: 1 パス目で ba→z1、以降 bz1→z2 ... と 1 段ずつ縮む
        assert_eq!(chain.normalize("bbbbbbbbba").text(), "bz8");
    }

    #[test]
    fn empty_rules_skip_replacement_stage() {
        let chain = NormalizeChain::new(&[]).unwrap();
        assert_eq!(chain.normalize("サーバ").text(), "サーバ");
    }

    #[test]
    fn rule_validation_rejects_empty_from() {
        let err = NormalizeChain::new(&[rule("", "x")]).unwrap_err();
        assert!(err.to_string().contains("from が空"));
    }

    #[test]
    fn rule_validation_rejects_empty_to() {
        let err = NormalizeChain::new(&[rule("x", "")]).unwrap_err();
        assert!(err.to_string().contains("to が空"));
    }

    #[test]
    fn rule_validation_rejects_self_replacement() {
        let err = NormalizeChain::new(&[rule("x", "x")]).unwrap_err();
        assert!(err.to_string().contains("自己置換"));
    }

    #[test]
    fn rule_validation_rejects_duplicate_from() {
        let err = NormalizeChain::new(&[rule("x", "y"), rule("x", "z")]).unwrap_err();
        assert!(err.to_string().contains("from が重複"));
    }

    #[test]
    fn rule_validation_rejects_from_to_conflict() {
        let err = NormalizeChain::new(&[rule("a", "b"), rule("b", "c")]).unwrap_err();
        assert!(err.to_string().contains("衝突"));
    }

    #[test]
    fn debug_output_summarizes_chain() {
        assert!(format!("{:?}", chain()).contains("replacement_patterns: 0"));
        let with_rules = NormalizeChain::new(&[rule("サーバ", "サーバー")]).unwrap();
        // from 1 件 + 恒等パターン 1 件
        assert!(format!("{with_rules:?}").contains("replacement_patterns: 2"));
    }

    #[test]
    fn to_original_rejects_invalid_spans() {
        let normalized = chain().normalize("あい");
        let map = normalized.map();
        assert_eq!(
            map.to_original((3, 3)).unwrap_err(),
            OffsetError::EmptySpan { start: 3, end: 3 }
        );
        assert_eq!(
            map.to_original((5, 3)).unwrap_err(),
            OffsetError::EmptySpan { start: 5, end: 3 }
        );
        assert_eq!(
            map.to_original((0, 7)).unwrap_err(),
            OffsetError::OutOfRange {
                start: 0,
                end: 7,
                len: 6
            }
        );
        assert_eq!(
            map.to_original((1, 6)).unwrap_err(),
            OffsetError::NotCharBoundary { pos: 1 }
        );
        assert_eq!(
            map.to_original((0, 2)).unwrap_err(),
            OffsetError::NotCharBoundary { pos: 2 }
        );
        // 単一文字の内部を指す span(start は境界、end は非境界)
        assert_eq!(
            map.to_original((3, 4)).unwrap_err(),
            OffsetError::NotCharBoundary { pos: 4 }
        );
    }

    #[test]
    fn to_original_on_empty_text_is_out_of_range() {
        let normalized = chain().normalize("");
        assert_eq!(
            normalized.map().to_original((0, 1)).unwrap_err(),
            OffsetError::OutOfRange {
                start: 0,
                end: 1,
                len: 0
            }
        );
    }

    #[test]
    fn error_display_messages() {
        assert!(
            OffsetError::EmptySpan { start: 1, end: 1 }
                .to_string()
                .contains("空")
        );
        assert!(
            OffsetError::OutOfRange {
                start: 0,
                end: 9,
                len: 3
            }
            .to_string()
            .contains("範囲外")
        );
        assert!(
            OffsetError::NotCharBoundary { pos: 2 }
                .to_string()
                .contains("文字境界")
        );
    }

    proptest! {
        /// 任意文字列で: 逆引きが char 境界を破らない・単調・全域 span の往復が成立する。
        /// ((?s) で改行も生成対象に含める)
        #[test]
        fn offset_map_preserves_char_boundaries(input in "(?s).{0,40}") {
            let chain = NormalizeChain::new(&[
                rule("サーバ", "サーバー"),
                rule("ヴァ", "バ"),
            ]).unwrap();
            let normalized = chain.normalize(&input);
            let text = normalized.text();
            let mut prev_orig_start = 0usize;
            for (start, ch) in text.char_indices() {
                let end = start + ch.len_utf8();
                let (orig_start, orig_end) = normalized.map().to_original((start, end)).unwrap();
                prop_assert!(orig_start < orig_end);
                prop_assert!(orig_end <= input.len());
                prop_assert!(input.is_char_boundary(orig_start));
                prop_assert!(input.is_char_boundary(orig_end));
                prop_assert!(orig_start >= prev_orig_start);
                prev_orig_start = orig_start;
            }
            if !text.is_empty() {
                let (full_start, full_end) = normalized.map().to_original((0, text.len())).unwrap();
                prop_assert!(input.is_char_boundary(full_start));
                prop_assert!(input.is_char_boundary(full_end));
                prop_assert!(full_start < full_end);
            }
        }

        /// 正規化は冪等: 置換段は固定点まで反復適用されるため、置換ルール付きの
        /// チェーンでも正規化済みテキストを再度正規化して変化しない。
        #[test]
        fn normalize_is_idempotent(input in "(?s).{0,40}") {
            let chain = NormalizeChain::new(&[
                rule("サーバ", "サーバー"),
                rule("ヴァ", "バ"),
            ]).unwrap();
            let once = chain.normalize(&input).text().to_string();
            let twice = chain.normalize(&once).text().to_string();
            prop_assert_eq!(once, twice);
        }

        /// 正規化後テキストに連続空白・前後空白は存在しない(置換ルール付きでも同様)。
        #[test]
        fn normalized_text_has_no_whitespace_runs(input in "(?s).{0,40}") {
            let chain = NormalizeChain::new(&[rule("サーバ", "サーバー")]).unwrap();
            let text = chain.normalize(&input).text().to_string();
            prop_assert!(!text.starts_with(' '));
            prop_assert!(!text.ends_with(' '));
            prop_assert!(!text.contains("  "));
            prop_assert!(text.chars().all(|c| !c.is_whitespace() || c == ' '));
        }
    }
}
