//! Provider adapters: OpenAI-compatible chat completions, the OpenAI
//! Responses API, Anthropic, AWS Bedrock Converse, and a scripted mock; the
//! provider table, sign-in, and model catalogues.

// Denied everywhere but in three functions of `claude_code` that handle
// a file descriptor Oscar inherited (`carries_a_token` asks what it is,
// `close_on_exec` and `inherit_in` flag it), each allowed by name there:
// nothing safe turns a descriptor's number into something `fstat` or
// `fcntl` takes, or runs code between fork and exec.
#![deny(unsafe_code)]

pub mod affinity;
mod anthropic;
pub mod bedrock;
pub mod claude_code;
pub mod codex_windows;
pub mod credential;
pub mod failover;
pub mod go_reasoning;
pub mod http;
pub mod limits;
pub mod makers;
pub mod moa;
mod mock;
pub mod models;
pub mod models_dev;
mod notes;
pub mod oauth;
mod openai;
pub mod profiles;
pub mod ratelimit;
pub mod registry;
pub mod responses;
pub mod routing;
mod sse;
pub mod vertex;
pub mod wire;

pub use anthropic::Anthropic;
pub use credential::{Credential, TokenSource};
pub use failover::{Candidate, Cooldowns, Failover, Failure, Pooled, Retrying, Strategy, classify};
pub use makers::maker;
pub use mock::Mock;
pub use models::{
    Catalog, CatalogSource, ModelEntry, cached_catalog, catalog, retired, static_catalog,
    static_models, verify, verify_with, vision_rule,
};
pub use openai::{OpenAiCompat, ReasoningWire};
pub use profiles::{Auth, Group, OAuthFlow, ProviderSpec};
pub use registry::{
    ApiMode, CustomWire, ProviderId, Target, api_mode, api_mode_at, build, build_with, caching,
    chat_reasoning_wire, effort_sent, fast_support, listed_mode, native_search_support,
    normalize_base, normalize_model, reasoning_support,
};
pub use responses::Responses;
