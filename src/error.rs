//! ステージ別の型付きエラー(§3)。
//!
//! パイプライン全体は `anyhow` ではなく型付きエラーで伝播する
//! (どのステージで何が起きたかを監査ログに落とすため)。

/// 辞書のロード・検証エラー(Ingest 前の構成段階)。
#[derive(Debug, thiserror::Error)]
pub enum DictionaryError {
    /// 辞書ファイルの読み込みに失敗した。
    #[error("辞書ファイルの読み込みに失敗: {path}: {source}")]
    Io {
        /// 対象ファイルパス。
        path: String,
        /// 元となった I/O エラー。
        #[source]
        source: std::io::Error,
    },
    /// YAML の解析(型・必須欄検証を含む)に失敗した。
    #[error("辞書 YAML の解析に失敗: {path}: {source}")]
    Yaml {
        /// 対象ファイルパス。
        path: String,
        /// 元となった解析エラー。
        #[source]
        source: serde_yaml_ng::Error,
    },
    /// ID 重複・値域逸脱などの意味検証エラー(§7)。
    #[error("辞書の検証エラー: {0}")]
    Validation(String),
}

/// Ingest 段のエラー(§5.1)。レコード単位で隔離し、パイプラインは止めない。
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// 必須欄が欠損している。
    #[error("必須欄が欠損: {field}(record: {record})")]
    MissingField {
        /// ソース内でレコードを特定する識別子(行番号・外部 ID 等)。
        record: String,
        /// 欠損した欄の名前。
        field: &'static str,
    },
    /// 値の形式が不正で解釈できない。
    #[error("値の形式が不正: {field}={value}(record: {record}): {reason}")]
    InvalidValue {
        /// ソース内でレコードを特定する識別子。
        record: String,
        /// 対象の欄の名前。
        field: &'static str,
        /// 実際の値。
        value: String,
        /// 解釈できなかった理由。
        reason: String,
    },
    /// レコード自体が壊れていて読み取れない。
    #[error("レコードの読み取りに失敗(record: {record}): {reason}")]
    Malformed {
        /// ソース内でレコードを特定する識別子。
        record: String,
        /// 読み取れなかった理由。
        reason: String,
    },
    /// 入力ソース全体の読み込みに失敗した(ファイルが開けない等)。
    #[error("入力ソースの読み込みに失敗: {0}")]
    Io(#[from] std::io::Error),
}

/// Publish 段のエラー(§5.6)。
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// 出力先への書き込みに失敗した。
    #[error("出力の書き込みに失敗: {0}")]
    Io(#[from] std::io::Error),
    /// JSON へのシリアライズに失敗した。
    #[error("JSON へのシリアライズに失敗: {0}")]
    Serialize(#[from] serde_json::Error),
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_error_messages_include_context() {
        let io = DictionaryError::Io {
            path: "axes.yaml".to_string(),
            source: std::io::Error::other("boom"),
        };
        assert!(io.to_string().contains("axes.yaml"));

        let yaml_source = serde_yaml_ng::from_str::<usize>("not-a-number").unwrap_err();
        let yaml = DictionaryError::Yaml {
            path: "tags.yaml".to_string(),
            source: yaml_source,
        };
        assert!(yaml.to_string().contains("tags.yaml"));

        let validation = DictionaryError::Validation("dup id".to_string());
        assert!(validation.to_string().contains("dup id"));
    }

    #[test]
    fn ingest_error_messages_include_record() {
        let missing = IngestError::MissingField {
            record: "row:2".to_string(),
            field: "title",
        };
        assert!(missing.to_string().contains("row:2"));
        assert!(missing.to_string().contains("title"));

        let invalid = IngestError::InvalidValue {
            record: "row:3".to_string(),
            field: "fetched_at",
            value: "yesterday".to_string(),
            reason: "RFC3339 ではない".to_string(),
        };
        assert!(invalid.to_string().contains("yesterday"));

        let malformed = IngestError::Malformed {
            record: "row:4".to_string(),
            reason: "列数不一致".to_string(),
        };
        assert!(malformed.to_string().contains("列数不一致"));

        let io = IngestError::from(std::io::Error::other("gone"));
        assert!(io.to_string().contains("gone"));
    }

    #[test]
    fn publish_error_messages_wrap_sources() {
        let io = PublishError::from(std::io::Error::other("disk full"));
        assert!(io.to_string().contains("disk full"));

        let serialize_source = serde_json::from_str::<usize>("x").unwrap_err();
        let serialize = PublishError::from(serialize_source);
        assert!(serialize.to_string().contains("シリアライズ"));
    }
}
