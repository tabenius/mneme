//! Portable mneme: the query model, retention selection, handoff and MVH
//! validation, and secret scrubbing. No SQLite, processes, sockets or clock
//! reads, so it builds for wasm32-wasip2 and wasm32-unknown-unknown and the
//! same rules can run in a native host, wasmtime or an edge worker.
pub mod handoff;
pub mod mvh;
pub mod query;
pub mod retention;
pub mod secrets;
