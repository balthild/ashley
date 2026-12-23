//! Pure launcher state machine transition logic.
//!
//! Holds the current mode, query, result list, selection index, context menu
//! state, and detail pane visibility. Transitions are deterministic and free
//! of OS calls, so interaction flows are testable as plain data in and out.
