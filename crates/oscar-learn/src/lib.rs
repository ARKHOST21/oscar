//! The learning loop: review a finished task, propose a skill, let a human (or
//! policy) accept it.
//!
//! Design rule, in one sentence: **the reviewer only ever writes proposals.**
//! Nothing in this crate mutates a skill without an explicit `accept`.

#![forbid(unsafe_code)]

pub mod consolidate;
pub mod dedupe;
pub mod learn;
pub mod notes_check;
pub mod proposal;
pub mod review;

pub use consolidate::{Cluster, MERGE_THRESHOLD, plan as plan_consolidation};
pub use proposal::{Kind, Proposal, ProposalFile, ProposalStore, Scores, apply, diff};
pub use review::{Review, THRESHOLDS, parse, prompt, render_transcript, to_proposal};
