//! Marge's core: the state machine and the events it emits.
//!
//! Nothing here does I/O, reads the clock or draws random numbers: callers
//! pass `now` in, and context ids come from a seeded [`clock::ContextIds`].
//! That keeps the core deterministic, which is what lets the property tests
//! generate thousands of operation sequences against it. `scripts/verify.sh`
//! checks it: the crate is built without chrono's clock or ulid's random
//! source, and `clippy.toml` refuses std's clock and print calls.
//!
//! Only the YAML reader has unsafe code. It is the feature `yaml`, without
//! which the compiler refuses all unsafe code here.

#![cfg_attr(not(feature = "yaml"), forbid(unsafe_code))]

pub mod automation;
pub mod call;
pub mod clock;
pub mod light;
pub mod mqtt;
pub mod color;
pub mod engine;
pub mod helper;
pub mod number;
pub mod scene;
pub mod script;
mod state;
pub mod template;
#[cfg(feature = "yaml")]
pub mod yaml;
pub mod zone;

pub use state::{Context, Event, EventData, SetError, SetOutcome, State, StateMachine, called_ids, entity_ids, format_ts, valid_entity_id};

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
