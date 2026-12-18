//! daachorse オートマトン構築の内部共通ヘルパー。
//!
//! normalize(置換テーブル)と extract(辞書マッチ)の双方から使う。
//! パターンの重複・空は呼び出し側が検証してから渡す。構築失敗(規模の上限超え等)は
//! 辞書構成の問題として [`DictionaryError::Validation`] に写像する。

use crate::error::DictionaryError;
use daachorse::{CharwiseDoubleArrayAhoCorasick, CharwiseDoubleArrayAhoCorasickBuilder, MatchKind};

/// leftmost-longest 一致のオートマトンを構築する(置換テーブル用)。
pub(crate) fn build_leftmost_longest(
    patvals: Vec<(String, u32)>,
) -> Result<CharwiseDoubleArrayAhoCorasick<u32>, DictionaryError> {
    build(patvals, MatchKind::LeftmostLongest)
}

/// 重複を許す標準一致のオートマトンを構築する(辞書マッチ用)。
pub(crate) fn build_overlapping(
    patvals: Vec<(String, u32)>,
) -> Result<CharwiseDoubleArrayAhoCorasick<u32>, DictionaryError> {
    build(patvals, MatchKind::Standard)
}

fn build(
    patvals: Vec<(String, u32)>,
    kind: MatchKind,
) -> Result<CharwiseDoubleArrayAhoCorasick<u32>, DictionaryError> {
    CharwiseDoubleArrayAhoCorasickBuilder::new()
        .match_kind(kind)
        .build_with_values(patvals)
        .map_err(build_error)
}

/// daachorse の構築エラーを辞書構成の検証エラーに写す。
fn build_error(e: impl std::fmt::Display) -> DictionaryError {
    DictionaryError::Validation(format!("オートマトン構築に失敗: {e}"))
}

/// usize インデックス → u32 パターン値の変換。
/// パターン数が u32 を超えることは実運用上ないが、変換失敗は検証エラーとして扱う。
pub(crate) fn u32_index(index: usize) -> Result<u32, DictionaryError> {
    u32::try_from(index)
        .map_err(|_| DictionaryError::Validation("パターン数が上限を超えました".to_string()))
}

/// u32 パターン値 → usize インデックスの変換(全 64/32bit 環境で無損失)。
pub(crate) fn usize_value(value: u32) -> usize {
    value as usize
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn build_leftmost_longest_prefers_longest_match() {
        let pma =
            build_leftmost_longest(vec![("ab".to_string(), 0), ("abc".to_string(), 1)]).unwrap();
        let matches: Vec<_> = pma.leftmost_find_iter("abc").collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].value(), 1);
    }

    #[test]
    fn build_overlapping_returns_all_matches() {
        let pma = build_overlapping(vec![("ab".to_string(), 0), ("abc".to_string(), 1)]).unwrap();
        let mut values: Vec<u32> = pma
            .find_overlapping_iter("abc")
            .map(|m| m.value())
            .collect();
        values.sort_unstable();
        assert_eq!(values, vec![0, 1]);
    }

    #[test]
    fn u32_index_rejects_overflow_and_converts_back() {
        assert_eq!(u32_index(7).ok(), Some(7));
        let result = u32_index(usize::MAX);
        assert!(matches!(&result, Err(DictionaryError::Validation(_))));
        assert_eq!(usize_value(7), 7);
    }

    #[test]
    fn build_error_is_a_validation_error_with_context() {
        let err = build_error("scale");
        assert!(matches!(&err, DictionaryError::Validation(_)));
        assert!(err.to_string().contains("オートマトン構築に失敗: scale"));
    }
}
