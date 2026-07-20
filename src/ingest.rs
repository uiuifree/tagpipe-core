//! Ingest 段の抽象(§5.1)。
//!
//! core は [`SourceAdapter`] トレイトのみを定義し、ソース別アダプタの実装は
//! アプリケーション側の責務とする(§11.2 の拡張点)。
//!
//! # 実装例
//!
//! ```
//! use tagpipe_core::error::IngestError;
//! use tagpipe_core::ingest::{IngestOutcome, SourceAdapter};
//! use tagpipe_core::models::{RawJob, SourceId};
//!
//! /// 取得済みレコードをそのまま流すだけのアダプタ。
//! struct StaticSource {
//!     jobs: Vec<RawJob>,
//! }
//!
//! impl SourceAdapter for StaticSource {
//!     fn source_id(&self) -> SourceId {
//!         SourceId("static:example".into())
//!     }
//!
//!     fn ingest(&mut self) -> Result<IngestOutcome, IngestError> {
//!         Ok(IngestOutcome {
//!             jobs: std::mem::take(&mut self.jobs),
//!             errors: Vec::new(),
//!         })
//!     }
//! }
//!
//! let mut source = StaticSource { jobs: Vec::new() };
//! assert_eq!(source.source_id().0, "static:example");
//! assert!(source.ingest().unwrap().jobs.is_empty());
//! ```

use crate::error::IngestError;
use crate::models::{RawJob, SourceId};

/// 取り込み結果。レコード単位のエラーは隔離し、パイプラインを止めない(§5.1)。
#[derive(Debug, Default)]
pub struct IngestOutcome {
    /// 統一スキーマ [`RawJob`] へ変換できたレコード。
    pub jobs: Vec<RawJob>,
    /// 隔離されたレコード単位のエラー。
    pub errors: Vec<IngestError>,
}

/// ソース別アダプタのプロトコル(§5.1)。
pub trait SourceAdapter {
    /// このアダプタが扱う入力ソースの識別子。
    fn source_id(&self) -> SourceId;

    /// 入力ソース全体を読み込み、統一スキーマへ変換する。
    ///
    /// # Errors
    ///
    /// ソース全体が読めない場合(ファイルが開けない等)のみ `Err` を返す。
    /// 未知の入力形式・必須欄欠損などレコード単位の問題は
    /// [`IngestOutcome::errors`] へ隔離し、処理を続行する。
    fn ingest(&mut self) -> Result<IngestOutcome, IngestError>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::raw_job;

    /// トレイトの実装例を兼ねたメモリ内アダプタ。
    struct StaticAdapter {
        drained: bool,
    }

    impl SourceAdapter for StaticAdapter {
        fn source_id(&self) -> SourceId {
            SourceId("test:static".to_string())
        }

        fn ingest(&mut self) -> Result<IngestOutcome, IngestError> {
            if self.drained {
                return Err(IngestError::Malformed {
                    record: "*".to_string(),
                    reason: "取り込み済み".to_string(),
                });
            }
            self.drained = true;
            let mut outcome = IngestOutcome::default();
            outcome.jobs.push(raw_job("タイトル", None, None, "本文"));
            outcome.errors.push(IngestError::MissingField {
                record: "row:2".to_string(),
                field: "title",
            });
            Ok(outcome)
        }
    }

    #[test]
    fn adapter_isolates_record_errors_from_jobs() {
        let mut adapter = StaticAdapter { drained: false };
        assert_eq!(adapter.source_id().0, "test:static");
        let outcome = adapter.ingest().unwrap();
        assert_eq!(outcome.jobs.len(), 1);
        assert_eq!(outcome.errors.len(), 1);
        assert!(adapter.ingest().is_err());
    }
}
