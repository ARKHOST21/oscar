//! The learning loop: review a finished task (or learn from a source) and
//! describe the skill change worth making as a [`Proposal`].
//!
//! What becomes of a proposal is the surface's choice. By default
//! (`skill_review_apply = direct`) the CLI writes it at once through
//! `skill_manage`; with `propose`, and after a conversation that read
//! untrusted content (unless `review_untrusted = direct`), it waits in the
//! [`ProposalStore`] until the user accepts or rejects it. In this crate a
//! skill changes only through [`apply`] (an accepted proposal) and
//! [`consolidate::apply`] (a merge the user asked for).

#![forbid(unsafe_code)]

mod ask;
pub mod consolidate;
pub mod dedupe;
pub mod learn;
pub mod lines;
pub mod notes_check;
pub mod proposal;
pub mod review;
pub mod split;

pub use consolidate::{Cluster, MERGE_THRESHOLD, plan as plan_consolidation};
pub use proposal::{
    Kind, Offered, Proposal, ProposalFile, ProposalStore, Rework, Scores, appended, apply, diff,
    notes_summary,
};
pub use review::{
    Review, Shown, ShownText, THRESHOLDS, parse, prompt, render_transcript, settle, to_proposal,
    to_proposal_shown, unseen,
};
