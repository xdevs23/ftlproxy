// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod kind;
pub mod pages;
mod resident;
pub mod written;

pub use kind::{ResidencyKind, UnknownResidency};
pub use pages::Runs;
pub use resident::{ExecutorForm, Mappable, New, Residency, Resident, Source, Synced};
pub use written::{Changed, WriteBack};
