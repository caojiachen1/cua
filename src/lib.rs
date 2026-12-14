// Shared library surface for perception examples/tests and future helpers.
// The CLI keeps its own module graph; this library exposes the same files so
// external tests and development probes can exercise them without spawning
// the whole CLI.
pub mod action;
pub mod actions;
pub mod activity;
pub mod handle;
pub mod admission;
pub mod advise;
pub mod bench;
pub mod capture;
pub mod capture_helper;
pub mod capture_wgc;
pub mod consent;
pub mod finder;
pub mod form;
pub mod held;
pub mod job;
pub mod guard;
pub mod input;
pub mod lease;
pub mod perception;
pub mod spawn;
pub mod stream;
pub mod traj;
pub mod uia;
pub mod util;
pub mod verify;
pub mod watch;
pub mod win;
