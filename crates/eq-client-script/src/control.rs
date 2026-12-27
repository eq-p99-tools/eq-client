//! The local control exchange's parts that need no client: the bounded
//! request protocol, the fixed files it is exchanged through, and the
//! checklist a harness reports. The receiver that drives the executor from
//! them is the renderer's.
mod action;
pub mod events;
pub mod files;
#[cfg(feature = "testing")]
pub mod nearby_cases;
pub mod observe;
pub mod packs;
pub mod party;
pub mod play;
pub mod protocol;
pub mod runbook;
pub mod social;
