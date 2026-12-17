//! # mpodol-core
//!
//! The portable core of Mpodol, an offline-first agent harness for small
//! language models (plan §5: "one core, three shells").
//!
//! ## State of the build
//!
//! This crate currently contains the **deterministic, model-independent** half
//! of the harness: the event stream, the runbook step contract, the step-scoped
//! GBNF compiler, and the two-pass validator. Nothing here needs a model to run,
//! which is why all of it is under test.
//!
//! The model layer, the sandbox runtime, and the failure cache are not written
//! yet. See `.mpodol/history/` for what has been attempted and `docs/open-issues.md`
//! for what is known to be missing or unproven. Read those before adding code —
//! that is the whole discipline this project runs on.
//!
//! ## The layering that matters
//!
//! ```text
//!   Runbook step contract  (runbook.rs)   — what the operator authorized
//!         |                      |
//!    compiles to            enforced by
//!         v                      v
//!   step-scoped GBNF       two-pass validator
//!     (grammar.rs)            (validate.rs)
//!   prevention: makes       detection: catches what a
//!   wrong actions           grammar cannot evaluate
//!   unsamplable             (normalization, ceilings, ordering)
//! ```
//!
//! One authorization source, two independent enforcement layers. They share the
//! contract and no enforcement code, so disabling the grammar cannot weaken the
//! validator.

pub mod action;
pub mod agent;
pub mod backend;
pub mod event;
pub mod executor;
pub mod failcache;
pub mod gguf;
pub mod grammar;
pub mod llamacpp;
pub mod models;
pub mod provenance;
pub mod runbook;
pub mod sha256;
pub mod sandbox;
pub mod stub_backend;
pub mod task;
pub mod validate;

pub use action::{parse_action, Action, Tool};
pub use event::{Durability, EventKind, EventLog};
pub use agent::{run_step, run_step_for_execution, run_step_with_inputs, StepOutcome, StepReport};
pub use backend::{Backend, CompletionRequest};
pub use failcache::{CacheMode, FailureCache};
pub use grammar::compile_step;
pub use runbook::{Permit, Runbook, Step};
pub use validate::{validate, Reject, RejectCode};
