//! Offline analysis of local Java Edition drafts. Never an executable assignment.
//! The recipe contains identifiers and digests only. Release approval, verified
//! upstream metadata and entitlement are all outside this read-only boundary.

mod instance;
mod versions;

pub use instance::{RepairFile, RepairPlan};
pub use versions::{
    JavaPlan, LicenseSummary, MAX_RECIPE, RecipeComparison, RecipeReport, resolve_version,
};

#[cfg(test)]
mod tests;
