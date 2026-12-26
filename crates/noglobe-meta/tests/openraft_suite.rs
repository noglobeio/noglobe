//! OpenRaft's storage conformance suite run against Noglobe's log store and
//! state machine (ADR-002 adoption gate).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use noglobe_meta::TypeConfig;
use noglobe_meta::log_store::LogStore;
use noglobe_meta::state_machine::StateMachine;
use openraft::StorageError;
use openraft::testing::log::{StoreBuilder, Suite};
use tempfile::TempDir;

struct Builder {
    segment_bytes: u64,
}

impl StoreBuilder<TypeConfig, LogStore, StateMachine, TempDir> for Builder {
    async fn build(&self) -> Result<(TempDir, LogStore, StateMachine), StorageError<TypeConfig>> {
        let dir = tempfile::tempdir().unwrap();
        let log = LogStore::open_with(dir.path().join("log"), self.segment_bytes).unwrap();
        let sm = StateMachine::open_with(dir.path().join("sm"), Some(&log)).unwrap();
        Ok((dir, log, sm))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conformance_default_segments() {
    Suite::test_all(Builder {
        segment_bytes: noglobe_meta::log_store::DEFAULT_SEGMENT_BYTES,
    })
    .await
    .unwrap();
}

/// Tiny segments force rotation, multi-segment truncation and purge paths.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conformance_tiny_segments() {
    Suite::test_all(Builder { segment_bytes: 256 })
        .await
        .unwrap();
}
