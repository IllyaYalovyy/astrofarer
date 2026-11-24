//! Headless file-operation coordination shared by the application and tests.

pub mod channel;
pub mod controller;
pub mod estimator;
pub mod progress;

#[cfg(shuttle)]
use shuttle::sync;
#[cfg(shuttle)]
use shuttle_tokio as runtime;
#[cfg(not(shuttle))]
use std::sync;
#[cfg(not(shuttle))]
use tokio as runtime;
