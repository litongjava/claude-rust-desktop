//! Consolidated integration tests.
//!
//! Compaction, context window and cross-model summary regressions.

mod compaction;
mod compaction_boundary_provenance;
mod compaction_cache_prefix;
mod compaction_history;
mod compaction_overflow;
mod compaction_status_regressions;
mod compaction_truncation;
mod context_compression_utf8;
mod cross_model_native_compaction;
mod mid_turn_auto_compact;
mod native_compaction;
mod responses_cross_turn_reasoning;
