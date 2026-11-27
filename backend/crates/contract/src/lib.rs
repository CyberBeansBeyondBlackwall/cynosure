//! Shared data and async interfaces for Cynosure. Deserialization checks wire
//! shape, not registration, semantic compatibility, or trusted provenance.
//! No runtime, provider, storage engine, or domain catalog is required here.

pub mod approval;
pub mod channel;
pub mod chat;
pub mod clock;
pub mod flow;
pub mod journal;
pub mod plugin;
pub mod slot;
pub mod think;
pub mod types;
pub mod widget;

use std::{error::Error, future::Future, pin::Pin};

/// A runtime-neutral, object-safe async method result with an implementation-owned error.
pub type ContractFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, Box<dyn Error + Send + Sync>>> + Send + 'a>>;
