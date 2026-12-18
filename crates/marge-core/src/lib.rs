//! Marge's core: the state machine and the events it emits.
//!
//! Nothing here does I/O or reads the clock; callers pass `now` in. That keeps
//! the core deterministic, which is what lets the property tests in
//! `state.rs` generate thousands of operation sequences against it.

pub mod automation;
pub mod call;
pub mod light;
pub mod mqtt;
pub mod color;
pub mod number;
mod state;
pub mod template;

pub use state::{Context, Event, EventData, SetError, format_ts, SetOutcome, State, StateMachine, valid_entity_id};

/// The Home Assistant release whose observable behaviour Marge reproduces.
/// Must equal `oracle/HA_VERSION`; a test enforces it.
pub const HA_VERSION: &str = "2026.12.2";

#[cfg(test)]
mod tests {
    #[test]
    fn ha_version_matches_oracle_pin() {
        let pin = include_str!("../../../oracle/HA_VERSION").trim();
        assert_eq!(super::HA_VERSION, pin);
    }
}
